//! Read-only E3D colour evidence. Only the stored OWNER chain can identify a draw root.
use super::{MdbReadProvider, RefU64, materialize_type_defaults, render_attribute};
use aios_e3d_record::refno_route::refno_dbnum;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::str::FromStr;
use std::sync::Arc;

const MAX_DEPTH: usize = 24;
type Rows = HashMap<RefU64, Option<Row>>;
type Attributes = BTreeMap<&'static str, String>;

#[derive(Default)]
struct Row {
    noun: String,
    owner: Option<RefU64>,
    attrs: Attributes,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
enum Inheritance<'a> {
    Unknown,
    None,
    Confirmed {
        refno: String,
        noun: &'a str,
        attributes: Attributes,
    },
}

fn field(name: &str) -> Option<&'static str> {
    Some(match name {
        "PURP" => "purp",
        "ICLASS" | "ICLAS" => "iclass",
        "DTETYP" => "dtetyp",
        "HASCLN" => "hascln",
        "HLCOLO" => "hlcolo",
        "HULLDE" => "hullde",
        "HULLPR" => "hullpr",
        "RSTYP" => "rstyp",
        "SPMVOI" => "spmvoi",
        "SPMTYP" => "spmtyp",
        "FAAAWT" => "faaawt",
        "FCACWT" => "fcacwt",
        "CLGREF" => "clgref",
        "FUNC" => "func",
        "FEMCOL" => "femcol",
        "PROP SUBT" => "prop_subt",
        "PROP TYPE" => "prop_type",
        "PROP DESC" => "prop_desc",
        _ => return None,
    })
}

fn parse_link(s: &str) -> Option<RefU64> {
    let raw = s.strip_prefix('=').unwrap_or(s);
    let id = RefU64::from_str(raw).ok()?;
    (refno_dbnum(id).is_some() && (id.to_slash_string() == raw || id.to_string() == raw))
        .then_some(id)
}

fn attributes(chain: &[(RefU64, &Row)], rows: &Rows) -> Attributes {
    let first = chain[0].1;
    let mut attrs = Attributes::new();
    for key in [
        "purp",
        "iclass",
        "hlcolo",
        "hullde",
        "hullpr",
        "rstyp",
        "spmvoi",
        "femcol",
        "dtetyp",
        "prop_subt",
        "prop_type",
        "prop_desc",
    ] {
        if let Some(v) = first.attrs.get(key) {
            attrs.insert(key, v.clone());
        }
    }
    if let Some(func) = first
        .attrs
        .get("clgref")
        .and_then(|s| parse_link(s))
        .and_then(|id| rows.get(&id)?.as_ref()?.attrs.get("func"))
    {
        attrs.insert("clgref_func", func.clone());
    }
    if let Some((_, owner)) = chain.get(1) {
        attrs.insert("owner_type", owner.noun.clone());
        if let Some(v) = owner.attrs.get("iclass") {
            attrs.insert("owner_iclass", v.clone());
        }
    }
    if let Some((_, ancestor)) = chain.get(2) {
        for (key, out) in [
            ("fcacwt", "ancestor_fcacwt"),
            ("faaawt", "ancestor_faaawt"),
            ("spmtyp", "ancestor_spmtyp"),
        ] {
            if let Some(v) = ancestor.attrs.get(key) {
                attrs.insert(out, v.clone());
            }
        }
    }
    for pair in chain.windows(2) {
        let parent = pair[1].1;
        if pair[0].1.noun == "BRAN" {
            attrs
                .entry("bran_owner_type")
                .or_insert_with(|| parent.noun.clone());
        }
        let (key, out) = match parent.noun.as_str() {
            "ZONE" => ("purp", "zone_purp"),
            "STRU" => ("purp", "stru_purp"),
            "UPANEL" => ("hascln", "upanel_hascln"),
            _ => continue,
        };
        if let Some(v) = parent.attrs.get(key) {
            attrs.entry(out).or_insert_with(|| v.clone());
        }
    }
    attrs
}

