//! 仅对独立的本地 E3D 数据快照执行。样例库缺失时失败，绝不计为已覆盖。
#[path = "common/mbd_db.rs"]
mod mbd_db;

use aios_database::mbd::{
    host,
    object::{MbdTypeRules, classify_with, layout_classified},
    wire_refno,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[test]
#[ignore = "requires MBD_AMS_ROOT and complete E3D templates"]
fn inventory_by_support_subject() {
    let set = mbd_db::open_with_uda(&[
        "ams7997_0001",
        "ams7998_0001",
        "ams7999_0001",
        "ams8000_0001",
        "ams1112_0001",
    ])
    .expect("支架盘点必须挂载样例库及模板");
    let templates = mbd_db::template_dir();
    for file in ["attlib.dat", "desvir.dat", "catvir.dat", "dicvir.dat"] {
        assert!(templates.join(file).is_file(), "支架盘点缺少 {file}");
    }
    let rules = MbdTypeRules::defaults();
    let mut packages = BTreeMap::new();
    let mut targets = BTreeSet::new();
    let mut rejected = Vec::new();
    let mut roots = Vec::new();
    for db in aios_database::mbd::civil_faces::design_dbs(&set) {
        let world = set.element(set.metadata(db).unwrap().world);
        for site in world.members().unwrap() {
            for zone in site.members().unwrap() {
                if host::noun_of(&zone).unwrap() != "ZONE" {
                    continue;
                }
                let name = zone.stored_name().unwrap();
                let purpose = host::optional_text(&zone, "PURP").unwrap();
                let support = rules.is_support_zone(name.as_deref(), purpose.as_deref());
                for c in zone.members().unwrap() {
                    let noun = host::noun_of(&c).unwrap();
                    if noun == "SUPPO" || (support && matches!(noun.as_str(), "STRU" | "REST")) {
                        roots.push(c.refno());
                    }
                }
            }
        }
    }
    for r in roots {
        let input = wire_refno(r);
        if !targets.insert(input.clone()) {
            continue;
        }
        let classified = match classify_with(&set, r, &rules) {
            Ok(c) => c,
            Err(err @ aios_database::mbd::ObjectQueryError::NotAnnotatable { .. }) => {
                rejected.push(json!({"input":input,"reason":err.to_string()}));
                continue;
            }
            Err(e) => panic!("{input} 判型失败 {e}"),
        };
        let key = classified.subject_wire_refno();
        if !packages.contains_key(&key) {
            let data = layout_classified(&set, &classified, &input)
                .unwrap_or_else(|e| panic!("{key} {e}"));
            assert_eq!(data.subject.as_ref().unwrap().refno, key);
            assert!(data.annotation_type.unwrap().wire_name().ends_with("_supp"));
            let mut class = "has_dimensions";
            if data.primitives.is_empty() {
                let view =
                    aios_database::mbd::support_query::query_support(&set, &classified).unwrap();
                let sections: Vec<_> = view
                    .members
                    .iter()
                    .filter(|m| matches!(m.noun.as_str(), "SCTN" | "GENSEC"))
                    .collect();
                class = if !sections.is_empty()
                    && sections.iter().all(|m| {
                        m.section
                            .as_ref()
                            .is_none_or(|s| s.section_points.is_empty())
                    }) {
                    "no_section_profile"
                } else if view.stru_name.is_none() && view.rest_name.is_some() {
                    "unpaired_rest"
                } else if view.members.is_empty() {
                    "no_members"
                } else {
                    "no_drawable_geometry"
                };
            }
            let report = inspect(&data, class);
            packages.insert(key.clone(), report);
        }
        let report = packages.get_mut(&key).unwrap();
        report["inputs"].as_array_mut().unwrap().push(json!(input));
    }
    let mut summary = BTreeMap::new();
    let mut defects = Vec::new();
    for (id, p) in &packages {
        let k = format!(
            "{} / {}",
            p["type"].as_str().unwrap(),
            p["class"].as_str().unwrap()
        );
        *summary.entry(k).or_insert(0usize) += 1;
        if !p["problems"].as_array().unwrap().is_empty() {
            defects.push(id.clone());
        }
    }
    let total = packages.len();
    println!(
        "inputs={} subjects={} rejected={} invalid_subjects={} {summary:?}",
        targets.len(),
        total,
        rejected.len(),
        defects.len()
    );
    if let Some(out) = std::env::var_os("MBD_SUPPORT_REPORT") {
        let report: Value = json!({"counts":summary,"candidates":targets.len(),"subjects":packages,"rejected":rejected,"defects":defects});
        serde_json::to_writer_pretty(std::fs::File::create_new(out).unwrap(), &report).unwrap();
    }
    assert!(total > 0);
    assert!(rejected.is_empty(), "支架区内存在未通过判型的候选");
    for kind in ["em4_supp", "em9_pipe_supp"] {
        assert!(
            packages
                .values()
                .any(|p| p["type"] == kind && p["class"] == "has_dimensions"),
            "{kind} 没有带尺寸的对象"
        );
    }
    assert!(
        defects.is_empty(),
        "存在异常支架，前十个 {:?}",
        defects.iter().take(10).collect::<Vec<_>>()
    );
}

fn inspect(data: &plant_mbd::MbdV2PipeData, mut class: &'static str) -> Value {
    let mut functions = BTreeMap::new();
    let mut chains: BTreeMap<&str, Vec<(usize, [f32; 3], [f32; 3])>> = BTreeMap::new();
    let mut ids = BTreeSet::new();
    let mut problems = Vec::new();
    let mut linear = 0;
    let mut checked_values = 0;
    for p in &data.primitives {
        let encoded = serde_json::to_value(p).unwrap();
        let id = encoded["id"].as_str().unwrap();
        if !ids.insert(id.to_owned()) {
            problems.push(format!("{id} 重复编号"));
        }
        let name = encoded["function"].as_str().unwrap_or("未分类");
        *functions.entry(name.to_owned()).or_insert(0usize) += 1;
        let plant_mbd::MbdPrimitive::LinearDim {
            chain_id,
            chain_seq,
            extension_lines,
            text,
            start,
            end,
            ..
        } = p
        else {
            continue;
        };
        linear += 1;
        let (Some(chain), Some(seq)) = (chain_id, chain_seq) else {
            problems.push(format!("{id} 缺少链信息"));
            continue;
        };
        let [a, b] = extension_lines.as_slice() else {
            problems.push(format!("{id} 缺少测点"));
            continue;
        };
        let vector = |v: [f32; 3]| glam::Vec3::from_array(v).as_dvec3();
        let axis = (vector(*end) - vector(*start)).try_normalize();
        if axis.is_none() || text.trim().is_empty() {
            problems.push(format!("{id} 尺寸退化或缺少读数"));
        }
        if let (Some(dir), Ok(val)) = (axis, text.parse::<f64>()) {
            checked_values += 1;
            let projected = (vector(b.from) - vector(a.from)).dot(dir).abs();
            if !val.is_finite() || !projected.is_finite() || (val - projected).abs() > 0.5 {
                problems.push(format!("{id} 读数 {val} 与测点投影 {projected:.3} 不一致"));
            }
        }
        chains
            .entry(chain)
            .or_default()
            .push((*seq, a.from, b.from));
    }
    if checked_values != linear {
        problems.push(format!("仅成功核对 {checked_values}/{linear} 条数值"));
    }
    for (chain, segments) in &mut chains {
        segments.sort_by_key(|p| p.0);
        if segments.iter().enumerate().any(|(i, s)| s.0 != i) {
            problems.push(format!("{chain} 段序异常"));
        }
        for pair in segments.windows(2) {
            let (_, a, b) = pair[0];
            let (_, c, d) = pair[1];
            let common = [a, b].iter().any(|p| {
                [c, d]
                    .iter()
                    .any(|q| p.iter().zip(q).all(|(u, v)| (u - v).abs() <= 0.5))
            });
            if !common {
                problems.push(format!("{chain} 段 {} 和 {} 未共点", pair[0].0, pair[1].0));
            }
        }
    }
    let issues: BTreeSet<_> = data
        .issues
        .iter()
        .filter_map(|i| i.rule_id.as_deref())
        .collect();
    if data.primitives.is_empty() && issues.is_empty() {
        problems.push("空包没有原因".into());
    }
    if !data.primitives.is_empty() && linear == 0 {
        class = "no_linear_dimensions";
    }
    json!({"type":data.annotation_type.unwrap().wire_name(),"inputs":[],"class":class,
          "linear":linear,"chains":chains.len(),"functions":functions,"issues":issues,"problems":problems})
}
