//! Independent witnesses for fields not reliably accessible through a single Q.
use super::*;
use e3d_io::{
    RefNo,
    core_rules::RuleSet,
    index::{SpamapRead, SpamapTable, read_spamap},
    record::{
        descriptor::{AttributeExtractionStatus, DescriptorValue, ElementExtraction},
        element::ParsedElement,
    },
    session::DbView,
    spatial::codec::SpamapCodec,
    uda_catalog::{ALL_PLANT_PSEUDO_NOUN_HASH, UdaDefinition},
};

pub(super) fn only_allp(def: &UdaDefinition, noun: u32, parsed: &ParsedElement) -> bool {
    !def.is_pseudo
        && def.applicable_nouns.contains(&ALL_PLANT_PSEUDO_NOUN_HASH)
        && !def.applicable_nouns.contains(&noun)
        && def.stored_value(&parsed.explicit_attributes).is_none()
}

pub(super) fn not_applicable(
    ev: &Evidence,
    id: &str,
    e: &Element,
    obj: &tty::Object,
    name: &str,
    check_storage: bool,
) -> bool {
    let Some(def) = ev.allp_only.get(id).and_then(|m| m.get(name)) else {
        return false;
    };
    let Some(lists) = &obj.lists else {
        return false;
    };
    obj.rejected_udas.contains(name)
        && !ev
            .ambiguous_udas
            .get(id)
            .is_some_and(|names| names.contains(name))
        && !obj.values.contains_key(name)
        && !lists.attlist.contains(name)
        && !lists.udalis.contains(name)
        && !lists.exact.contains_key(name)
        && ev.uda_defs.get(def).is_some_and(|s| s == name)
        && ev.uda_schema.contains_key(def)
        && ev
            .uda_names
            .get(&e.noun)
            .is_some_and(|names| names.contains(name))
        && e.fields
            .get(name)
            .is_some_and(|f| matches!(f.origin.as_str(), "unset" | "uda-default"))
        && (!check_storage
            || ev
                .stored
                .get(id)
                .is_some_and(|s| s.residual.is_empty() && !s.udas.contains_key(name)))
}

pub(super) fn empty_unused(extraction: &ElementExtraction, parsed: &ParsedElement) -> bool {
    let mut slots = extraction
        .attributes
        .iter()
        .filter(|a| a.name.eq_ignore_ascii_case("UNUSED"));
    let Some(a) = slots.next() else { return false };
    let offset = a.storage.location.word_offset() as usize * 4;
    slots.next().is_none()
        && a.hash == e3d_attlib::db1_hash("UNUSED")
        && a.storage_type_code == 4
        && a.storage.storage_words == 2
        && offset > 0
        && a.semantic_type_code.is_none()
        && a.semantic_size.is_none()
        && a.semantics.is_none()
        && a.status == AttributeExtractionStatus::Decoded
        && a.value == Some(DescriptorValue::RefNo(RefNo::new(0, 0)))
        && parsed.implicit_data.get(offset..offset + 8) == Some(&[0; 8][..])
        && !parsed.explicit_attributes.iter().any(|v| v.hash == a.hash)
}

pub(super) fn null_reference(f: &Field) -> bool {
    f.kind == "ref"
        && f.origin == "stored"
        && f.value.as_str().and_then(canonical_ref).as_deref() == Some("0/0")
}

pub(super) fn scalar(key: &str, raw: &str, f: &Field, noun: &str) -> Option<bool> {
    if f.unset {
        return None;
    }
    match (key, f.kind.as_str()) {
        ("NAPP", "int") => Some(f.value.as_i64()? == raw.trim().parse::<i32>().ok()? as i64),
        ("TYPEX", "raw-words" | "int-array") => {
            let words = f.value.as_array()?;
            let stored = match words.as_slice() {
                [n, word] if f.kind == "raw-words" && n.as_u64() == Some(1) => word.as_u64()?,
                [word] if f.kind == "int-array" => word.as_u64()?,
                _ => return None,
            };
            let expected = if raw.trim().eq_ignore_ascii_case(noun) {
                e3d_attlib::db1_hash(noun)
            } else {
                raw.trim().parse::<u32>().ok()?
            };
            Some(stored == u64::from(expected) && expected == e3d_attlib::db1_hash(noun))
        }
        _ => None,
    }
}

