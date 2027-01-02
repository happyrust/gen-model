//! Pin both ends of the actual window. The task UI's change list is truncated
//! and the model work list intentionally omits attribute-only changes.
use super::*;
use crate::e3d_direct::element_attributes::{ElementAttributeService, PinnedRead};
use crate::model::record_reader::{ModelRecord, durable_model_records_of_root};
use crate::model_domain::generation_root::{
    self as roots, GenerationNode, refno_from_e3d, refno_to_e3d,
};
use aios_e3d_record::refno_route::refno_dbnum;
use anyhow::{Result, ensure};
use e3d_io::{db_element::DbSet, refno::RefNo};
use std::sync::Arc;

pub(super) fn dependencies(dbnum: u32) -> Result<Map<String>> {
    let (pins, _, _, _, mdb) =
        crate::model::source_inputs::build_base_mdb_sources(aios_core::get_db_option())?;
    let mut files: Vec<_> = pins
        .into_iter()
        .filter(|p| p.dbnum != dbnum as i32)
        .map(|p| p.file)
        .collect();
    files.extend(mdb.dictionary_paths());
    files.sort();
    files.dedup();
    dependency_stamps(&files)
}

fn dependency_stamps(files: &[PathBuf]) -> Result<Map<String>> {
    use rayon::prelude::*;
    // Use the same bounded network I/O pool as the MDB read view. Preserve
    // every path and commit token, including same-number external libraries.
    crate::e3d_direct::mdb_read_store::view_check_pool().install(|| {
        files
            .par_iter()
            .map(|path| dependency_stamp(path, &FrozenSource::capture_cached(path)?))
            .collect()
    })
}

fn dependency_stamp(path: &Path, f: &FrozenSource) -> Result<(String, String)> {
    let key = format!(
        "{}:{}:{}",
        f.db_type(),
        f.dbnum(),
        digest(path.to_string_lossy().as_bytes())
    );
    Ok((key, digest(f.commit_token_json()?)))
}

/// Check the actual copy input too. A dependency can change between the
/// initial inventory and staging, even if it changes back before the final check.
pub(super) fn pinned_dependency(t: &Ticket, path: &Path) -> Result<FrozenSource> {
    let source = FrozenSource::capture(path)?;
    let (key, value) = dependency_stamp(path, &source)?;
    ensure!(t.dependencies.get(&key) == Some(&value), "依赖库版本已变化");
    Ok(source)
}

pub(super) fn verify_source(t: &Ticket) -> Result<FrozenSource> {
    let original = FrozenSource::from_commit_token_json(&t.source_token)?;
    let frozen = session::reopen(&original, t.session_seal.as_ref())?;
    ensure!(
        frozen.dbnum() == t.dbnum as i32
            && frozen.target_sesno() == t.end as u32
            && frozen.db_type().eq_ignore_ascii_case("DESI"),
        "设计会话不匹配"
    );
    let (pins, _) = crate::model::source_inputs::current_mdb_sources()?;
    let mut sources = pins.iter().filter(|p| p.dbnum == t.dbnum as i32);
    ensure!(
        sources.next().is_some_and(|p| frozen.matches_path(&p.file)) && sources.next().is_none(),
        "设计库不在当前 MDB 或身份不唯一"
    );
    ensure!(dependencies(t.dbnum)? == t.dependencies, "依赖库版本已变化");
    ensure!(
        t.rules == RULES
            && t.generator == crate::model::generator_identity::generator_fingerprint(),
        "生成规则不一致"
    );
    Ok(frozen)
}

fn local(t: &Ticket, r: RefNo) -> bool {
    refno_dbnum(refno_from_e3d(r).refno()) == Some(t.dbnum)
}
fn admissible(noun: &str) -> bool {
    !db_metadata(noun)
        && !roots::is_coarse_hierarchy_noun(noun)
        && !matches!(
            noun,
            "FTUB" | "FTUBE" | "TUBI" | "WORL" | "WORLD" | "SITE" | "ZONE"
        )
}
fn resolve(set: &Arc<DbSet>, r: RefNo, units: &[String]) -> Result<Option<RefNo>> {
    let mut failed = false;
    let root = roots::resolve_element_generation_root(refno_from_e3d(r), units, |id| {
        let e = set.element(refno_to_e3d(id));
        let read = || -> Result<GenerationNode> {
            Ok(GenerationNode {
                owner: e.owner()?.map(|x| refno_from_e3d(x.refno())),
                noun: e.element_type()?,
                name: e.stored_name()?.unwrap_or_default(),
            })
        };
        read().map_err(|_| failed = true).ok()
    });
    ensure!(!failed, "属主链未能解析");
    Ok(root
        .filter(|x| admissible(&x.noun))
        .map(|x| refno_to_e3d(x.root)))
}

fn expand(
    t: &Ticket,
    set: &Arc<DbSet>,
    root: RefNo,
    out: &mut Set,
    errors: &mut Set,
) -> Result<()> {
    let mut stack = vec![root];
    while let Some(r) = stack.pop() {
        if !local(t, r) {
            errors.insert(format!("跨库对象 {} 尚无同版证据", id_of(r)));
            continue;
        }
        if !out.insert(id_of(r)) {
            continue;
        }
        let e = set.element(r);
        if e.exists()? {
            stack.extend(e.member_refnos()?);
        }
    }
    Ok(())
}

fn pinned(t: &Ticket, file: &Path, sesno: u32) -> PinnedRead {
    PinnedRead {
        dbnum: t.dbnum as i32,
        db_type: "DESI".into(),
        file: file.to_owned(),
        sesno,
    }
}

