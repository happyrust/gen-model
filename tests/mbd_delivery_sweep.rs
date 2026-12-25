//! 在固定快照上导出实际宿主标注包给 Web 重放，记录每个输入的状态，不覆盖原证据。
#[path = "common/mbd_db.rs"]
mod mbd_db;
use aios_database::mbd::{
    ObjectQueryError, SOURCE_TO_DESIGN_MM_TO_M,
    civil_faces::design_dbs,
    config::MbdTypeRulesConfig,
    host,
    object::{MbdTypeRules, civil_view, classify_with, layout_classified},
    wire_refno,
};
use e3d_io::db_element::DbElement;
use plant_mbd::{ObjectLayoutRequest, civil::layout_civil_with_members_off_face};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufWriter, Write};

fn type_rules() -> MbdTypeRules {
    let Some(path) = std::env::var_os("MBD_RULES_FILE") else {
        return MbdTypeRules::defaults();
    };
    #[derive(serde::Deserialize)]
    struct RulesFile {
        mbd_type_rules: MbdTypeRulesConfig,
    }
    let config: RulesFile = toml::from_str(&std::fs::read_to_string(path).expect("读取项目判型表"))
        .expect("解析项目判型表");
    assert!(!config.mbd_type_rules.rules.is_empty());
    let (rules, warnings) = MbdTypeRules::from_config(&config.mbd_type_rules);
    assert!(warnings.is_empty(), "项目判型异常 {warnings:?}");
    rules
}

fn visit(node: &DbElement, depth: usize, inputs: &mut Vec<(String, e3d_io::refno::RefNo)>) {
    let noun = host::noun_of(node).expect("模型类型");
    if matches!(
        noun.as_str(),
        "EQUI" | "BRAN" | "SUPPO" | "WALL" | "STWALL" | "GWALL" | "FLOOR"
    ) || (depth == 1 && matches!(noun.as_str(), "STRU" | "REST"))
    {
        inputs.push((noun.clone(), node.refno()));
    }
    if !matches!(
        noun.as_str(),
        "ZONE" | "PIPE" | "CWALL" | "CFLOOR" | "STRU" | "FRMW" | "SBFR"
    ) {
        return;
    }
    assert!(depth < 20, "模型树过深 {:?}", node.refno());
    for child in node.members().expect("模型下属") {
        visit(&child, depth + 1, inputs);
    }
}

#[test]
#[ignore = "requires AMS and a new directory in MBD_REPLAY_DIR"]
fn export_for_web_replay() {
    let output =
        std::path::PathBuf::from(std::env::var_os("MBD_REPLAY_DIR").expect("MBD_REPLAY_DIR"));
    let set = mbd_db::open_with_uda(&[
        "ams7997_0001",
        "ams7998_0001",
        "ams7999_0001",
        "ams8000_0001",
        "ams1112_0001",
    ])
    .expect("五库不可用");
    for name in ["attlib.dat", "desvir.dat", "catvir.dat", "dicvir.dat"] {
        assert!(mbd_db::template_dir().join(name).is_file());
    }
    std::fs::create_dir(&output).expect("使用新的输出目录");
    let rules = type_rules();
    let mut candidates = Vec::new();
    let mut versions = BTreeMap::new();
    for n in design_dbs(&set) {
        versions.insert(n, set.pinned_sesno(n));
        let world = set.element(set.metadata(n).unwrap().world);
        for site in world.members().unwrap() {
            let name = site.stored_name().unwrap().unwrap_or_default();
            let name = name.to_ascii_uppercase();
            if host::noun_of(&site).unwrap() != "SITE"
                || name.starts_with("/MDS")
                || name.contains("TEMPLATE")
            {
                continue;
            }
            for zone in site.members().unwrap() {
                if host::noun_of(&zone).unwrap() != "ZONE" {
                    continue;
                }
                visit(&zone, 0, &mut candidates);
            }
        }
    }
    let mut index = BufWriter::new(std::fs::File::create_new(output.join("index.jsonl")).unwrap());
    let mut off_face =
        BufWriter::new(std::fs::File::create_new(output.join("off-face.jsonl")).unwrap());
    let mut nouns = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut subjects = BTreeMap::new();
    let mut counts = BTreeMap::new();
    let mut errors = Vec::new();
    for (noun, r) in candidates {
        let id = wire_refno(r);
        if !seen.insert(id.clone()) {
            continue;
        }
        *nouns.entry(noun.clone()).or_insert(0usize) += 1;
        let query = classify_with(&set, r, &rules).and_then(|c| layout_classified(&set, &c, &id));
        let (status, data) = match query {
            Ok(d) => {
                let subject = d.subject.as_ref().unwrap().refno.clone();
                let kind = d.annotation_type.unwrap().wire_name();
                let n = d.primitives.len();
                if d.issues
                    .iter()
                    .any(|i| i.rule_id.as_deref() == Some(plant_mbd::civil::RULE_MEMBER_OFF_FACE))
                {
                    let classified = classify_with(&set, r, &rules).unwrap();
                    let view = civil_view(&set, &classified).unwrap();
                    let req = ObjectLayoutRequest::new(
                        classified.annotation_type,
                        &id,
                        &subject,
                        classified.subject_noun.clone(),
                        SOURCE_TO_DESIGN_MM_TO_M,
                    );
                    let (audit, misses) = layout_civil_with_members_off_face(&req, &view);
                    assert_eq!(
                        audit.primitives, d.primitives,
                        "复核的图元与实际输出不一致 {id}"
                    );
                    assert!(!misses.is_empty(), "汇总有面外构件却没有明细 {id}");
                    for m in misses {
                        writeln!(off_face, "{}", json!({"subject":subject,"type":kind,"member":m.refno,"owner":m.owner_name,"noun":m.noun,"reason":format!("{:?}",m.reason)})).unwrap();
                    }
                }
                if let Some(prev) = subjects.insert(subject.clone(), (kind, n)) {
                    assert_eq!(prev, (kind, n));
                } else {
                    *counts.entry((kind, n == 0)).or_insert(0usize) += 1;
                }
                assert_eq!(subject, d.branch_refno);
                if n == 0 && d.issues.is_empty() {
                    errors.push(format!("{id} 未说明的空包"));
                }
                (200, serde_json::to_vec(&d).unwrap())
            }
            Err(e @ ObjectQueryError::NotAnnotatable { .. }) => (
                422,
                serde_json::to_vec(&json!({"code":"not_annotatable","message":e.to_string()}))
                    .unwrap(),
            ),
            Err(e) => {
                errors.push(format!("{id} {e}"));
                (
                    500,
                    serde_json::to_vec(&json!({"code":"failed","message":e.to_string()})).unwrap(),
                )
            }
        };
        std::fs::write(output.join(format!("{id}.json")), data).unwrap();
        writeln!(index, "{}", json!({"refno":id,"status":status,"noun":noun})).unwrap();
        if seen.len() % 500 == 0 {
            index.flush().unwrap();
            println!("processed {}", seen.len());
        }
    }
    index.flush().unwrap();
    off_face.flush().unwrap();
    println!(
        "versions={versions:?} candidates={} subjects={} errors={} counts={counts:?}",
        seen.len(),
        subjects.len(),
        errors.len()
    );
    for noun in [
        "STWALL", "GWALL", "WALL", "FLOOR", "EQUI", "BRAN", "STRU", "REST",
    ] {
        assert!(
            nouns.contains_key(noun),
            "缺少 {noun} 候选，检查库和枚举路径"
        );
    }
    println!("nouns={nouns:?}");
    for kind in [
        "civil",
        "arch",
        "em4_equi",
        "em9_equi",
        "em4_supp",
        "em9_pipe_supp",
        "em4_pipe",
        "em9_pipe",
    ] {
        assert!(counts.contains_key(&(kind, false)), "{kind} 缺有效主体");
    }
    for id in ["17496_106424", "24381_38695", "24381_44303", "24381_177936"] {
        assert!(subjects.contains_key(id), "未遍历到基准对象 {id}");
    }
    assert!(
        errors.is_empty(),
        "{:?}",
        errors.iter().take(12).collect::<Vec<_>>()
    );
}