pub(super) fn spatial_table(file: &Path, session: u32) -> Option<SpamapTable> {
    let mut view = DbView::open_at(file, session).ok()?;
    match read_spamap(&mut view).ok()? {
        SpamapRead::Table { sesno, table } if sesno == session => Some(table),
        _ => None,
    }
}

pub(super) fn spatial_entry(table: &SpamapTable, r: RefNo, session: u32) -> Option<SpatialIndex> {
    let codec = SpamapCodec::new(RuleSet::confirmed());
    let mut keys = std::collections::BTreeMap::new();
    let mut bounds = [f64::INFINITY; 6];
    bounds[3..].fill(f64::NEG_INFINITY);
    for entry in table.for_refno(r) {
        let words = entry.aabb_words();
        if keys.insert(entry.k(), entry.key0()).is_some()
            || codec.key0_of(&words).ok()?? != entry.key0()
        {
            return None;
        }
        let decoded = codec.decode_words(&words).ok()?.map(|n| n as f64 / 10.);
        for axis in 0..3 {
            if decoded[axis] > decoded[axis + 3] {
                return None;
            }
            bounds[axis] = bounds[axis].min(decoded[axis]);
            bounds[axis + 3] = bounds[axis + 3].max(decoded[axis + 3]);
        }
    }
    (!keys.is_empty()).then_some(SpatialIndex {
        session,
        keys,
        bounds_mm: bounds,
    })
}

fn spatial_keys(f: &Field) -> Option<std::collections::BTreeMap<u32, u32>> {
    let values = f.value.as_array()?;
    let words = match f.kind.as_str() {
        "int-array" => values.as_slice(),
        "raw-words" if values.first()?.as_u64()? == (values.len() - 1) as u64 => &values[1..],
        _ => return None,
    };
    let mut keys = std::collections::BTreeMap::new();
    for (k, value) in words.iter().enumerate() {
        let key = match value.as_i64()? {
            v if v < 0 => i32::try_from(v).ok()? as u32,
            v => u32::try_from(v).ok()?,
        };
        if key != 0x8000_0001 {
            keys.insert(k.try_into().ok()?, key);
        }
    }
    Some(keys)
}