// A change of PIPE membership must be checked in pe_owner and ATTLIST. It
// should not schedule every unrelated branch when only complete delivery
// units entered/left the list. A reorder, another PIPE edit, a model target
// or an unaccounted child still falls back to the complete scope.
fn branch_membership_only(
    pipe: RefNo,
    base: &Arc<DbSet>,
    target: &Arc<DbSet>,
    units: &[String],
    plan: &e3d_model::increment::UpdatePlan,
) -> Result<bool> {
    if !roots::is_delivery_unit_noun("BRAN", units)
        || roots::is_delivery_unit_noun("PIPE", units)
        || plan
            .ledger
            .entries()
            .iter()
            .any(|entry| entry.refno == pipe && entry.kind != e3d_model::ChangeKind::MembersChanged)
    {
        return Ok(false);
    }
    let before = base.element(pipe).member_refnos()?;
    let after = target.element(pipe).member_refnos()?;
    let previous: std::collections::HashSet<_> = before.iter().copied().collect();
    let current: std::collections::HashSet<_> = after.iter().copied().collect();
    if before.len() != previous.len()
        || after.len() != current.len()
        || before
            .iter()
            .filter(|r| current.contains(*r))
            .ne(after.iter().filter(|r| previous.contains(*r)))
    {
        return Ok(false);
    }
    for &r in previous.symmetric_difference(&current) {
        let set = if current.contains(&r) { target } else { base };
        if set.element(r).element_type()? != "BRAN"
            || !plan.ledger.entries().iter().any(|e| {
                e.refno == r
                    && matches!(
                        e.kind,
                        e3d_model::ChangeKind::Created
                            | e3d_model::ChangeKind::Deleted
                            | e3d_model::ChangeKind::Reparented
                    )
            })
        {
            return Ok(false);
        }
    }
    Ok(previous != current)
}

// E3D 2.1 ships desvir.dat and attlib.dat without the optional noun catalog.
// Only the intersection of physical storage and attlib semantics is usable.
// Unknown shapes, actual explicit entries and decode failures are not defaults.
fn tty_type_default(
    storage: u32,
    semantic: Option<u32>,
    size: Option<u32>,
) -> Option<&'static str> {
    match (storage, semantic?, size?) {
        (4 | 16, 5, 1) => Some("Nulref"),
        (3, 1, 1) => Some("0"),
        (3, 6, 1) | (10, 4, _) => Some("unset"),
        (6, 2, n) | (7, 1 | 6, n) | (8 | 17, 5, n) if n != 1 => Some("unset"),
        _ => None,
    }
}

