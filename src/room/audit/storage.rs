//! 按构件批量读取实际关系，并独立重建 V2 最强边。
use super::{
    AuditReport,
    primary::{Choice, Owners, ranked},
};
use aios_core::RefnoEnum;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Default)]
pub(crate) struct Stored {
    pub panels: HashMap<String, BTreeSet<String>>,
    pub issues: BTreeMap<String, BTreeSet<String>>,
    pub unresolved: BTreeMap<String, String>,
}

#[derive(serde::Deserialize)]
struct Row {
    panel: RefnoEnum,
    element: RefnoEnum,
    room_num: Option<String>,
    relation: Option<String>,
    inside_count: Option<u8>,
    center_dist: Option<f32>,
    overlap_fraction: Option<f64>,
}

fn rank(a: (Option<f64>, u8, f32, &str), b: (Option<f64>, u8, f32, &str)) -> std::cmp::Ordering {
    b.0.unwrap_or(-1.)
        .total_cmp(&a.0.unwrap_or(-1.))
        .then(b.1.cmp(&a.1))
        .then(a.2.total_cmp(&b.2))
        .then(a.3.cmp(b.3))
}

fn compare(report: &AuditReport, rows: Vec<Row>, owners: &Owners) -> Stored {
    let mut result = Stored::default();
    let mut expected = BTreeMap::new();
    let mut actual = BTreeMap::new();
    let key = |edge: super::ProductionEdge| {
        (
            edge.overlap_fraction,
            edge.inside_count,
            edge.center_dist,
            "",
        )
    };
    for row in &report.rows {
        if let Some(edge) = row.production {
            let entry = expected
                .entry((row.element.clone(), row.panel.clone()))
                .or_insert((edge, row.room_num.as_str()));
            if rank(key(edge), key(entry.0)).is_lt() {
                *entry = (edge, &row.room_num);
            }
        }
    }
    for row in rows {
        let element = row.element.to_string();
        let panel = row.panel.to_string();
        if !result
            .panels
            .entry(element.clone())
            .or_default()
            .insert(panel.clone())
        {
            result
                .issues
                .entry(element.clone())
                .or_default()
                .insert(format!("{panel} 重复边"));
        }
        actual.insert((element, panel), row);
    }
    for ((element, panel), (edge, room)) in expected {
        let Some(row) = actual.get(&(element.clone(), panel.clone())) else {
            continue;
        };
        let mut check = |ok: bool, field: &str| {
            if !ok {
                result
                    .issues
                    .entry(element.clone())
                    .or_default()
                    .insert(format!("{panel} {field}"));
            }
        };
        check(row.room_num.as_deref() == Some(room), "room_num");
        check(
            row.relation.as_deref() == edge.relation.map(|r| r.as_str()),
            "relation",
        );
        check(row.inside_count == Some(edge.inside_count), "inside_count");
        check(
            row.center_dist.is_some_and(|x| {
                x.is_finite()
                    && x >= 0.
                    && (x - edge.center_dist).abs() <= 0.01_f32.max(edge.center_dist.abs() * 1e-6)
            }),
            "center_dist",
        );
        check(
            match (row.overlap_fraction, edge.overlap_fraction) {
                (None, None) => true,
                (Some(x), Some(y)) => (0.0..=1.0).contains(&x) && (x - y).abs() <= 0.001,
                _ => false,
            },
            "overlap_fraction",
        );
    }
    let mut got = BTreeMap::<&str, Choice>::new();
    for ((element, panel), row) in &actual {
        let number = row.room_num.as_deref().unwrap_or("");
        let Some(room) = owners.resolve(panel, number) else {
            result
                .unresolved
                .entry(element.clone())
                .or_insert_with(|| format!("面板 {panel} 的房间登记缺失或不唯一，无法核对主房间"));
            continue;
        };
        let candidate = Choice {
            room: room.to_owned(),
            panel: panel.clone(),
            number: number.to_owned(),
            fraction: row.overlap_fraction,
            corners: row.inside_count,
            distance: row.center_dist,
        };
        let best = got.entry(element).or_insert_with(|| candidate.clone());
        if candidate.compare(best).is_lt() {
            *best = candidate;
        }
    }
    for (element, choices) in ranked(report) {
        if result.unresolved.contains_key(&element) {
            continue;
        }
        let Some(winner) = got.get(element.as_str()) else {
            continue;
        };
        let expected = &choices[0];
        let problem = if winner.number != expected.number {
            Some(format!(
                "主房间 {}，应为 {}",
                winner.number, expected.number
            ))
        } else if winner.room != expected.room {
            Some(format!(
                "主房间 {}（{}），应为 {}（{}）",
                winner.number, winner.room, expected.number, expected.room
            ))
        } else {
            None
        };
        if let Some(detail) = problem {
            result.issues.entry(element).or_default().insert(detail);
        }
    }
    result
}