fn inheritance<'a>(chain: &[(RefU64, &'a Row)], rows: &Rows) -> Inheritance<'a> {
    let noun = |i: usize| chain.get(i).map(|(_, r)| r.noun.as_str());
    // Do not step across a SUBE, a second draw root, an unknown owner or an incomplete SITE path.
    let root = match noun(0) {
        Some(n)
            if noun(1) == Some("EQUI")
                && (matches!(
                    n,
                    "EXTR" | "AEXTR" | "NOZZ" | "REVO" | "AREVO" | "POHE" | "POLYHE" | "APOLYH"
                ) || matches!(
                    e3d_model::category::classify(n),
                    e3d_model::category::Category::Primitive(_)
                )) =>
        {
            1
        }
        Some("BRAN") if noun(1) == Some("PIPE") => 1,
        Some(
            "ELBO" | "BEND" | "TEE" | "REDU" | "FLAN" | "GASK" | "CAP" | "COUP" | "OLET" | "VALV"
            | "FILT" | "TRAP" | "UNIO" | "INST" | "CROS" | "WELD",
        ) if noun(1) == Some("BRAN") && noun(2) == Some("PIPE") => 2,
        Some("EQUI" | "PIPE" | "STRU") => 0,
        _ => return Inheritance::Unknown,
    };
    let [zones @ .., (_, site), (_, world)] = &chain[root + 1..] else {
        return Inheritance::Unknown;
    };
    if site.noun != "SITE"
        || !matches!(world.noun.as_str(), "WORL" | "WORLD")
        || !zones.iter().all(|(_, r)| r.noun == "ZONE")
    {
        return Inheritance::Unknown;
    }
    if root == 0 {
        return Inheritance::None;
    }
    Inheritance::Confirmed {
        refno: chain[root].0.to_slash_string(),
        noun: &chain[root].1.noun,
        attributes: attributes(&chain[root..], rows),
    }
}

fn collect(id: RefU64, rows: &Rows) -> Option<Value> {
    let first = rows.get(&id)?.as_ref()?;
    let mut chain = vec![(id, first)];
    let mut complete = false;
    for _ in 0..=MAX_DEPTH {
        let current = chain.last()?.1;
        if matches!(current.noun.as_str(), "WORL" | "WORLD") {
            complete = current.owner.is_none();
            break;
        }
        let Some(owner) = current.owner else { break };
        if chain.len() > MAX_DEPTH || chain.iter().any(|(p, _)| *p == owner) {
            break;
        }
        let Some(parent) = rows.get(&owner).and_then(Option::as_ref) else {
            break;
        };
        chain.push((owner, parent));
    }
    let inherited = if complete {
        inheritance(&chain, rows)
    } else {
        Inheritance::Unknown
    };
    let shell = match (
        first.noun.as_str(),
        chain.get(1).map(|(_, r)| r.noun.as_str()),
    ) {
        ("PANE", Some("ROOM")) => Some(true),
        ("PANE", Some("STRU" | "FRMW" | "SBFR" | "SUBS")) => Some(false),
        _ => None,
    };
    Some(
        json!({"refno":id.to_slash_string(),"dbnum":refno_dbnum(id)?,"noun":first.noun,
        "facts":{"attributes":attributes(&chain,rows),"room_shell":shell,"inheritance":inherited}}),
    )
}