fn extract(t: &Ticket, svc: &ElementAttributeService) -> Result<Evidence> {
    let source = verify_source(t)?;
    let pin = pinned(t, source.path(), t.end as u32);
    let target = svc.open_pinned(&pin)?;
    let (uda_catalog, nouns, headings) = svc.verification_catalogs()?;
    let mut evidence = Evidence {
        gaps: t.scope.problems.clone(),
        changes: t.scope.changed.clone(),
        ..Default::default()
    };
    let mut ids = t.scope.changed.clone();
    let mut candidates = t.scope.roots.clone();
    let mut old = Vec::new();
    let units = roots::configured_delivery_unit_types();
    for &(s, end) in &t.scope.windows {
        ensure!(end == t.end as u32 && s < end, "窗口不匹配");
        let base = svc.open_pinned(&pinned(t, source.path(), s))?;
        let window = e3d_model::increment::collect_window(source.path(), s, end)?;
        let plan = e3d_model::increment::plan_update(&base, &target, &window);
        if plan.full_rebuild.is_some() || !plan.report.unresolved.is_empty() {
            evidence
                .gaps
                .insert("源端变更未能全部分类，保留全部索引候选".into());
            ids.extend(window.diff.changes.iter().map(|c| id_of(c.refno())));
        }
        for entry in plan.ledger.entries() {
            let r = entry.refno;
            ids.insert(id_of(r));
            if !t.scope.window_recorded && s == t.start as u32 {
                evidence.changes.insert(id_of(r));
            }
            if !local(t, r) {
                evidence
                    .gaps
                    .insert(format!("变更对象 {} 位于其他库", id_of(r)));
                continue;
            }
            if entry.kind == e3d_model::ChangeKind::MembersChanged
                && entry.noun == "PIPE"
                && branch_membership_only(r, &base, &target, &units, &plan).unwrap_or(false)
            {
                continue;
            }
            for set in [&base, &target] {
                let e = set.element(r);
                if !e.exists()? {
                    continue;
                }
                match resolve(set, r, &units) {
                    Ok(Some(root)) => {
                        candidates.insert(id_of(root));
                    }
                    Ok(None) => {}
                    Err(_) => {
                        evidence.gaps.insert(format!("{} 属主链不完整", id_of(r)));
                    }
                }
                if entry.placement_changed && roots::is_coarse_hierarchy_noun(&e.element_type()?) {
                    for root in roots::enumerate_generation_roots(set, &[r], &units)? {
                        candidates.insert(id_of(refno_to_e3d(root.root)));
                    }
                }
            }
        }
        for &(a, b) in plan
            .regenerate
            .iter()
            .chain(&plan.remove)
            .chain(&plan.regenerate_derived)
        {
            let r = RefNo::new(a, b);
            for set in [&base, &target] {
                if local(t, r) && set.element(r).exists()? {
                    if let Ok(Some(root)) = resolve(set, r, &units) {
                        candidates.insert(id_of(root));
                    }
                }
            }
        }
        old.push(base);
    }
    let mut all_sets = old.clone();
    all_sets.push(target.clone());
    for id in &t.scope.targets {
        let Some(r) = parse_ref(id).filter(|r| local(t, *r)) else {
            evidence.gaps.insert(format!("工作项 {id} 无法在本库定位"));
            continue;
        };
        ids.insert(id.clone());
        for set in &all_sets {
            let element = set.element(r);
            if !element.exists()? {
                continue;
            }
            if roots::is_coarse_hierarchy_noun(&element.element_type()?) {
                for root in roots::enumerate_generation_roots(set, &[r], &units)? {
                    candidates.insert(id_of(refno_to_e3d(root.root)));
                }
            } else {
                match resolve(set, r, &units) {
                    Ok(Some(root)) => {
                        candidates.insert(id_of(root));
                    }
                    _ => {
                        evidence.gaps.insert(format!("工作项 {id} 无法解析生成根"));
                    }
                }
            }
        }
    }
    let mut covered = vec![Set::new(); all_sets.len()];
    for id in candidates {
        let Some(root) = parse_ref(&id).filter(|r| local(t, *r)) else {
            evidence.gaps.insert(format!("根 {id} 无法在本库定位"));
            continue;
        };
        let mut exists = false;
        for (i, set) in all_sets.iter().enumerate() {
            let e = set.element(root);
            if !e.exists()? {
                continue;
            }
            if !admissible(&e.element_type()?) {
                evidence.gaps.insert(format!("{id} 不是有效的生成根"));
                continue;
            }
            exists = true;
            expand(t, set, root, &mut covered[i], &mut evidence.gaps)?;
        }
        if exists {
            evidence.roots.insert(id.clone());
        } else {
            evidence.gaps.insert(format!("根 {id} 在两端都不存在"));
        }
        ids.insert(id);
    }
    for set in covered {
        ids.extend(set)
    }
    let mut spatial_table = None;
    for id in ids {
        let Some(r) = parse_ref(&id).filter(|r| local(t, *r)) else {
            evidence.gaps.insert(format!("对象 {id} 无法路由"));
            continue;
        };
        let mut prior = None;
        for set in &old {
            if set.element(r).exists()? {
                prior = Some(set.element(r));
                break;
            }
        }
        let old_noun = prior.as_ref().map(|x| x.element_type()).transpose()?;
        let Some(a) = svc.read_pinned(&target, &pin, r)? else {
            if let Some(prior) = prior {
                // A failed navigation can also mean "no access". Record the
                // nearest still-live ancestor in the same committed library.
                let mut parent = prior.owner()?;
                let mut visited = Set::new();
                while let Some(owner) = parent {
                    let r = owner.refno();
                    if !local(t, r) || !visited.insert(id_of(r)) {
                        break;
                    }
                    if target.element(r).exists()? {
                        evidence.delete_witnesses.insert(id.clone(), id_of(r));
                        break;
                    }
                    parent = owner.owner()?;
                }
                evidence.elements.insert(
                    id,
                    Element {
                        deleted: true,
                        noun: prior.element_type()?,
                        name: prior.display_name()?.full,
                        owner: prior.owner()?.map(|x| id_of(x.refno())),
                        old_noun,
                        ..Default::default()
                    },
                );
            } else {
                evidence.gaps.insert(format!("对象 {id} 不在两端会话中"));
            }
            continue;
        };
        let obj = target.element(r);
        let noun = a.noun;
        if !a.complete {
            evidence
                .attribute_gaps
                .entry(id.clone())
                .or_default()
                .insert("存在未解码属性、字典问题或类型冲突".into());
        }
        let mut fields = Map::new();
        for a in a.attributes {
            let key = if a.is_uda {
                format!(":{}", a.name.trim_start_matches(':'))
            } else {
                a.name
            }
            .to_ascii_uppercase();
            let field = Field {
                kind: a.value_type,
                origin: a.origin.into(),
                value: a.value,
                unset: a.is_unset,
            };
            if fields.insert(key.clone(), field).is_some() {
                evidence
                    .attribute_gaps
                    .entry(id.clone())
                    .or_default()
                    .insert(format!("属性名 {key} 不唯一"));
            }
        }
        let parsed = obj.parsed()?;
        let noun_hash = obj.noun_hash()?;
        let udas = evidence.uda_names.entry(noun.clone()).or_default();
        {
            let mut applied_names = Set::new();
            for def in uda_catalog.applicable_to(noun_hash) {
                let name = format!(":{}", def.name.trim_start_matches(':').to_ascii_uppercase());
                // materialize_for_element takes the first definition by name.
                // An unset default cannot stand in for a Design expression.
                if !applied_names.insert(name.clone()) {
                    // Only definitions applicable to this noun compete for the name.
                    // A single Q result cannot identify which UKEY it represents.
                    evidence
                        .ambiguous_udas
                        .entry(id.clone())
                        .or_default()
                        .insert(name.clone());
                } else if def.is_pseudo
                    && let Some(field) = fields.get_mut(&name)
                    && field.origin != "uda-stored"
                    && field.origin != "derived"
                {
                    field.origin = "pseudo-unevaluated".into();
                }
                if native::only_allp(def, noun_hash, &parsed)
                    && fields
                        .get(&name)
                        .is_some_and(|f| matches!(f.origin.as_str(), "unset" | "uda-default"))
                {
                    evidence
                        .allp_only
                        .entry(id.clone())
                        .or_default()
                        .insert(name.clone(), id_of(def.refno));
                }
                udas.insert(name.clone());
                evidence.uda_defs.insert(id_of(def.refno), name);
                evidence
                    .uda_schema
                    .insert(id_of(def.refno), (def.key as i32, def.value_type.clone()));
            }
        }
        udas.extend(
            fields
                .keys()
                .filter(|s| s.starts_with(':') && !s.starts_with(":UDA:"))
                .cloned(),
        );
        let mut aliases = Map::new();
        let mut angles = Set::new();
        let extraction = obj.extraction()?;
        if fields.contains_key("UNUSED")
            && native::empty_unused(&extraction, &parsed)
            && nouns
                .as_ref()
                .and_then(|c| c.noun(noun_hash))
                .is_none_or(|n| {
                    !n.attrs
                        .iter()
                        .any(|a| a.name.eq_ignore_ascii_case("UNUSED"))
                })
        {
            evidence.empty_unused.insert(id.clone());
        }
        if fields.contains_key("SPAMAP") {
            let table = spatial_table
                .get_or_insert_with(|| native::spatial_table(source.path(), pin.sesno));
            if let Some(index) = table
                .as_ref()
                .and_then(|table| native::spatial_entry(table, r, pin.sesno))
            {
                evidence.spatial_index.insert(id.clone(), index);
            }
        }
        // e3d_io::tty::read_stream_defaults_as_type_zero: absent WORDs
        // from a template's explicit stream print unset in Q ATT. The
        // template value is still retained for the storage comparison.
        for attr in &extraction.attributes {
            if attr.storage.location.word_offset() == 0
                && let Some(field) = fields.get_mut(&attr.name.to_ascii_uppercase())
                && field.origin == "schema-default"
                && field.kind == "word"
            {
                field.origin = "explicit-stream-default".into();
            }
        }
        let mut tty_defaults = Map::new();
        if nouns.is_none() {
            use e3d_io::record::descriptor::AttributeExtractionStatus::NonImplicit;
            for attr in &extraction.attributes {
                let key = attr.name.to_ascii_uppercase();
                if attr.status != NonImplicit
                    || attr.value.is_some()
                    || key.starts_with(':')
                    || fields.contains_key(&key)
                    || parsed
                        .explicit_attributes
                        .iter()
                        .any(|a| a.hash == attr.hash)
                {
                    continue;
                }
                if let Some(default) = tty_type_default(
                    attr.storage_type_code,
                    attr.semantic_type_code,
                    attr.semantic_size,
                ) {
                    tty_defaults.insert(key, default.to_owned());
                }
            }
        }
        let attributes = extraction
            .attributes
            .iter()
            .map(|a| (a.hash, &a.name))
            .chain(
                nouns
                    .as_ref()
                    .and_then(|c| c.noun(extraction.noun_hash))
                    .into_iter()
                    .flat_map(|n| n.attrs.iter().map(|a| (a.hash, &a.name))),
            );
        for (hash, name) in attributes {
            let key = name.to_uppercase();
            if !fields.contains_key(&key) && !tty_defaults.contains_key(&key) {
                continue;
            }
            for heading in [
                headings.report_name(hash),
                nouns.as_ref().and_then(|c| c.query_heading(hash)),
            ]
            .into_iter()
            .flatten()
            {
                aliases.insert(heading.to_uppercase(), key.clone());
            }
            if nouns
                .as_ref()
                .and_then(|c| c.attribute_fields(hash))
                .and_then(|f| f.fields.get("UNIT"))
                .is_some_and(|u| u["i"] == 773119)
            {
                angles.insert(key);
            }
        }
        let e = Element {
            noun,
            name: obj.display_name()?.full,
            stored_name: obj.stored_name()?,
            fields,
            tty_defaults,
            aliases,
            angles,
            members: obj.member_refnos()?.into_iter().map(id_of).collect(),
            deleted: false,
            owner: obj.owner()?.map(|x| id_of(x.refno())),
            old_noun,
        };
        if let Ok(Some(root)) = resolve(&target, r, &units) {
            evidence.root_of.insert(id.clone(), id_of(root));
        }
        evidence.elements.insert(id, e);
    }
    // TTY prints names for references. Resolve them against the pinned inputs,
    // including owners and catalogue references outside the generated subtree.
    let mut refs = Set::new();
    for (id, e) in &evidence.elements {
        if e.deleted {
            continue;
        }
        evidence.names.insert(id.clone(), e.name.clone());
        refs.extend(e.owner.clone());
        for f in e.fields.values().filter(|f| f.kind.starts_with("ref")) {
            for v in f
                .value
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(std::slice::from_ref(&f.value))
            {
                if let Some(s) = v.as_str().and_then(canonical_ref) {
                    refs.insert(s);
                }
            }
        }
    }
    let (pins, _) = crate::model::source_inputs::current_mdb_sources()?;
    let mut sets = std::collections::BTreeMap::from([(t.dbnum, target.clone())]);
    for id in refs {
        if evidence.names.contains_key(&id) {
            continue;
        }
        let Some(r) = parse_ref(&id) else { continue };
        let Some(db) = refno_dbnum(refno_from_e3d(r).refno()) else {
            continue;
        };
        if let std::collections::btree_map::Entry::Vacant(entry) = sets.entry(db) {
            let Some(p) = pins.iter().find(|p| p.dbnum == db as i32) else {
                continue;
            };
            let Ok(f) = FrozenSource::capture_cached(&p.file) else {
                continue;
            };
            let Ok(set) = svc.open_pinned(&PinnedRead {
                dbnum: p.dbnum,
                db_type: p.db_type.clone(),
                file: p.file.clone(),
                sesno: f.target_sesno(),
            }) else {
                continue;
            };
            entry.insert(set);
        }
        if let Ok(name) = sets[&db].element(r).display_name() {
            evidence.names.insert(id, name.full);
        }
    }
    if evidence.elements.is_empty() && t.changed_count > 0 && !t.scope.window_recorded {
        evidence
            .gaps
            .insert("增量包含变更但无法确定对象清单".into());
    }
    verify_source(t)?;
    Ok(evidence)
}