pub(crate) async fn load(report: &AuditReport) -> anyhow::Result<Stored> {
    load_on(&aios_core::SUL_DB, report).await
}

async fn load_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    report: &AuditReport,
) -> anyhow::Result<Stored> {
    let keys: Vec<_> = report
        .elements
        .keys()
        .map(|id| format!("{}<-room_relate", RefnoEnum::from(id.as_str()).to_pe_key()))
        .collect();
    let mut rows = Vec::new();
    for chunk in keys.chunks(256) {
        let sql = format!(
            "SELECT in AS panel, out AS element, room_num, relation, inside_count, center_dist, overlap_fraction FROM {};",
            chunk.join(", ")
        );
        rows.extend(db.query(sql).await?.check()?.take::<Vec<Row>>(0)?);
    }
    let owners = read_owners(db, &rows).await?;
    Ok(compare(report, rows, &owners))
}

/// 读取实存登记，避免用待验证的计算结果反推实际房间。按图键查询也覆盖跨库面板。
async fn read_owners(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    rows: &[Row],
) -> anyhow::Result<Owners> {
    #[derive(serde::Deserialize)]
    struct Registration {
        panel: RefnoEnum,
        room: RefnoEnum,
        room_num: Option<String>,
    }
    let keys = rows
        .iter()
        .map(|r| r.panel.to_pe_key())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut owners = Owners::default();
    for chunk in keys.chunks(256) {
        let sql = format!(
            "SELECT out AS panel, in AS room, room_num FROM array::flatten(([{}])<-room_panel_relate);",
            chunk.join(", ")
        );
        let registrations: Vec<Registration> = db.query(sql).await?.check()?.take(0)?;
        for r in registrations {
            owners.add(
                r.panel.to_string(),
                r.room.to_string(),
                r.room_num.unwrap_or_default(),
            );
        }
    }
    Ok(owners)
}

#[test]
fn exchanged_fractions_change_primary_even_with_same_panel_set() {
    use super::*;
    let mut report = AuditReport::default();
    let mut rows = vec![];
    for (panel, room, x) in [("9_1", "A", 0.8), ("9_2", "B", 0.2)] {
        let edge = ProductionEdge {
            center_dist: 1.,
            inside_count: 2,
            relation: Some(MemberRelation::Intersecting),
            overlap_fraction: Some(x),
        };
        report.rows.extend(rows_for_panel(
            ("9_3", "part", panel, "9_4", room),
            Some(edge),
            vec![PieceVerdict {
                relation: Relation::Intersecting,
                closed: true,
                overlap_fraction: Some(x),
                overlap_error: None,
            }],
        ));
        rows.push(Row {
            panel: panel.into(),
            element: "9_3".into(),
            room_num: Some(room.into()),
            relation: Some("intersecting".into()),
            inside_count: Some(2),
            center_dist: Some(1.),
            overlap_fraction: Some(1. - x),
        });
    }
    let mut owners = Owners::default();
    owners.add("9_1".into(), "9_4".into(), "A".into());
    owners.add("9_2".into(), "9_5".into(), "B".into());
    let result = compare(&report, rows, &owners);
    assert!(result.issues["9_3"].contains("主房间 B，应为 A"));
    assert_eq!(result.issues["9_3"].len(), 3);
}