fn read_dependencies(ids: &[RefU64], mut read: impl FnMut(RefU64, bool) -> Option<Row>) -> Rows {
    let mut queue: VecDeque<_> = ids.iter().map(|&id| (id, 0)).collect();
    let mut rows = Rows::new();
    let mut links = HashSet::new();
    while let Some((id, depth)) = queue.pop_front() {
        if rows.contains_key(&id) {
            continue;
        }
        let item = read(id, false);
        if let Some(r) = &item {
            if depth < MAX_DEPTH
                && !matches!(r.noun.as_str(), "WORL" | "WORLD")
                && let Some(owner) = r.owner
            {
                queue.push_back((owner, depth + 1));
            }
            if (depth == 0 || matches!(r.noun.as_str(), "EQUI" | "PIPE"))
                && let Some(link) = r.attrs.get("clgref").and_then(|s| parse_link(s))
            {
                links.insert(link);
            }
        }
        rows.insert(id, item);
    }
    for link in links {
        rows.entry(link).or_insert_with(|| read(link, true));
    }
    rows
}

fn reply(
    ids: &[RefU64],
    expected: &BTreeMap<u32, u32>,
    sessions: &BTreeMap<u32, u32>,
    rows: &Rows,
) -> Value {
    let items: Vec<_> = if expected.iter().all(|(db, s)| sessions.get(db) == Some(s)) {
        ids.iter().filter_map(|id| collect(*id, rows)).collect()
    } else {
        vec![]
    };
    json!({"source":"e3d-io","sessions":sessions,"items":items})
}