pub(super) async fn parsed(t: &Ticket) -> Result<Evidence> {
    let ticket = t.clone();
    tokio::task::spawn_blocking(move || {
        let service = ElementAttributeService::for_verification(&ticket.project, &ticket.mdb)?;
        extract(&ticket, &service)
    })
    .await?
}

pub(super) fn instance(root: &str, record: ModelRecord) -> Instance {
    let i = record.inst;
    let min = i.world_aabb.mins;
    let max = i.world_aabb.maxs;
    let world = i.world_trans.to_matrix();
    Instance {
        root: root.into(),
        refno: id_of(refno_to_e3d(i.refno)),
        tube: record.tube.map(|t| {
            (
                canonical_ref(&t.from).unwrap_or_default(),
                canonical_ref(&t.to).unwrap_or_default(),
                t.ordinal,
            )
        }),
        translation: i.world_trans.translation.to_array().map(f64::from),
        rotation: i.world_trans.rotation.to_array().map(f64::from),
        bounds: [min.x, min.y, min.z, max.x, max.y, max.z].map(f64::from),
        meshes: i
            .insts
            .into_iter()
            .map(|g| {
                (
                    g.geo_hash,
                    (world * g.transform.to_matrix()).to_cols_array(),
                )
            })
            .collect(),
    }
}

fn normalize_link(v: &Value) -> String {
    canonical_ref(v.as_str().unwrap_or_default()).unwrap_or_else(|| v.to_string())
}
fn rows(response: &mut surrealdb::Response, index: usize) -> Result<Vec<Value>> {
    let value: surrealdb::Value = response.take(index)?;
    let raw = value.into_inner().into_json();
    Ok(raw.as_array().context("数据库投影格式无效")?.clone())
}