/// 整库验收按边目标路由。没有 PE 属性行不能单独证明元素已删，保留待核实状态。
pub(crate) async fn inventory(
    dbnum: u32,
    calc: &crate::room::model::MemoryRoomCalculator,
    seen: &BTreeSet<String>,
    cancel: &std::sync::atomic::AtomicBool,
) -> anyhow::Result<Vec<serde_json::Value>> {
    use serde_json::json;
    let mut issues = vec![];
    let mut expected = BTreeMap::new();
    let mut numbers = BTreeMap::<_, BTreeSet<_>>::new();
    let local = |r: RefnoEnum| aios_e3d_record::refno_route::refno_dbnum(r.refno()) == Some(dbnum);
    for room in &calc.room_panel_map().rooms {
        numbers
            .entry(room.room_num.clone())
            .or_default()
            .insert(room.room.to_string());
        if room.panels.is_empty() && local(room.room) {
            issues.push(json!({"kind":"empty_room","room":room.room.to_string(),"status":"fail"}));
        }
        for &panel in &room.panels {
            if local(panel)
                && expected
                    .insert(panel, (room.room, room.room_num.as_str()))
                    .is_some()
            {
                issues.push(json!({"kind":"multiple_panel_owners","panel":panel.to_string(),"status":"fail"}));
            }
        }
    }
    for (num, rooms) in numbers {
        if rooms.len() > 1 {
            issues.push(
                json!({"kind":"shared_room_number","room_num":num,"rooms":rooms,"status":"review"}),
            );
        }
    }
    for table in ["room_relate", "room_panel_relate"] {
        let mut start = 0usize;
        loop {
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                return Ok(issues);
            }
            let sql = inventory_sql(table, start);
            let rows: Vec<InventoryEdge> = aios_core::SUL_DB.query(sql).await?.check()?.take(0)?;
            let count = rows.len();
            for edge in rows {
                if !local(edge.target) {
                    continue;
                }
                if table == "room_relate" {
                    let id = edge.target.to_string();
                    if edge.deleted == Some(true) || !seen.contains(&id) {
                        issues.push(json!({"kind":if edge.deleted==Some(true){"orphan_edge"}else{"unaccounted_edge"},
                            "element":id,"panel":edge.source.to_string(),"status":if edge.deleted==Some(true){"fail"}else{"unknown"}}));
                    }
                } else if expected.remove(&edge.target).is_none_or(|(room, num)| {
                    room != edge.source || Some(num) != edge.room_num.as_deref()
                }) {
                    issues.push(json!({"kind":"topology_mismatch","panel":edge.target.to_string(),"room":edge.source.to_string(),"status":"fail"}));
                }
            }
            if count < 1024 {
                break;
            }
            start += count;
        }
    }
    for (panel, (room, _)) in expected {
        issues.push(json!({"kind":"topology_missing","panel":panel.to_string(),"room":room.to_string(),"status":"fail"}));
    }
    Ok(issues)
}

pub(crate) async fn query_results(
    report: &AuditReport,
    missing: &BTreeSet<String>,
) -> anyhow::Result<Vec<serde_json::Value>> {
    use serde_json::json;
    let mut out = vec![];
    let expected = ranked(report);
    for element in report.elements.keys() {
        let key = RefnoEnum::from(element.as_str()).to_pe_key();
        let wanted = expected.get(element).map(|e| e[0].number.as_str());
        let memberships =
            crate::room::memberships::read_room_memberships(&aios_core::SUL_DB, element).await?;
        let actual = memberships.first();
        let rust = actual.map(|m| m.room_num.as_str());
        let db: Option<String> = aios_core::SUL_DB
            .query(format!("RETURN fn::room_num_of({key});"))
            .await?
            .check()?
            .take(0)?;
        if let Some(edge) = actual.filter(|e| missing.contains(&e.panel)) {
            out.push(json!({"kind":"protected_edge","element":element,"panel":edge.panel,
                "expected":wanted,"rust":rust,"room_num_of":db,"status":"unknown","reason":"protected_edge"}));
            if rust == db.as_deref() {
                continue;
            }
        }
        if rust != wanted || db.as_deref() != wanted {
            out.push(
                json!({"kind":"primary_query_mismatch","element":element,"expected":wanted,
                "rust":rust,"room_num_of":db,"status":"fail"}),
            );
        }
    }
    Ok(out)
}

/// 源树含有生成记录无法枚举的构件。只将几何候选列为待复查，负实体等没有独立实例是合法情况。
pub(crate) async fn source_missing(
    dbnum: u32,
    roots: &[e3d_io::refno::RefNo],
    seen: &BTreeSet<String>,
    calc: &crate::room::model::MemoryRoomCalculator,
) -> anyhow::Result<Vec<serde_json::Value>> {
    #[derive(serde::Deserialize)]
    struct Pe {
        id: RefnoEnum,
        owner: Option<RefnoEnum>,
        noun: Option<String>,
    }
    let rows: Vec<Pe> = aios_core::SUL_DB
        .query(format!(
            "SELECT id, owner, noun FROM pe WHERE dbnum={dbnum} AND deleted != true;"
        ))
        .await?
        .check()?
        .take(0)?;
    let mut children = HashMap::<RefnoEnum, Vec<RefnoEnum>>::new();
    let mut nouns = HashMap::new();
    for row in rows {
        if let Some(owner) = row.owner {
            children.entry(owner).or_default().push(row.id);
        }
        nouns.insert(row.id, row.noun.unwrap_or_default());
    }
    let classifier = crate::noun_dict::default_noun_classifier();
    let geometric: BTreeSet<_> = classifier
        .primitive_nouns()
        .into_iter()
        .chain(classifier.geomset_nouns())
        .chain(classifier.extrusion_nouns())
        .collect();
    let mut visited = BTreeSet::new();
    let mut result = vec![];
    let mut stack: Vec<_> = roots
        .iter()
        .map(|r| crate::model_domain::generation_root::refno_from_e3d(*r))
        .collect();
    while let Some(id) = stack.pop() {
        if !visited.insert(id.to_string()) {
            continue;
        }
        if let Some(next) = children.remove(&id) {
            stack.extend(next);
        }
        if calc.room_panels().contains(&id) || seen.contains(&id.to_string()) {
            continue;
        }
        if let Some(noun) = nouns.get(&id) {
            if geometric.contains(noun) {
                result.push(serde_json::json!({"kind":"source_without_instance","element":id.to_string(),"noun":noun,"status":"unknown"}));
            }
        }
    }
    Ok(result)
}