#[test]
#[ignore = "requires the local AMS design libraries"]
fn survey_rack_zones() {
    use e3d_io::db_element::DbFileResolver;
    use e3d_model::db_discovery::DirectoryDbResolver;
    let dir = std::env::var_os("MBD_DESIGN_DIRECTORY")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| mbd_db::sample_dirs()[0].clone());
    let templates = mbd_db::template_dir();
    let resolver = DirectoryDbResolver::scan(std::slice::from_ref(&dir), &templates).unwrap();
    let mut opened = Vec::new();
    let mut rack_zones = 0;
    let mut matches = BTreeSet::new();
    let rules = MbdTypeRules::defaults();
    for dbnum in resolver.dbnos_of_type("DESI") {
        let pin = resolver.resolve(dbnum).expect("已发现的设计库必须能解析");
        let set = std::sync::Arc::new(
            e3d_io::db_element::DbSet::with_attlib_file_and_resolver(
                templates.join("attlib.dat"),
                Box::new(
                    DirectoryDbResolver::scan(std::slice::from_ref(&dir), &templates).unwrap(),
                ),
            )
            .expect("模型模板可用")
            .with_element_cache(),
        );
        set.add_db(pin).expect("设计库必须可以打开");
        let world = set.element(set.metadata(dbnum).unwrap().world);
        opened.push(dbnum);
        for site in world.members().unwrap() {
            if host::noun_of(&site).unwrap() != "SITE" {
                continue;
            }
            for zone in site.members().unwrap() {
                if host::noun_of(&zone).unwrap() != "ZONE" {
                    continue;
                }
                let zn = zone.stored_name().unwrap().unwrap_or_default();
                if !zn.to_ascii_uppercase().contains("RACK") {
                    continue;
                }
                rack_zones += 1;
                let purp = host::optional_text(&zone, "PURP").unwrap();
                let support = rules.is_support_zone(Some(&zn), purp.as_deref());
                let mut count = 0;
                for member in zone.members().unwrap() {
                    if !matches!(
                        host::noun_of(&member).unwrap().as_str(),
                        "STRU" | "REST" | "SUPPO"
                    ) {
                        continue;
                    }
                    count += 1;
                    match classify_with(&set, member.refno(), &rules) {
                        Ok(c) if c.annotation_type == plant_mbd::AnnotationType::Em9InstSupp => {
                            matches.insert(c.subject_wire_refno());
                        }
                        Ok(_) | Err(ObjectQueryError::NotAnnotatable { .. }) => {}
                        Err(err) => panic!("{}: {err}", wire_refno(member.refno())),
                    }
                }
                println!(
                    "RACK zone={} support={support} candidates={count}",
                    wire_refno(zone.refno())
                );
            }
        }
    }
    assert!(!opened.is_empty(), "未发现可检查的设计库");
    println!(
        "opened={} DESI={opened:?} rack_zones={rack_zones} em9_inst_supp={matches:?}",
        opened.len()
    );
}