/// Use the immutable MDB view directly. No mirror spool, cache write-through or generation.
pub fn colour_facts(
    project: &str,
    mdb: &str,
    ids: &[RefU64],
    expected: &BTreeMap<u32, u32>,
) -> anyhow::Result<Value> {
    use crate::e3d_direct::mdb_membership::DESI_STYP;
    let reader = MdbReadProvider::shared(project, mdb)?;
    let store = reader.view()?;
    let design: HashSet<_> = reader
        .membership
        .model_databases()
        .filter(|db| db.styp == DESI_STYP && db.path.is_some())
        .map(|db| db.dbnum)
        .collect();
    let catalog = reader.schema.noun_catalog();
    let mut sessions = BTreeMap::new();
    let rows = read_dependencies(ids, |id, link| {
        let dbnum = refno_dbnum(id)?;
        if !link && !design.contains(&dbnum) {
            return None;
        }
        let mut snapshot = store.element_snapshot(id).ok()?;
        if snapshot.sesno == 0
            || snapshot.dbnum != dbnum as i32
            || !(design.contains(&dbnum) && snapshot.db_type == "DESI"
                || link && matches!(snapshot.db_type.as_str(), "CATA" | "PROP"))
        {
            return None;
        }
        let extraction = &mut snapshot.extraction;
        if extraction.refno != aios_e3d_record::refno_route::to_refno(id) {
            return None;
        }
        let noun = extraction.noun_name.as_ref()?.to_ascii_uppercase();
        let owner = extraction
            .owner
            .is_valid()
            .then(|| RefU64::from_two_nums(extraction.owner.word0, extraction.owner.word1));
        if let Some(catalog) = &catalog {
            materialize_type_defaults(catalog, extraction);
        }
        let mut attrs = Attributes::new();
        for a in &extraction.attributes {
            let Some(key) = field(&a.name) else { continue };
            let Some(v) = render_attribute(a) else {
                continue;
            };
            let value = match v.value {
                _ if v.is_unset && key == "iclass" => String::new(),
                _ if v.is_unset => continue,
                Value::String(s) => s.trim().to_owned(),
                Value::Number(n) => n.as_f64()?.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => continue,
            };
            if value.len() <= 128 {
                attrs.insert(key, value);
            }
        }
        sessions.insert(dbnum, snapshot.sesno);
        Some(Row { noun, owner, attrs })
    });
    for db in expected.keys().filter(|db| design.contains(db)) {
        if !sessions.contains_key(db)
            && let Ok(meta) = store.metadata(*db)
            && meta.db_type == "DESI"
            && meta.source.sesno > 0
        {
            sessions.insert(*db, meta.source.sesno);
        }
    }
    anyhow::ensure!(
        Arc::ptr_eq(&store, &reader.view()?),
        "配色读取时工程会话变化，请重试"
    );
    Ok(reply(ids, expected, &sessions, &rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u32) -> RefU64 {
        RefU64::from_two_nums(24383, n)
    }

    fn chain(nouns: &[&str]) -> Rows {
        nouns
            .iter()
            .enumerate()
            .map(|(i, noun)| {
                let n = i as u32 + 1;
                let owner = (i + 1 < nouns.len()).then(|| id(n + 1));
                (
                    id(n),
                    Some(Row {
                        noun: noun.to_string(),
                        owner,
                        attrs: Attributes::new(),
                    }),
                )
            })
            .collect()
    }

    #[test]
    fn pipe_and_equipment_use_real_parents_and_parent_attributes() {
        for (child, parent) in [
            ("BOX", "EQUI"),
            ("CYLI", "EQUI"),
            ("EXTR", "EQUI"),
            ("NOZZ", "EQUI"),
            ("BRAN", "PIPE"),
        ] {
            let mut rows = chain(&[child, parent, "ZONE", "SITE", "WORL"]);
            rows.get_mut(&id(1))
                .unwrap()
                .as_mut()
                .unwrap()
                .attrs
                .insert("purp", "CHILD".into());
            rows.get_mut(&id(2))
                .unwrap()
                .as_mut()
                .unwrap()
                .attrs
                .insert("purp", "ROOT".into());
            rows.get_mut(&id(3))
                .unwrap()
                .as_mut()
                .unwrap()
                .attrs
                .insert("purp", "UTIL".into());
            let v = collect(id(1), &rows).unwrap();
            let inherited = &v["facts"]["inheritance"];
            assert_eq!(v["dbnum"], 7999);
            assert_eq!(v["facts"]["attributes"]["purp"], "CHILD");
            assert_eq!(inherited["status"], "confirmed");
            assert_eq!(inherited["noun"], parent);
            assert_eq!(inherited["refno"], "24383/2");
            assert_eq!(inherited["attributes"]["purp"], "ROOT");
            assert_eq!(inherited["attributes"]["zone_purp"], "UTIL");
            assert_eq!(inherited["attributes"]["owner_type"], "ZONE");
            assert_eq!(
                collect(id(2), &rows).unwrap()["facts"]["inheritance"],
                json!({"status":"none"})
            );
        }
        for root in ["PIPE", "HVAC", "CABL"] {
            let rows = chain(&["ELBO", "BRAN", root, "ZONE", "SITE", "WORLD"]);
            let elbo = collect(id(1), &rows).unwrap();
            let branch = collect(id(2), &rows).unwrap();
            assert_eq!(elbo["facts"]["attributes"]["bran_owner_type"], root);
            assert_eq!(branch["facts"]["attributes"]["owner_type"], root);
            for v in [elbo, branch] {
                if root == "PIPE" {
                    assert_eq!(v["facts"]["inheritance"]["refno"], "24383/3");
                } else {
                    assert_eq!(v["facts"]["inheritance"], json!({"status":"unknown"}));
                }
            }
        }
    }

    #[test]
    fn subequipment_conflicts_missing_cycles_and_depth_are_unknown() {
        for nouns in [
            &["BOX", "SUBE", "EQUI", "ZONE", "SITE", "WORL"][..],
            &["NOZZ", "EQUI", "EQUI", "ZONE", "SITE", "WORL"],
            &["BOX", "EQUI", "ZONE"],
            &["BOX", "EQUI", "WORL"],
            &["ELBO", "PIPE", "ZONE", "SITE", "WORL"],
            &["PIPE", "BRAN", "PIPE", "ZONE", "SITE", "WORL"],
            &["VALV", "EQUI", "ZONE", "SITE", "WORL"],
            &["UNKNOWN", "EQUI", "ZONE", "SITE", "WORL"],
        ] {
            let v = collect(id(1), &chain(nouns)).unwrap();
            assert_eq!(
                v["facts"]["inheritance"],
                json!({"status":"unknown"}),
                "{nouns:?}"
            );
        }
        let mut rows = chain(&["BOX", "EQUI", "ZONE", "SITE", "WORL"]);
        rows.get_mut(&id(4)).unwrap().as_mut().unwrap().owner = Some(id(1));
        assert_eq!(
            collect(id(1), &rows).unwrap()["facts"]["inheritance"]["status"],
            "unknown"
        );
        let mut nouns = vec!["ZONE"; MAX_DEPTH + 1];
        nouns[0] = "BOX";
        nouns[1] = "EQUI";
        nouns.extend(["SITE", "WORL"]);
        let all = chain(&nouns);
        let rows = read_dependencies(&[id(1)], |key, _| {
            all[&key].as_ref().map(|r| Row {
                noun: r.noun.clone(),
                owner: r.owner,
                ..Default::default()
            })
        });
        assert_eq!(rows.len(), MAX_DEPTH + 1);
        assert_eq!(
            collect(id(1), &rows).unwrap()["facts"]["inheritance"]["status"],
            "unknown"
        );
    }

    #[test]
    fn shared_owners_and_links_are_read_once_without_catalogue_ancestry() {
        for ids in [[id(1), id(2)], [id(2), id(1)]] {
            let mut all = chain(&["PANE", "FRMW", "STRU", "ZONE", "SITE", "WORL"]);
            all.get_mut(&id(2))
                .unwrap()
                .as_mut()
                .unwrap()
                .attrs
                .insert("clgref", "=24383/7".into());
            all.get_mut(&id(3))
                .unwrap()
                .as_mut()
                .unwrap()
                .attrs
                .insert("purp", "CIVL".into());
            let rows = read_dependencies(&ids, |key, link| {
                if link {
                    assert_eq!(key, id(7));
                    Some(Row {
                        noun: "CAT".into(),
                        attrs: Attributes::from([("func", "T".into())]),
                        owner: Some(id(8)),
                    })
                } else {
                    all.remove(&key).unwrap()
                }
            });
            assert_eq!(rows.len(), 7);
            assert_eq!(
                collect(id(2), &rows).unwrap()["facts"]["attributes"]["clgref_func"],
                "T"
            );
            let facts = collect(id(1), &rows).unwrap();
            assert_eq!(facts["facts"]["room_shell"], false);
            assert_eq!(facts["facts"]["attributes"]["stru_purp"], "CIVL");
        }
    }

    #[test]
    fn a_different_or_unresolved_session_suppresses_the_whole_batch() {
        let rows = chain(&["BOX", "EQUI", "ZONE", "SITE", "WORL"]);
        let actual = BTreeMap::from([(7999, 56)]);
        for expected in [
            BTreeMap::new(),
            actual.clone(),
            BTreeMap::from([(7999, 55)]),
            BTreeMap::from([(8000, 56)]),
        ] {
            let v = reply(&[id(1), id(2)], &expected, &actual, &rows);
            assert_eq!(v["source"], "e3d-io");
            assert_eq!(v["sessions"], json!({"7999":56}));
            assert_eq!(
                v["items"].as_array().unwrap().len(),
                if expected.is_empty() || expected == actual {
                    2
                } else {
                    0
                }
            );
        }
    }

    #[test]
    #[ignore = "reads the configured E3D 3.1 AMS /ALL source files"]
    fn ams_readonly_colour_facts() {
        let project = "AvevaMarineSample";
        let reader = MdbReadProvider::shared(project, "ALL").unwrap();
        let view = reader.view().unwrap();
        let index = view.indexes(7997).unwrap();
        let mut ids: Vec<_> = [
            "BOX", "CYLI", "EXTR", "NOZZ", "ELBO", "BRAN", "PIPE", "EQUI", "STRU", "PANE",
        ]
        .into_iter()
        .flat_map(|noun| index.refnos_of_noun(noun, None).into_iter().take(32))
        .collect();
        // The first fittings by RefNo can all be HVAC. Sample real PIPE branches separately.
        for elbow in index
            .refnos_of_noun("ELBO", None)
            .into_iter()
            .filter(|&id| {
                let Ok(Some(branch)) = view.element(id).unwrap().owner() else {
                    return false;
                };
                branch.element_type().ok().as_deref() == Some("BRAN")
                    && branch
                        .owner()
                        .ok()
                        .flatten()
                        .and_then(|p| p.element_type().ok())
                        .as_deref()
                        == Some("PIPE")
            })
            .take(32)
        {
            if !ids.contains(&elbow) {
                ids.push(elbow);
            }
        }
        assert!(!ids.is_empty() && ids.len() <= 512);
        let v = colour_facts(project, "ALL", &ids, &BTreeMap::new()).unwrap();
        let session = v["sessions"]["7997"].as_u64().unwrap();
        for input in [
            "BOX", "ELBO", "BRAN", "EQUI", "STRU", "NOZZ", "EXTR", "PANE",
        ] {
            let Some(&id) = ids
                .iter()
                .find(|&&id| view.element(id).unwrap().element_type().unwrap() == input)
            else {
                continue;
            };
            let mut cur = Some(view.element(id).unwrap());
            let mut path = vec![];
            for _ in 0..10 {
                let Some(el) = cur else { break };
                path.push(el.element_type().unwrap());
                cur = el.owner().unwrap();
            }
            eprintln!("AMS {input}: {path:?}");
        }
        assert!(session > 0);
        let items = v["items"].as_array().unwrap();
        let mut counts = BTreeMap::new();
        for item in items {
            let id = parse_link(item["refno"].as_str().unwrap()).unwrap();
            assert_eq!(item["dbnum"], 7997);
            let status = &item["facts"]["inheritance"];
            let key = (
                item["noun"].as_str().unwrap(),
                status["status"].as_str().unwrap(),
            );
            if !counts.contains_key(&key) {
                eprintln!(
                    "sample {} {} {}: {:?}",
                    key.0, key.1, item["refno"], item["facts"]["attributes"]
                );
            }
            *counts.entry(key).or_insert(0) += 1;
            if key.1 == "confirmed" {
                let element = view.element(id).unwrap();
                let mut owner = element.owner().unwrap().unwrap();
                if key.0 == "ELBO" {
                    assert_eq!(owner.element_type().unwrap(), "BRAN");
                    owner = owner.owner().unwrap().unwrap();
                }
                assert_eq!(status["noun"], owner.element_type().unwrap());
                let r = owner.refno();
                assert_eq!(status["refno"], format!("{}/{}", r.word0, r.word1));
            }
        }
        eprintln!("AMS read-only {session}: {counts:?}");
        assert!(counts.contains_key(&("ELBO", "confirmed")));
        assert!(counts.contains_key(&("BRAN", "confirmed")));
        assert!(counts.contains_key(&("BOX", "confirmed")));
        assert_eq!(items.len(), ids.len());
        let pinned = colour_facts(
            project,
            "ALL",
            &ids,
            &BTreeMap::from([(7997, session as u32)]),
        )
        .unwrap();
        assert_eq!(pinned, v);
        let out_of_scope = colour_facts(
            project,
            "ALL",
            &[RefU64::from_two_nums(24575, 2178)],
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(
            out_of_scope,
            json!({"source":"e3d-io","items":[],"sessions":{}})
        );
        let mismatch = colour_facts(
            project,
            "ALL",
            &ids[..1],
            &BTreeMap::from([(7997, session as u32 + 1)]),
        )
        .unwrap();
        assert_eq!(mismatch["sessions"]["7997"], session);
        assert_eq!(mismatch["items"], json!([]));
    }

    /// Optional audit of every current /ALL design library. This enumerates source
    /// elements, not rendered mesh instances or the native application's Draw List.
    #[test]
    #[ignore = "requires the AMS /ALL source files and a new audit destination"]
    fn ams_all_design_colour_evidence() -> anyhow::Result<()> {
        use crate::e3d_direct::mdb_membership::DESI_STYP;
        use std::io::Write;
        let project = "AvevaMarineSample";
        let reader = MdbReadProvider::shared(project, "ALL")?;
        let view = reader.view()?;
        let request = std::env::var("PLANT_COLOUR_AUDIT_NOUNS")?;
        let nouns = request
            .split(',')
            .collect::<std::collections::BTreeSet<_>>();
        anyhow::ensure!(
            !nouns.is_empty()
                && nouns.iter().all(|s| !s.is_empty()
                    && s.len() <= 32
                    && s.bytes()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_'))
        );
        let name = std::path::PathBuf::from(
            std::env::var_os("PLANT_COLOUR_AUDIT_ROWS")
                .ok_or_else(|| anyhow::anyhow!("missing audit destination"))?,
        );
        anyhow::ensure!(name.is_absolute());
        #[cfg(windows)]
        anyhow::ensure!(
            !name
                .to_string_lossy()
                .to_ascii_lowercase()
                .starts_with("c:")
        );
        let mut output = std::io::BufWriter::new(std::fs::File::create_new(&name)?);
        let mut libraries = 0;
        let mut expected_rows = 0;
        let mut missing = 0;
        let mut sessions = BTreeMap::new();
        for db in reader
            .membership
            .model_databases()
            .filter(|db| db.styp == DESI_STYP)
        {
            anyhow::ensure!(db.path.is_some(), "unbound design database {}", db.dbnum);
            let index = view.indexes(i32::try_from(db.dbnum)?)?;
            let session = view.metadata(db.dbnum)?.source.sesno;
            anyhow::ensure!(session > 0);
            let mut ids = Vec::new();
            for noun in &nouns {
                ids.extend(index.refnos_of_noun(noun, None));
            }
            ids.sort_unstable();
            ids.dedup();
            let mut returned = 0;
            let expected = BTreeMap::from([(db.dbnum, session)]);
            writeln!(
                output,
                "{}",
                json!({"db":db.dbnum,"session":session,"requested":ids.len()})
            )?;
            for batch in ids.chunks(512) {
                let receipt = colour_facts(project, "ALL", batch, &expected)?;
                let versions: BTreeMap<u32, u32> =
                    serde_json::from_value(receipt["sessions"].clone())?;
                anyhow::ensure!(
                    versions.get(&db.dbnum) == Some(&session),
                    "source changed during scan"
                );
                for (id, v) in versions {
                    if let Some(prior) = sessions.insert(id, v) {
                        anyhow::ensure!(prior == v, "dependency library {id} changed version");
                    }
                }
                let mut pending: HashSet<_> = batch.iter().copied().collect();
                for row in receipt["items"].as_array().unwrap() {
                    let id = parse_link(row["refno"].as_str().unwrap()).unwrap();
                    anyhow::ensure!(pending.remove(&id) && row["dbnum"] == db.dbnum);
                    writeln!(output, "{row}")?;
                    returned += 1;
                }
                for id in pending {
                    writeln!(
                        output,
                        "{}",
                        json!({"refno":id.to_slash_string(),"missing":true,"dbnum":db.dbnum})
                    )?;
                    missing += 1;
                }
            }
            output.flush()?;
            libraries += 1;
            expected_rows += ids.len();
            eprintln!(
                "AMS-DESI db={} saved={} requested={} returned={}",
                db.dbnum,
                session,
                ids.len(),
                returned
            );
        }
        anyhow::ensure!(Arc::ptr_eq(&view, &reader.view()?), "MDB snapshot changed");
        eprintln!("AMS-ALL libraries={libraries} requested={expected_rows} missing={missing}");
        anyhow::ensure!(libraries > 0 && expected_rows > 0 && missing == 0);
        Ok(())
    }
}