#[derive(serde::Deserialize)]
struct InventoryEdge {
    source: RefnoEnum,
    target: RefnoEnum,
    room_num: Option<String>,
    deleted: Option<bool>,
}

fn inventory_sql(table: &str, start: usize) -> String {
    format!(
        "SELECT in AS source, out AS target, room_num, out.deleted AS deleted FROM {table} LIMIT 1024 START {start};"
    )
}

#[tokio::test]
async fn reads_graph_edges_and_inventory_without_pe_rows() -> anyhow::Result<()> {
    let db = surrealdb::engine::any::connect("mem://").await?;
    db.use_ns("audit").use_db("audit").await?;
    db.query("RELATE pe:24383_12->room_relate:r->pe:24383_11 SET room_num='A', inside_count=2, center_dist=1.0, relation='intersecting', overlap_fraction=0.5;").await?.check()?;
    let mut report = AuditReport::default();
    report.elements.insert("24383_11".into(), "part".into());
    let stored = load_on(&db, &report).await?;
    assert!(stored.panels["24383_11"].contains("24383_12"));
    let rows: Vec<InventoryEdge> = db
        .query(inventory_sql("room_relate", 0))
        .await?
        .check()?
        .take(0)?;
    assert_eq!(rows.len(), 1);
    Ok(())
}

#[tokio::test]
async fn same_number_different_rooms_switch_within_tolerance_in_both_orders() -> anyhow::Result<()>
{
    use super::*;
    let db = surrealdb::engine::any::connect("mem://").await?;
    db.use_ns("identity").use_db("identity").await?;
    db.query("RELATE pe:9_10->room_panel_relate:a->pe:9_1 SET room_num='R1';
              RELATE pe:9_2->room_panel_relate:b->pe:9_9 SET room_num='R1';
              RELATE pe:9_1->room_relate:a->pe:9_3 SET room_num='R1',inside_count=3,center_dist=1.0,relation='intersecting',overlap_fraction=0.5000;
              RELATE pe:9_9->room_relate:b->pe:9_3 SET room_num='R1',inside_count=3,center_dist=1.0,relation='intersecting',overlap_fraction=0.5004;").await?.check()?;
    let mut report = AuditReport::default();
    report.elements.insert("9_3".into(), "part".into());
    for (panel, room, x) in [("9_1", "9_10", 0.5004), ("9_9", "9_2", 0.5)] {
        report.rows.extend(rows_for_panel(
            ("9_3", "part", panel, room, "R1"),
            Some(ProductionEdge {
                center_dist: 1.,
                inside_count: 3,
                relation: Some(MemberRelation::Intersecting),
                overlap_fraction: Some(x),
            }),
            vec![PieceVerdict {
                relation: Relation::Intersecting,
                closed: true,
                overlap_fraction: Some(x),
                overlap_error: None,
            }],
        ));
    }
    for _ in 0..2 {
        let got = load_on(&db, &report).await?;
        assert_eq!(
            got.issues["9_3"],
            BTreeSet::from(["主房间 R1（9_2），应为 R1（9_10）".into()])
        );
        report.rows.reverse();
    }
    // 平局按数字房间标识，不能依赖输入顺序、字符串顺序或面板顺序。
    report.rows[0].production.as_mut().unwrap().overlap_fraction = Some(0.5);
    assert_eq!(ranked(&report)["9_3"][0].room, "9_2");
    assert!(load_on(&db, &report).await?.issues.is_empty());
    // 同一间房内更换首选面板不算换房。
    db.query("DELETE room_panel_relate:b; RELATE pe:9_10->room_panel_relate:c->pe:9_9 SET room_num='R1';").await?.check()?;
    report.rows[1].room = "9_10".into();
    report.rows[0].production.as_mut().unwrap().overlap_fraction = Some(0.5004);
    assert!(load_on(&db, &report).await?.issues.is_empty());
    db.query("DELETE room_panel_relate:c;").await?.check()?;
    let unresolved = load_on(&db, &report).await?;
    assert!(unresolved.issues.is_empty());
    report.unresolved_owners = unresolved.unresolved;
    let verdicts = classify_elements(&report, Some(&unresolved.panels), &BTreeSet::new());
    assert_eq!(verdicts[0].class, ElementClass::Undecidable);
    assert_eq!(verdicts[0].sub, Some("room_identity"));
    Ok(())
}