pub(super) fn check_spatial(t: &Ticket, ev: &Evidence, id: &str, f: &Field, report: &mut Report) {
    let index = ev
        .spatial_index
        .get(id)
        .filter(|s| Some(s.session) == u32::try_from(t.end).ok());
    let volume = report.design_bounds_mm.get(id).copied();
    let (Some(index), Some(volume), Some(keys)) = (index, volume, spatial_keys(f)) else {
        return report.gap(
            id,
            "attributes",
            "SPAMAP",
            "缺少同会话空间索引、有效键或 Design 体积范围",
        );
    };
    if index.keys.is_empty()
        || [index.bounds_mm, volume]
            .iter()
            .any(|b| !b.iter().all(|v| v.is_finite()) || (0..3).any(|i| b[i] > b[i + 3]))
    {
        return report.gap(id, "attributes", "SPAMAP", "空间索引或 Design 范围无效");
    }
    let matches = keys == index.keys
        && volume
            .iter()
            .zip(index.bounds_mm)
            .all(|(a, b)| (a - b).abs() <= t.policy.position_mm);
    report.check(
        id,
        "attributes",
        "SPAMAP",
        json!([index.keys, volume]),
        json!([keys, index.bounds_mm]),
        matches,
        "空间键或世界包围盒与同会话索引、Design 不一致",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Ticket, Evidence, String) {
        let mut t = test_ticket();
        t.source_token = "window-43".into();
        let mut ev = Evidence::default();
        let id = "24382/87";
        ev.elements.insert(
            id.into(),
            Element {
                name: "/A".into(),
                noun: "EQUI".into(),
                fields: [(
                    ":ONLY".into(),
                    Field {
                        kind: "unset".into(),
                        origin: "unset".into(),
                        unset: true,
                        ..Default::default()
                    },
                )]
                .into(),
                ..Default::default()
            },
        );
        ev.uda_names.insert("EQUI".into(), [":ONLY".into()].into());
        ev.allp_only
            .insert(id.into(), [(":ONLY".into(), "13292/7".into())].into());
        ev.uda_defs.insert("13292/7".into(), ":ONLY".into());
        ev.uda_schema
            .insert("13292/7".into(), (123, Some("TEXT".into())));
        let log = "VERIFY-0-BEGIN\nEQUIPMENT /A\nRef =24382/87\nType EQUI\nNOUN-ATTLIST-BEGIN\nZZA Name\nName /A\nNOUN-ATTLIST-END\nPUBLIC-BEGIN\nRef =24382/87\nATT-COUNT 1\nUDA-COUNT 0\nEXACT-BEGIN\nName /A\nEXACT-END\nRef =24382/87\nPUBLIC-END\nVERIFY-UDA :ONLY\n(2,204) User defined attribute :Only not valid for element\nVERIFY-0-END";
        (t, ev, log.into())
    }

    fn run(t: &Ticket, ev: &Evidence, log: &str, source: &str) -> Report {
        let mut truth = tty::parse(log, ev);
        truth.source = digest(source);
        let mut report = Report::default();
        compare::attributes(t, ev, &truth, &mut report, false);
        report.complete(ev);
        report
    }

    #[test]
    fn applicability_requires_absence_in_both_lists_and_a_unique_exact_refusal() {
        let (t, mut ev, log) = fixture();
        let id = "24382/87";
        let good = run(&t, &ev, &log, &t.source_token);
        assert_eq!(good.verdict(), "passed", "{:?}", good.findings);
        assert_eq!(good.attributes.checked, 2);
        assert_eq!(good.summary()["not_applicable"], 1);
        assert_eq!(good.not_applicable[id].len(), 1);
        let back: Report = serde_json::from_slice(&serde_json::to_vec(&good).unwrap()).unwrap();
        assert_eq!(back.summary(), good.summary());
        for bad in [
            log.replace("ATT-COUNT 1","ATT-COUNT 2"),
            log.replace("UDA-COUNT 0","UDA-COUNT 1\nUDA-NAME :Only"),
            log.replace("UDA-COUNT 0","UDA-COUNT 1"),
            log.replace("PUBLIC-BEGIN\nRef =24382/87","PUBLIC-BEGIN\nRef =24382/88"),
            log.replace(":Only not",":Only2 not"),
            log.replace("for element","for element\n(2,204) refused"),
            log.replace("EXACT-BEGIN","EXACT-BEGIN\n:Only unset"),
            log.replace("(2,204)","(2,205)"),
            log.replace("VERIFY-0-END","VERIFY-UDA :ONLY\n(2,204) User defined attribute :Only not valid for element\nVERIFY-0-END"),
        ] {
            let r=run(&t,&ev,&bad,&t.source_token);
            assert_eq!(r.verdict(),"incomplete","{bad}");
            assert!(r.not_applicable.is_empty());
        }
        assert_eq!(run(&t, &ev, &log, "other").verdict(), "incomplete");
        let obj = tty::parse(&log, &ev).objects.remove(id).unwrap();
        assert!(!not_applicable(
            &ev,
            id,
            &ev.elements[id],
            &obj,
            ":ONLY",
            true
        ));
        ev.stored.insert(id.into(), Stored::default());
        assert!(not_applicable(
            &ev,
            id,
            &ev.elements[id],
            &obj,
            ":ONLY",
            true
        ));
        ev.stored
            .get_mut(id)
            .unwrap()
            .udas
            .insert(":ONLY".into(), json!(1));
        assert!(!not_applicable(
            &ev,
            id,
            &ev.elements[id],
            &obj,
            ":ONLY",
            true
        ));
        ev.ambiguous_udas.insert(id.into(), [":ONLY".into()].into());
        assert_eq!(run(&t, &ev, &log, &t.source_token).verdict(), "incomplete");
        ev.ambiguous_udas.clear();
        ev.allp_only.clear();
        assert_eq!(run(&t, &ev, &log, &t.source_token).verdict(), "incomplete");
    }

    #[test]
    fn exact_att_recovers_prefix_but_never_a_conflicting_read() {
        let (t, mut ev, log) = fixture();
        ev.allp_only.clear();
        let log = log
            .replace("ZZA Name", "ZZA :Only\n:OnlyFloor 1\nZZA Name")
            .replace("ATT-COUNT 1", "ATT-COUNT 2")
            .replace("UDA-COUNT 0", "UDA-COUNT 1\nUDA-NAME :Only")
            .replace("EXACT-BEGIN", "EXACT-BEGIN\n:Only unset\n:OnlyFloor 1")
            .replace(
                "(2,204) User defined attribute :Only not valid for element",
                ":OnlyFloor 1",
            );
        let report = run(&t, &ev, &log, &t.source_token);
        assert_eq!(report.verdict(), "passed", "{:?}", report.findings);
        assert_eq!(report.attributes.checked, 3);
        assert_ne!(run(&t, &ev, &log, "older").verdict(), "passed");
        for bad in [
            log.replace(
                "VERIFY-UDA :ONLY\n:OnlyFloor 1",
                "VERIFY-UDA :ONLY\n:OnlyFloor 1\n:Only 2",
            ),
            log.replace(
                "VERIFY-UDA :ONLY\n:OnlyFloor 1",
                "VERIFY-UDA :ONLY\n:OnlyFloor 2",
            ),
            log.replace(":Only unset", ":Only unset\n:Only 2"),
            log.replace(":Only unset\n", ""),
            log.replace("UDA-NAME :Only", "UDA-NAME :Other"),
            log.replace(
                "VERIFY-UDA :ONLY\n:OnlyFloor 1",
                "VERIFY-UDA :ONLY\n:Only 2",
            ),
        ] {
            assert_ne!(
                run(&t, &ev, &bad, &t.source_token).verdict(),
                "passed",
                "{bad}"
            );
        }
    }

    #[test]
    fn scalar_shape_and_spatial_key_slots_are_not_interchangeable() {
        let mut f = Field {
            kind: "raw-words".into(),
            value: json!([1, 644698]),
            ..Default::default()
        };
        assert_eq!(scalar("TYPEX", "644698", &f, "SITE"), Some(true));
        assert_eq!(scalar("TYPEX", "644698", &f, "ZONE"), Some(false));
        f.value = json!([2, 644698]);
        assert_eq!(scalar("TYPEX", "644698", &f, "SITE"), None);
        f.kind = "int".into();
        f.value = json!(5);
        assert_eq!(scalar("NAPP", "5", &f, "BOX"), Some(true));
        assert_eq!(scalar("NAPP", "5mm", &f, "BOX"), None);
        let t = test_ticket();
        let mut ev = Evidence::default();
        let id = "24382/88";
        let volume = [-50., -50., -50., 50., 50., 50.];
        ev.spatial_index.insert(
            id.into(),
            SpatialIndex {
                session: t.end as u32,
                keys: [(0, 1399999500)].into(),
                bounds_mm: volume,
            },
        );
        f.kind = "int-array".into();
        f.value = json!([1399999500]);
        let verify = |ev: &Evidence, f: &Field, b: Option<[f64; 6]>| {
            let mut r = Report::default();
            if let Some(b) = b {
                r.design_bounds_mm.insert(id.into(), b);
            }
            check_spatial(&t, ev, id, f, &mut r);
            r.attributes
        };
        assert_eq!(
            verify(&ev, &f, Some(volume)),
            Counts {
                checked: 1,
                ..Default::default()
            }
        );
        assert_eq!(verify(&ev, &f, None).unavailable, 1);
        assert_eq!(verify(&ev, &f, Some([0.; 6])).different, 1);
        f.value = json!([-2147483647, 1399999500]);
        assert_eq!(verify(&ev, &f, Some(volume)).different, 1);
        ev.spatial_index.get_mut(id).unwrap().session += 1;
        assert_eq!(verify(&ev, &f, Some(volume)).unavailable, 1);
    }

    #[test]
    fn reserved_null_is_separate_and_old_evidence_is_never_upgraded_by_name() {
        let (t, mut ev, log) = fixture();
        let id = "24382/87";
        let f = Field {
            kind: "ref".into(),
            origin: "stored".into(),
            value: json!("=0/0"),
            ..Default::default()
        };
        ev.elements
            .get_mut(id)
            .unwrap()
            .fields
            .insert("UNUSED".into(), f);
        assert_eq!(run(&t, &ev, &log, &t.source_token).verdict(), "incomplete");
        ev.empty_unused.insert(id.into());
        let r = run(&t, &ev, &log, &t.source_token);
        assert_eq!(r.summary()["reserved_slots"], 1, "{:?}", r.findings);
        assert_eq!(r.attributes.checked, 2);
        ev.elements
            .get_mut(id)
            .unwrap()
            .fields
            .get_mut("UNUSED")
            .unwrap()
            .value = json!("=24382/88");
        assert_eq!(run(&t, &ev, &log, &t.source_token).verdict(), "incomplete");
    }

    #[test]
    #[ignore = "requires a private AMS Design database copy and the corresponding schema"]
    fn ams_physical_slots_and_index() -> anyhow::Result<()> {
        let file = PathBuf::from(std::env::var_os("AMS_PRIVATE_DESI").context("AMS_PRIVATE_DESI")?);
        let binaries = e3d_io::bundled_schema_root()
            .join("e3d210")
            .join("binaries");
        let schema = crate::e3d_direct::direct_store::DirectSchema::open(&binaries)?;
        eprintln!("AMS sample schema: {}", binaries.display());
        let mut engine = e3d_io::ReadOnlyEngine::open(&file)?;
        let session = engine.session().sesno;
        let set =
            crate::e3d_direct::e3d_collector::open_pinned_set(&schema, &file, "DESI", session)?;
        let table = spatial_table(&file, session).context("SPAMAP")?;
        let mut empty = 0;
        let mut indexed = 0;
        let mut typex = 0;
        for (id, _, _) in engine.indexed_refnos()? {
            let el = set.element(id);
            let Ok(extraction) = el.extraction() else {
                continue;
            };
            if let Some(noun) = extraction.noun_name.as_deref()
                && let Some(a) = extraction.attributes.iter().find(|a| a.name == "TYPEX")
                && let Some(DescriptorValue::RawWords(words)) = &a.value
            {
                let field = Field {
                    kind: "raw-words".into(),
                    value: json!(words),
                    ..Default::default()
                };
                assert_eq!(
                    scalar("TYPEX", &extraction.noun_hash.to_string(), &field, noun),
                    Some(true)
                );
                typex += 1;
            }
            if extraction.attributes.iter().any(|a| a.name == "UNUSED") {
                let parsed = el.parsed()?;
                if empty_unused(&extraction, &parsed) {
                    empty += 1;
                    let mut nonempty = (*parsed).clone();
                    let slot = extraction
                        .attributes
                        .iter()
                        .find(|a| a.name == "UNUSED")
                        .unwrap();
                    nonempty.implicit_data[slot.storage.location.word_offset() as usize * 4] = 1;
                    assert!(!empty_unused(&extraction, &nonempty));
                }
            }
            if let Some(a) = extraction.attributes.iter().find(|a| a.name == "SPAMAP")
                && let Some(DescriptorValue::IntArray(values)) = &a.value
                && let Some(item) = spatial_entry(&table, id, session)
            {
                let f = Field {
                    kind: "int-array".into(),
                    value: json!(values),
                    ..Default::default()
                };
                assert_eq!(spatial_keys(&f).as_ref(), Some(&item.keys));
                indexed += 1;
            }
        }
        eprintln!("session={session} empty={empty} spatial={indexed} typex={typex}");
        assert!(empty > 0 && indexed > 0 && typex > 0);
        Ok(())
    }
}