fn safe_noun(noun: &str) -> bool {
    noun.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
        && noun
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

async fn storage(db: &Db, evidence: &mut Evidence) -> Result<()> {
    // Traverse the persisted relation in both directions. Filtering the whole
    // pe_owner table by in/out scans it twice per element on sites without
    // secondary indexes. Keep the stored edge id order (the owner slot).
    // Point-lookup batches keep a failed page from looking like empty rows.
    let ids: Vec<_> = evidence.elements.keys().cloned().collect();
    for group in ids.chunks(40) {
        let mut sql = String::new();
        for id in group {
            let e = &evidence.elements[id];
            let key = id_of(parse_ref(id).context("RefNo 无效")?).replace('/', "_");
            ensure!(safe_noun(&e.noun), "类型表名无效");
            let noun = &e.noun;
            sql.push_str(&format!(
                "SELECT * FROM pe:⟨{key}⟩;
                 SELECT * FROM ⟨{noun}⟩:⟨{key}⟩;
                 SELECT TYPE, refno, udas, udas.u.UDNA AS names, udas.u.UKEY AS def_keys,
                     udas.u.UTYP AS def_types FROM ATT_UDA:⟨{key}⟩;
                 SELECT VALUE record::id(out) FROM pe:⟨{key}⟩->pe_owner;
                 SELECT in, id FROM pe:⟨{key}⟩<-pe_owner ORDER BY id;
                "
            ));
            if e.deleted {
                sql.push_str(&format!("SELECT VALUE id FROM inst_relate WHERE in=pe:⟨{key}⟩ LIMIT 1;
                    SELECT VALUE id FROM tubi_relate WHERE in=pe:⟨{key}⟩ OR leave=pe:⟨{key}⟩ OR arrive=pe:⟨{key}⟩ LIMIT 1;"));
            }
            if let Some(old) = e.old_noun.as_deref().filter(|old| *old != noun) {
                ensure!(safe_noun(old), "历史类型表名无效");
                sql.push_str(&format!("SELECT VALUE id FROM ⟨{old}⟩:⟨{key}⟩;"));
            }
        }
        let mut result = db.query(sql).await?.check()?;
        let mut i = 0;
        for id in group {
            let e = &evidence.elements[id];
            let mut next = || {
                i += 1;
                rows(&mut result, i - 1)
            };
            let mut stored = Stored {
                pe: next()?.pop().unwrap_or_default(),
                row: next()?.pop().unwrap_or_default(),
                ..Default::default()
            };
            for row in next()? {
                if e.deleted {
                    stored.residual.push("ATT_UDA".into());
                }
                if row["TYPE"] != e.noun || !typed_link(&row["refno"], &e.noun, id) {
                    stored.residual.push("ATT_UDA 对象链接或类型错误".into());
                }
                let entries = row["udas"].as_array().context("UDA 记录损坏")?;
                for (index, a) in entries.iter().enumerate() {
                    let def = normalize_link(&a["u"]);
                    if !typed_link(&a["u"], "UDA", &def) {
                        stored.residual.push("UDA 定义链接类型错误".into());
                    }
                    if let Some((key, kind)) = evidence.uda_schema.get(&def) {
                        if row["def_keys"][index].as_i64() != Some(i64::from(*key)) {
                            stored.residual.push(format!("UDA 定义键不一致 {def}"));
                        }
                        if let Some(kind) = kind
                            && !row["def_types"][index]
                                .as_str()
                                .is_some_and(|v| v.eq_ignore_ascii_case(kind))
                        {
                            stored.residual.push(format!("UDA 数据类型不一致 {def}"));
                        }
                    }
                    let name = evidence.uda_defs.get(&def).cloned().or_else(|| {
                        row["names"][index]
                            .as_str()
                            .map(|s| format!(":{}", s.trim_start_matches(':').to_uppercase()))
                    });
                    if let Some(name) = name {
                        if !evidence.uda_defs.contains_key(&def)
                            || !evidence
                                .uda_names
                                .get(&e.noun)
                                .is_some_and(|set| set.contains(&name))
                        {
                            stored
                                .residual
                                .push(format!("UDA 引用了未声明的定义 {def}"));
                        }
                        if let Some(db_name) = row["names"][index].as_str() {
                            if name.trim_start_matches(':')
                                != db_name.trim_start_matches(':').to_uppercase()
                            {
                                stored.residual.push(format!("UDA 定义不一致 {def}"));
                            }
                        } else {
                            stored.residual.push(format!("UDA 定义未落库 {def}"));
                        }
                        if stored.udas.insert(name.clone(), a["v"].clone()).is_some() {
                            stored.residual.push(format!("重复 UDA {name}"));
                        }
                    } else {
                        stored.residual.push(format!("无效 UDA 定义 {def}"));
                    }
                }
            }
            stored.owners = next()?.iter().map(normalize_link).collect();
            stored.children = next()?.iter().map(|x| normalize_link(&x["in"])).collect();
            if e.deleted {
                for table in ["inst_relate", "tubi_relate"] {
                    if !next()?.is_empty() {
                        stored.residual.push(table.into())
                    }
                }
            }
            if let Some(old) = e.old_noun.as_deref().filter(|old| *old != e.noun) {
                if !next()?.is_empty() {
                    stored.residual.push(old.into());
                }
            }
            evidence.stored.insert(id.clone(), stored);
        }
    }
    Ok(())
}

async fn current(db: &Db, t: &Ticket) -> Result<bool> {
    let rows:Vec<bool>=db.query(
        "SELECT VALUE (marker!=NONE AND marker = (SELECT VALUE finished_at FROM ONLY type::thing('dbnum_write_state',$library))
        AND (SELECT VALUE status FROM ONLY type::thing('dbnum_write_state',$library)) = 'finished'
        AND (SELECT VALUE applied_sesno FROM ONLY type::thing('dbnum_watermark',$library)) = $target)
        FROM type::thing('rvm_increment_job',$key) WHERE site=$site AND status='capturing';")
        .bind(("library",t.dbnum)).bind(("target",t.end)).bind(("key",t.key.clone())).bind(("site",t.site.clone()))
        .await?.check()?.take(0)?;
    Ok(rows == [true])
}

// Capture bytes once per unique asset. Even primitive numeric keys need an
// immutable copy: they do not carry a SHA-256 that can be checked on retry.
fn pin_meshes(ev: &mut Evidence, source: &Path, dest: &Path) {
    let mut seen = Set::new();
    for i in &ev.instances {
        for (key, _) in &i.meshes {
            if !seen.insert(key.clone()) {
                continue;
            }
            let capture = || -> Result<String> {
                ensure!(
                    crate::model::mesh_store::is_valid_mesh_key(key),
                    "无效网格键"
                );
                let path = source.join(format!("{key}.mesh"));
                let bytes = std::fs::read(path)?;
                ensure!(!bytes.is_empty(), "网格为空");
                store::save(&dest.join(format!("{key}.mesh")), &bytes)
            };
            if let Ok(hash) = capture() {
                ev.mesh_sha256.insert(key.clone(), hash);
            } else {
                ev.gaps
                    .insert(format!("{} 提交时网格文件缺失或无法固定", i.refno));
            }
        }
    }
    // A failed copy can leave a file from an interrupted capture in dest.
    // Only a complete, hashed set of meshes may be used for this instance.
    for instance in &mut ev.instances {
        if instance
            .meshes
            .iter()
            .any(|(key, _)| !ev.mesh_sha256.contains_key(key))
        {
            instance.meshes.clear();
        }
    }
}

const CHANGED: &str = "提交世代或数据水位已变化，不能用新批次补采";
const PARSE: &str = "无法固定原会话解析，请检查设计版本、MDB 依赖与字典";
const READ: &str = "落库属性取证失败，请检查数据库和属性记录";
const SAVE: &str = "提交证据写入失败，请检查目录权限和可用空间";
pub(super) fn failure_note(e: &anyhow::Error) -> &'static str {
    [CHANGED, PARSE, READ, SAVE]
        .into_iter()
        .find(|s| *s == e.to_string())
        .unwrap_or("提交取证失败，请检查数据库连接与批次版本")
}

pub(super) async fn persist(db: &Db, t: &Ticket) -> Result<()> {
    ensure!(current(db, t).await?, "{CHANGED}");
    let start = std::time::Instant::now();
    let mut ev = parsed(t).await.context(PARSE)?;
    let parse_ms = start.elapsed().as_millis();
    let path = store::dir(&t.key).context(SAVE)?;
    // Pin mutable model rows and mesh bytes before the potentially slow attribute reads.
    for root in &ev.roots {
        let id = refno_from_e3d(parse_ref(root).context("根标识无效")?);
        match durable_model_records_of_root(db, id).await {
            Ok(rows) => ev
                .instances
                .extend(rows.into_iter().map(|row| instance(root, row))),
            Err(_) => {
                ev.unreadable_roots.insert(root.clone());
            }
        }
    }
    let mesh_dir = path.join("meshes");
    let mut ev = tokio::task::spawn_blocking(move || {
        pin_meshes(&mut ev, &crate::options::meshes_dir(), &mesh_dir);
        ev
    })
    .await
    .context(SAVE)?;
    let model_ms = start.elapsed().as_millis() - parse_ms;
    storage(db, &mut ev).await.context(READ)?;
    let read_ms = start.elapsed().as_millis() - parse_ms - model_ms;
    let expected = ev
        .roots
        .iter()
        .filter(|id| !ev.elements.get(*id).is_some_and(|e| e.deleted))
        .count();
    println!(
        "[RVM] dbnum={} objects={} roots={} parse_ms={parse_ms} storage_ms={read_ms} model_ms={model_ms}",
        t.dbnum,
        ev.elements.len(),
        ev.roots.len(),
    );
    let hash = tokio::task::spawn_blocking(move || -> Result<String> {
        let bytes = serde_json::to_vec(&ev)?;
        let hash = digest(&bytes);
        store::save(&path.join(format!("{hash}.json")), &bytes)
    })
    .await?
    .context(SAVE)?;
    ensure!(current(db, t).await?, "{CHANGED}");
    publish(db, t, hash, expected).await
}

pub(super) async fn publish(db: &Db, t: &Ticket, hash: String, expected: usize) -> Result<()> {
    let changed:Vec<String>=db.query("UPDATE type::thing('rvm_increment_job',$key)
        SET status='pending', captured_ms=time::millis(time::now()), evidence_hash=$hash, expected_roots=$expected, note=NONE
        WHERE site=$site AND status='capturing' AND marker=(SELECT VALUE finished_at FROM ONLY type::thing('dbnum_write_state',$library))
        AND (SELECT VALUE status FROM ONLY type::thing('dbnum_write_state',$library))='finished'
        AND (SELECT VALUE applied_sesno FROM ONLY type::thing('dbnum_watermark',$library))=$target
        RETURN VALUE job_key;")
        .bind(("key",t.key.clone())).bind(("site",t.site.clone())).bind(("hash",hash)).bind(("expected",expected))
        .bind(("library",t.dbnum)).bind(("target",t.end)).await?.check()?.take(0)?;
    ensure!(!changed.is_empty(), "{CHANGED}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tty_defaults_require_matching_physical_and_logical_types() {
        for (code, semantic, size, expected) in [
            (4, 5, 1, "Nulref"),
            (16, 5, 1, "Nulref"),
            (3, 1, 1, "0"),
            (3, 6, 1, "unset"),
            (10, 4, 120, "unset"),
            (8, 5, 500, "unset"),
            (17, 5, 10, "unset"),
            (6, 2, 100, "unset"),
            (7, 1, 500, "unset"),
        ] {
            assert_eq!(
                tty_type_default(code, Some(semantic), Some(size)),
                Some(expected)
            );
        }
        assert_eq!(tty_type_default(4, Some(1), Some(1)), None);
        assert_eq!(tty_type_default(3, Some(1), Some(12)), None);
        assert_eq!(tty_type_default(14, Some(1), Some(1)), None);
        assert_eq!(tty_type_default(3, None, Some(1)), None);
        assert_eq!(tty_type_default(4, Some(5), None), None);
    }

    #[test]
    fn ams_pipe_membership_keeps_original_branches_outside_new_delivery_units() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("ams8000_0001");
        let zip = std::fs::File::open(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/sessions/ams8000-equi-move-chain/db8000-sesno725-731.zip"),
        )?;
        let mut archive = zip::ZipArchive::new(zip)?;
        std::io::copy(
            &mut archive.by_name("final/ams8000_0001")?,
            &mut std::fs::File::create(&source)?,
        )?;
        let schema = crate::e3d_direct::direct_store::DirectSchema::open_from_env()?;
        let open =
            |s| crate::e3d_direct::e3d_collector::open_pinned_set(&schema, &source, "DESI", s);
        let (base, target) = (open(366)?, open(368)?);
        let window = e3d_model::increment::collect_window(&source, 366, 368)?;
        let plan = e3d_model::increment::plan_update(&base, &target, &window);
        let pipe = RefNo::new(24384, 23225);
        let units = vec!["BRAN".into()];
        assert!(
            branch_membership_only(pipe, &base, &target, &units, &plan)?,
            "{:?}",
            plan.ledger.entries()
        );
        assert!(!branch_membership_only(
            pipe,
            &base,
            &target,
            &["PIPE".into()],
            &plan
        )?);
        assert!(!plan.regenerate.contains(&(pipe.word0, pipe.word1)));
        for r in [RefNo::new(32576, 63), RefNo::new(32576, 73)] {
            assert_eq!(resolve(&target, r, &units)?, Some(r));
        }
        let bend = target.element(RefNo::new(32576, 65));
        let parsed = bend.extraction()?;
        let clutch = parsed
            .attributes
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case("CLUTCH"))
            .unwrap();
        assert_eq!(
            clutch.status,
            e3d_io::record::descriptor::AttributeExtractionStatus::TemplateDefault
        );
        assert_eq!(clutch.storage.location.word_offset(), 0);
        Ok(())
    }

    #[test]
    fn parallel_inventory_keeps_same_number_libraries_and_rejects_replacements() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let a = dir.path().join("ams8000_0001");
        let b = dir.path().join("other8000_0001");
        let zip = std::fs::File::open(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/sessions/ams8000-equi-move-chain/db8000-sesno725-731.zip"),
        )?;
        let mut archive = zip::ZipArchive::new(zip)?;
        std::io::copy(
            &mut archive.by_name("final/ams8000_0001")?,
            &mut std::fs::File::create(&a)?,
        )?;
        std::fs::copy(&a, &b)?;
        let mut t = test_ticket();
        t.dependencies = dependency_stamps(&[a.clone(), b.clone()])?;
        assert_eq!(t.dependencies.len(), 2);
        assert_eq!(t.dependencies, dependency_stamps(&[b.clone(), a.clone()])?);
        for p in [&a, &b] {
            let f = FrozenSource::capture(p)?;
            let key = format!("DESI:8000:{}", digest(p.to_string_lossy().as_bytes()));
            assert_eq!(t.dependencies[&key], digest(f.commit_token_json()?));
            assert_eq!(pinned_dependency(&t, p)?, f);
        }
        std::fs::rename(&b, dir.path().join("old"))?;
        assert!(dependency_stamps(&[a.clone(), b.clone()]).is_err());
        std::fs::copy(&a, &b)?;
        assert_ne!(t.dependencies, dependency_stamps(&[a.clone(), b.clone()])?);
        assert!(pinned_dependency(&t, &b).is_err());
        assert!(pinned_dependency(&t, &a).is_ok());
        Ok(())
    }

    #[test]
    fn mesh_bytes_are_frozen_and_missing_assets_cannot_be_filled_from_a_newer_batch() -> Result<()>
    {
        let root = tempfile::tempdir()?;
        let dest = root.path().join("frozen");
        let live = root.path().join("42.mesh");
        std::fs::write(&live, b"first")?;
        let mut ev = Evidence::default();
        ev.instances.push(Instance {
            refno: "24384/123".into(),
            meshes: vec![("42".into(), [0.; 16]), ("missing".into(), [0.; 16])],
            ..Default::default()
        });
        pin_meshes(&mut ev, root.path(), &dest);
        std::fs::write(live, b"newer")?;
        assert_eq!(ev.mesh_sha256["42"], digest(b"first"));
        assert_eq!(std::fs::read(dest.join("42.mesh"))?, b"first");
        assert!(!ev.mesh_sha256.contains_key("missing"));
        assert!(ev.instances[0].meshes.is_empty());
        assert_eq!(ev.gaps.len(), 1);
        Ok(())
    }
    #[tokio::test]
    async fn recovery_never_reads_a_later_writer_even_at_the_same_watermark() -> Result<()> {
        let db = surrealdb::engine::any::connect("mem://").await?;
        db.use_ns("v").use_db("marker").await?;
        let t = test_ticket();
        db.query(
            "CREATE dbnum_watermark:8000 SET applied_sesno=727;
            CREATE dbnum_write_state:8000 SET status='finished',finished_at=time::now();
            CREATE type::thing('rvm_increment_job',$key) SET site=$site, status='capturing',
              marker=(SELECT VALUE finished_at FROM ONLY dbnum_write_state:8000);",
        )
        .bind(("site", t.site.clone()))
        .bind(("key", t.key.clone()))
        .await?
        .check()?;
        assert!(current(&db, &t).await?);
        db.query("UPDATE dbnum_watermark:8000 SET applied_sesno=728;")
            .await?
            .check()?;
        assert!(!current(&db, &t).await?);
        db.query(
            "UPDATE dbnum_watermark:8000 SET applied_sesno=727;
            UPDATE dbnum_write_state:8000 SET finished_at=finished_at+1s;",
        )
        .await?
        .check()?;
        assert!(!current(&db, &t).await?);
        Ok(())
    }

    #[tokio::test]
    async fn owner_edges_keep_numeric_slot_order_and_duplicate_or_orphan_links() -> Result<()> {
        let db = surrealdb::engine::any::connect("mem://").await?;
        db.use_ns("v").use_db("edges").await?;
        // No pe records: dangling edges must still prevent a clean deletion.
        db.query(
            "INSERT RELATION INTO pe_owner [
            {id:pe_owner:[pe:⟨24384_10⟩,10], in:pe:⟨24384_11⟩, out:pe:⟨24384_10⟩},
            {id:pe_owner:[pe:⟨24384_10⟩,2], in:pe:⟨24384_12⟩, out:pe:⟨24384_10⟩},
            {id:pe_owner:[pe:⟨24384_8⟩,1], in:pe:⟨24384_10⟩, out:pe:⟨24384_8⟩},
            {id:pe_owner:[pe:⟨24384_9⟩,0], in:pe:⟨24384_10⟩, out:pe:⟨24384_9⟩}
        ];",
        )
        .await?
        .check()?;
        let id = "24384/10";
        let mut ev = Evidence::default();
        ev.elements.insert(
            id.into(),
            Element {
                noun: "EQUI".into(),
                deleted: true,
                ..Default::default()
            },
        );
        storage(&db, &mut ev).await?;
        let stored = &ev.stored[id];
        assert_eq!(stored.children, ["24384/12", "24384/11"]);
        let mut owners = stored.owners.clone();
        owners.sort();
        assert_eq!(owners, ["24384/8", "24384/9"]);
        let mut report = Report::default();
        compare::attributes(
            &test_ticket(),
            &ev,
            &tty::Truth::default(),
            &mut report,
            true,
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.field == "pe_owner.out" && !f.gap)
        );
        Ok(())
    }

    #[tokio::test]
    async fn actual_rows_detect_attribute_only_updates_wrong_uda_definition_and_delete_residue()
    -> Result<()> {
        let db = surrealdb::engine::any::connect("mem://").await?;
        db.use_ns("v").use_db("rows").await?;
        db.query("CREATE pe:⟨24384_10⟩ SET name='/E',noun='EQUI',dbnum=8000,refno=EQUI:⟨24384_10⟩,sesno=727,owner=pe:⟨24384_9⟩;
            CREATE EQUI:⟨24384_10⟩ SET TYPE='EQUI',REFNO=pe:⟨24384_10⟩,NAME='/E',OWNER=pe:⟨24384_9⟩,DESC='new';
            INSERT RELATION INTO pe_owner [{id:pe_owner:[pe:⟨24384_9⟩,0],in:pe:⟨24384_10⟩,out:pe:⟨24384_9⟩},
                {id:pe_owner:[pe:⟨24384_10⟩,0],in:pe:⟨24384_11⟩,out:pe:⟨24384_10⟩}];
            CREATE UDA:⟨21000_1⟩ SET UDNA=':LOAD',UKEY=-3,UTYP='INTE';
            CREATE UDA:⟨21000_2⟩ SET UDNA=':LOAD';
            CREATE ATT_UDA:⟨24384_10⟩ SET TYPE='EQUI',refno=EQUI:⟨24384_10⟩,udas=[{u:UDA:⟨21000_1⟩,v:5}];").await?.check()?;
        let t = test_ticket();
        let id = "24384/10";
        let mut ev = Evidence::default();
        ev.changes.insert(id.into());
        ev.uda_defs.insert("21000/1".into(), ":LOAD".into());
        ev.uda_schema
            .insert("21000/1".into(), (-3, Some("INTE".into())));
        ev.uda_names.insert("EQUI".into(), [":LOAD".into()].into());
        ev.elements.insert(
            id.into(),
            Element {
                name: "/E".into(),
                stored_name: Some("/E".into()),
                noun: "EQUI".into(),
                owner: Some("24384/9".into()),
                members: vec!["24384/11".into()],
                fields: [
                    (
                        "DESC".into(),
                        Field {
                            value: json!("new"),
                            kind: "text".into(),
                            origin: "explicit".into(),
                            unset: false,
                        },
                    ),
                    (
                        ":LOAD".into(),
                        Field {
                            value: json!(5),
                            kind: "int".into(),
                            origin: "uda-stored".into(),
                            unset: false,
                        },
                    ),
                ]
                .into(),
                ..Default::default()
            },
        );
        let mut truth = tty::Truth::default();
        truth.objects.insert(
            id.into(),
            tty::Object {
                name: "/E".into(),
                noun: "EQUI".into(),
                values: [
                    ("Description".into(), "new".into()),
                    (":LOAD".into(), "5".into()),
                ]
                .into(),
                ..Default::default()
            },
        );
        let run = |ev: &Evidence| {
            let mut report = Report::default();
            compare::attributes(&t, ev, &truth, &mut report, true);
            report.complete(ev);
            report
        };
        storage(&db, &mut ev).await?;
        let good = run(&ev);
        assert_eq!(
            good.verdict(),
            "passed",
            "{:?} {:?}",
            ev.stored,
            good.findings
        );
        let mut single = t.clone();
        single.start = single.end;
        single.sessions = vec![727];
        let mut checked = Report::default();
        compare::attributes(&single, &ev, &truth, &mut checked, true);
        checked.complete(&ev);
        assert_eq!(checked.verdict(), "passed");
        let mut outdated = ev.clone();
        outdated.stored.get_mut(id).unwrap().pe["sesno"] = json!(726);
        let mut checked = Report::default();
        compare::attributes(&single, &outdated, &truth, &mut checked, true);
        assert!(
            checked
                .findings
                .iter()
                .any(|f| f.field == "pe.sesno" && !f.gap)
        );
        let mut unknown = ev.clone();
        let mut unresolved = unknown.elements[id].fields[":LOAD"].clone();
        unresolved.value = json!("JS");
        unknown
            .elements
            .get_mut(id)
            .unwrap()
            .fields
            .insert(":UDA:2902D6E2".into(), unresolved);
        let gap = run(&unknown);
        assert_eq!(gap.verdict(), "incomplete");
        assert_eq!(gap.storage.different, 0);
        assert!(
            gap.findings
                .iter()
                .any(|f| f.gap && f.reason.contains("字典定义"))
        );
        assert_eq!(
            gap.findings
                .iter()
                .filter(|f| f.field == ":UDA:2902D6E2")
                .count(),
            1
        );
        db.query(
            "UPDATE UDA:⟨21000_1⟩ SET UKEY=9,UTYP='REAL';
            UPDATE EQUI:⟨24384_10⟩ SET OWNER=pe:⟨24384_8⟩, REFNO=pe:⟨24384_11⟩;",
        )
        .await?
        .check()?;
        storage(&db, &mut ev).await?;
        let wrong = run(&ev);
        assert!(wrong.findings.iter().any(|f| f.field == "noun.OWNER"));
        assert!(wrong.findings.iter().any(|f| f.field == "noun.REFNO"));
        assert!(ev.stored[id].residual.iter().any(|s| s.contains("定义键")));
        assert!(
            ev.stored[id]
                .residual
                .iter()
                .any(|s| s.contains("数据类型"))
        );
        db.query(
            "UPDATE EQUI:⟨24384_10⟩ SET DESC='old';
            UPDATE ATT_UDA:⟨24384_10⟩ SET udas=[{u:UDA:⟨21000_2⟩,v:5}];",
        )
        .await?
        .check()?;
        storage(&db, &mut ev).await?;
        let bad = run(&ev);
        assert!(
            bad.findings
                .iter()
                .any(|f| f.field == "DESC" && f.actual == "old")
        );
        assert!(
            bad.findings.iter().any(|f| f.field == "residual"),
            "{:?}",
            ev.stored
        );
        ev.elements.get_mut(id).unwrap().deleted = true;
        storage(&db, &mut ev).await?;
        assert!(ev.stored[id].residual.contains(&"ATT_UDA".to_owned()));
        assert!(
            run(&ev)
                .findings
                .iter()
                .any(|f| f.field == "pe.exists" && !f.gap)
        );
        Ok(())
    }
}
