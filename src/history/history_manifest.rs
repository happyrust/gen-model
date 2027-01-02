//! Membership is always read at the requested session. An optional base is
//! only a hint for reusing geometry already installed by this same client.
use super::element_versions::{SessionSets, resolve_unit_root};
use super::historical_model::{source_fingerprint, source_service};
use super::history_sessions::{SessionPin, Snapshot};
use super::node_diff_summary::DiffScope;
use super::unit_versions::{UnitVersionsError as Error, ensure_delivery_unit};
use crate::model::service::E3dModelService;
use crate::model_domain::generation_root::{configured_delivery_unit_types, is_delivery_unit_noun};
use crate::model_domain::model_impact::attribute_is_metadata_only;
use aios_e3d_record::db_file_header::session_chain;
use e3d_io::record::explicit::{ExplicitAttribute, ExplicitValue};
use e3d_io::{db_element::DbSet, refno::RefNo};
use e3d_model::element_diff::{ElementDiff, diff_element};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::Path,
    sync::Arc,
    time::Instant,
};

#[derive(Clone, Debug, Serialize)]
pub struct Member {
    pub unit_refno: String,
    pub noun: String,
    pub owner: Option<String>,
    /// If true, the identical unit in base_sesno can supply its geometry.
    pub reuse_base: bool,
    #[serde(skip)]
    reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_dbnum: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct ReuseStats {
    pub reasons: BTreeMap<&'static str, usize>,
    pub elapsed_ms: u128,
    pub candidates: BTreeMap<&'static str, usize>,
}

#[derive(Debug, Serialize)]
pub struct Manifest {
    pub scope: DiffScope,
    pub reuse_stats: ReuseStats,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub sources: BTreeMap<u32, SessionPin>,
    pub dbnum: u32,
    pub refno: String,
    pub sesno: u32,
    pub base_sesno: Option<u32>,
    pub session_time: Option<String>,
    pub user: String,
    pub comment: String,
    pub revision: String,
    pub exists: bool,
    pub complete: bool,
    pub total: usize,
    pub next_offset: Option<usize>,
    pub confirm_threshold: usize,
    pub units: Vec<Member>,
}

fn key(r: RefNo) -> String {
    format!("{}_{}", r.word0, r.word1)
}

fn failed(e: impl std::fmt::Display) -> Error {
    Error::new("SOURCE_NOT_FOUND", e)
}

pub(crate) fn revision(file: &Path) -> Result<String, Error> {
    let design = source_fingerprint(file).map_err(failed)?;
    let service=source_service().map_err(failed)?;
    let sources=super::realtime::digest::fingerprint_of(file,&service.pins).map_err(failed)?;
    Ok(format!("{design}-{sources}"))
}

pub fn check_revision(file: &Path, expected: &str) -> Result<(), Error> {
    verify_revision(&revision(file)?, expected)
}

fn verify_revision(actual: &str, expected: &str) -> Result<(), Error> {
    if actual != expected {
        return Err(Error::new(
            "SOURCE_CHANGED",
            "历史数据源已变化，请重新打开回放",
        ));
    }
    Ok(())
}

pub(crate) fn check_geometry_revision(
    service: &E3dModelService,
    dbnum: u32,
    expected: &str,
) -> Result<(), Error> {
    let file = service.source_file(dbnum).map_err(failed)?;
    let design = source_fingerprint(file).map_err(failed)?;
    // A save can change the catalogue within the fingerprint memo's one-second TTL.
    let sources = super::realtime::digest::fingerprint_of(file, &service.pins).map_err(failed)?;
    verify_revision(&format!("{design}-{sources}"), expected)
}

pub(crate) fn validate_units(
    service: &E3dModelService,
    dbnum: u32,
    units: &[RefNo],
    sesno: u32,
    expected: &str,
) -> Result<Option<String>, Error> {
    check_geometry_revision(service, dbnum, expected)?;
    let file = service.source_file(dbnum).map_err(failed)?;
    let stamp = session_chain(file)
        .map_err(failed)?
        .into_iter()
        .find(|s| s.sesno == sesno)
        .ok_or_else(|| Error::new("SESSION_NOT_FOUND", sesno))?;
    let set = SessionSets::open(service, dbnum)?.at(sesno)?;
    let types = configured_delivery_unit_types();
    for &unit in units {
        let root = set.element(unit);
        if !root.exists().map_err(failed)? {
            return Err(Error::new("REFNO_NOT_FOUND", key(unit)));
        }
        ensure_delivery_unit(&root.element_type().map_err(failed)?, &types, unit)?;
    }
    Ok(stamp.rfc3339())
}

type Id = (u32, u32);
fn id(r: RefNo) -> Id {
    (r.word0, r.word1)
}

#[derive(Default)]
struct Invalidations {
    dirty: HashMap<Id, &'static str>,
    candidates: BTreeMap<&'static str, usize>,
}

// Anonymous UDA values have no dictionary name in a pinned session. The
// geometry evaluator consumes numeric UDAs. Only decoded text on every
// present side is safe here. Unknown storage and duplicate slots fail closed.
fn text_slot(hash: u32, attrs: &[ExplicitAttribute]) -> Option<bool> {
    let mut slots = attrs.iter().filter(|a| a.hash == hash);
    let a = slots.next()?;
    Some(slots.next().is_none() && a.is_uda && matches!(a.value, ExplicitValue::Text(_)))
}

fn classify(
    diff: &ElementDiff,
    old: &[ExplicitAttribute],
    new: &[ExplicitAttribute],
) -> &'static str {
    if diff.owner_changed.is_some() {
        return "owner_changed";
    }
    if diff.type_changed.is_some() {
        return "geometry_input";
    }
    // These grouping nodes never generate their own geometry. Their
    // child lists are read afresh at the target. Moves, insertions and
    // removals still invalidate each affected child on both sides.
    let container = matches!(diff.noun.as_str(), "WORL" | "WORLD" | "SITE" | "ZONE");
    if diff.members.is_some() && !container {
        return "geometry_input";
    }
    if diff.opaque || diff.noun == "TUBI" {
        return "unknown";
    }
    if diff.is_unchanged() {
        return "index_rewrite";
    }
    for name in &diff.attributes {
        if let Some(raw) = name.strip_prefix('#') {
            let Ok(hash) = u32::from_str_radix(raw, 16) else {
                return "unknown";
            };
            let slots = [text_slot(hash, old), text_slot(hash, new)];
            if slots == [None, None] || slots.contains(&Some(false)) {
                return "unknown";
            }
        } else if name.starts_with(':') || !attribute_is_metadata_only(name) {
            return "geometry_input";
        }
    }
    if diff.members.is_some() {
        "container_members"
    } else {
        "metadata"
    }
}

fn invalidations(
    file: &Path,
    sets: &mut SessionSets,
    base: u32,
    target: u32,
    types: &[String],
) -> Result<Invalidations, Error> {
    let window = e3d_model::increment::collect_window(file, base.min(target), base.max(target))
        .map_err(|e| Error::new("INDEX_DIFF_FAILED", e))?;
    let mut result = Invalidations::default();
    let before = sets.at(base)?;
    let after = sets.at(target)?;
    for change in &window.diff.changes {
        let item = change.refno();
        let a = before.element(item);
        let b = after.element(item);
        let exists = [a.exists().map_err(failed)?, b.exists().map_err(failed)?];
        let reason = if exists == [true, true] {
            match (diff_element(&before, &after, item), a.parsed(), b.parsed()) {
                (Ok(diff), Ok(left), Ok(right)) => {
                    classify(&diff, &left.explicit_attributes, &right.explicit_attributes)
                }
                _ => "unknown",
            }
        } else {
            "membership"
        };
        *result.candidates.entry(reason).or_default() += 1;
        if matches!(reason, "index_rewrite" | "metadata" | "container_members") {
            continue;
        }
        result.dirty.insert(id(item), reason);
        // Resolve BOTH ends even on a backward seek. Moving a component
        // invalidates the unit it left as well as the one it joined.
        for (set, present) in [&before, &after].into_iter().zip(exists) {
            if present {
                if let Some((root, _)) = resolve_unit_root(set, item, types).map_err(failed)? {
                    let entry = result.dirty.entry(id(root)).or_insert(reason);
                    if reason == "owner_changed" {
                        *entry = reason;
                    }
                }
            }
        }
    }
    Ok(result)
}

fn enumerate(
    snapshot: &mut Snapshot<'_>,
    root: RefNo,
    first: RefNo,
    types: &[String],
    dirty: Option<&Invalidations>,
    missing: &'static str,
) -> Result<Vec<Member>, Error> {
    let mut result = Vec::new();
    let set = snapshot.set.clone();
    let changed = |r: RefNo| match dirty {
        None => Some(missing),
        Some(ids) => ids.dirty.get(&id(r)).copied(),
    };
    let mut moved = None;
    if dirty.is_some() {
        let mut current = set.element(first);
        let mut parents = HashSet::new();
        loop {
            match current.owner() {
                Ok(None) => break,
                Ok(Some(parent)) if parents.len() < 64 && parents.insert(id(parent.refno())) => {
                    moved = changed(parent.refno());
                    if moved.is_some() {
                        break;
                    }
                    current = parent;
                }
                _ => {
                    moved = Some("unknown");
                    break;
                }
            }
        }
    }
    let mut queue = VecDeque::from([(first, moved)]);
    let mut seen = HashSet::new();
    while let Some((r, parent_dirty)) = queue.pop_front() {
        if !seen.insert(id(r)) {
            return Err(Error::new("HISTORY_INCOMPLETE", "历史清单成员重复或循环"));
        }
        if seen.len() > 200_000 {
            return Err(Error::new(
                "HISTORY_INCOMPLETE",
                "子树超过 200000 个节点，请缩小范围",
            ));
        }
        snapshot.ensure(r.dbno())?;
        let element = set.element(r);
        let noun = element.element_type().map_err(failed)?;
        let foreign = r.dbno() != root.dbno();
        let dirty = if foreign {
            Some("source_changed")
        } else {
            parent_dirty.or_else(|| changed(r))
        };
        if is_delivery_unit_noun(&noun, types) {
            result.push(Member {
                source_dbnum: foreign.then_some(r.dbno()),
                unit_refno: key(r),
                noun,
                reuse_base: dirty.is_none(),
                reason: dirty.unwrap_or("reused"),
                owner: element
                    .owner()
                    .map_err(failed)?
                    .map(|owner| key(owner.refno())),
            });
        } else {
            queue.extend(
                element
                    .member_refnos()
                    .map_err(failed)?
                    .into_iter()
                    .map(|child| (child, dirty)),
            );
        }
    }
    result.sort_unstable_by(|a, b| a.unit_refno.cmp(&b.unit_refno));
    Ok(result)
}

// The per-client base only affects invalidation hints. Never serve hints
// for a different base, scope, unit configuration or project revision.
struct UnitSnapshot {
    scope: DiffScope,
    revision: String,
    types: Vec<String>,
    root: Id,
    dbnum: u32,
    at: u32,
    base: Option<u32>,
    exists: bool,
    members: Vec<Member>,
    sources: BTreeMap<u32, SessionPin>,
    candidates: BTreeMap<&'static str, usize>,
}
type UnitCache = std::sync::Mutex<VecDeque<Arc<UnitSnapshot>>>;
static UNIT_PAGES: std::sync::OnceLock<UnitCache> = std::sync::OnceLock::new();

fn page<T: Clone>(
    rows: &[T],
    offset: usize,
    limit: usize,
) -> Result<(Vec<T>, Option<usize>), Error> {
    if limit == 0 || limit > 5000 || offset > rows.len() {
        return Err(Error::new("INVALID_PAGE", "invalid offset or limit"));
    }
    let end = offset.saturating_add(limit).min(rows.len());
    Ok((
        rows[offset..end].to_vec(),
        (end < rows.len()).then_some(end),
    ))
}

pub fn manifest(
    dbnum: u32,
    root: RefNo,
    sesno: u32,
    expected: Option<&str>,
    offset: usize,
    limit: usize,
    base: Option<u32>,
) -> Result<Manifest, Error> {
    manifest_in_scope(
        dbnum,
        root,
        sesno,
        expected,
        offset,
        limit,
        base,
        DiffScope::Subtree,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn manifest_in_scope(
    dbnum: u32,
    root: RefNo,
    sesno: u32,
    expected: Option<&str>,
    offset: usize,
    limit: usize,
    base: Option<u32>,
    scope: DiffScope,
) -> Result<Manifest, Error> {
    let started = Instant::now();
    if root.dbno() != dbnum {
        return Err(Error::new("INVALID_REFNO", key(root)));
    }
    if (offset > 0 || base.is_some()) && expected.is_none() {
        return Err(Error::new(
            "INVALID_PAGE",
            "continuation requires a revision",
        ));
    }
    let service = source_service().map_err(failed)?;
    let file = service.source_file(dbnum).map_err(failed)?;
    let revision = revision(&file)?;
    if let Some(expected) = expected {
        check_revision(&file, expected)?;
    }
    let chain = session_chain(&file).map_err(failed)?;
    let stamp = chain
        .iter()
        .find(|s| s.sesno == sesno)
        .ok_or_else(|| Error::new("SESSION_NOT_FOUND", sesno))?;
    if let Some(from) = base {
        if !chain.iter().any(|s| s.sesno == from) {
            return Err(Error::new("SESSION_NOT_FOUND", from));
        }
    }
    let types = configured_delivery_unit_types();
    if !(1..=5000).contains(&limit) || offset > 200_000 {
        return Err(Error::new("INVALID_PAGE", "清单分页范围无效"));
    }
    let cache = UNIT_PAGES.get_or_init(Default::default);
    let hit = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|item| {
            item.revision == revision
                && item.scope == scope
                && item.types == types
                && item.root == id(root)
                && item.dbnum == dbnum
                && item.at == sesno
                && item.base == base
        })
        .cloned();
    let data = if let Some(cached) = hit {
        super::history_sessions::verify_pins(&service, cached.sources.values())?;
        cached
    } else {
        let mut sets = SessionSets::open(&service, dbnum)?;
        let set = sets.at(sesno)?;
        let exists = set.element(root).exists().map_err(failed)?;
        // Resolve ownership at the displayed save. A container without its
        // own unit has no geometry in self scope, even if it has descendants.
        let first = if exists {
            let unit = resolve_unit_root(&set, root, &types)
                .map_err(failed)?
                .map(|pair| pair.0);
            match scope {
                DiffScope::Subtree => Some(unit.unwrap_or(root)),
                DiffScope::SelfOnly => unit,
            }
        } else {
            None
        };
        let dirty = if first.is_some() {
            match base {
                None => None,
                Some(from) if from == sesno => Some(Invalidations::default()),
                // A failed optimization must still work as an independent full read.
                Some(from) => invalidations(&file, &mut sets, from, sesno, &types).ok(),
            }
        } else {
            None
        };
        let mut snapshot = Snapshot::new(
            &service,
            set,
            dbnum,
            sesno,
            &revision,
            stamp.local_time().map(|t| t.timestamp()),
        );
        let units = if let Some(first) = first {
            enumerate(
                &mut snapshot,
                root,
                first,
                &types,
                dirty.as_ref(),
                if base.is_none() { "no_base" } else { "unknown" },
            )?
        } else {
            Vec::new()
        };
        snapshot.verify()?;
        check_revision(&file, &revision)?;
        let entry = Arc::new(UnitSnapshot {
            scope,
            revision: revision.clone(),
            types,
            root: id(root),
            dbnum,
            at: sesno,
            base,
            members: units,
            sources: snapshot.foreign,
            candidates: dirty.map(|d| d.candidates).unwrap_or_default(),
            exists,
        });
        if entry.members.len() > limit {
            let mut pages = cache.lock().unwrap_or_else(|e| e.into_inner());
            while !pages.is_empty()
                && (pages.len() >= 5
                    || pages.iter().map(|item| item.members.len()).sum::<usize>()
                        + entry.members.len()
                        > 200_000)
            {
                pages.pop_front();
            }
            pages.push_back(entry.clone());
        }
        entry
    };
    let exists = data.exists;
    let total = data.members.len();
    let (units, next_offset) = page(&data.members, offset, limit)?;
    check_revision(&file, &revision)?;
    let mut reasons = BTreeMap::new();
    for unit in &units {
        *reasons.entry(unit.reason).or_default() += 1;
    }
    Ok(Manifest {
        scope,
        sources: data.sources.clone(),
        reuse_stats: ReuseStats {
            reasons,
            elapsed_ms: started.elapsed().as_millis(),
            candidates: if offset == 0 {
                data.candidates.clone()
            } else {
                BTreeMap::new()
            },
        },
        dbnum,
        refno: key(root),
        sesno,
        base_sesno: base,
        session_time: stamp.rfc3339(),
        user: stamp.user.clone(),
        comment: stamp.comment.clone(),
        revision,
        exists,
        complete: true,
        total,
        next_offset,
        units,
        confirm_threshold: super::node_diff_summary::confirm_threshold_units(),
    })
}

// Read the same pinned database using a depth-first traversal independent
// of the paged manifest. No scene cache, delta hints or API totals are used.
#[cfg(test)]
#[test]
#[ignore = "set AMS_REPLAY_CAPTURE to an ams_capture_frames directory"]
fn verify_ams_members_from_original_records() {
    use std::{collections::BTreeMap, fs};
    let dir = std::path::PathBuf::from(std::env::var_os("AMS_REPLAY_CAPTURE").unwrap());
    let svc = source_service().unwrap();
    let types = configured_delivery_unit_types();
    let mut sets = SessionSets::open(&svc, 8000).unwrap();
    let mut checked = 0usize;
    let mut memberships = 0usize;
    for path in fs::read_dir(dir).unwrap() {
        let path = path.unwrap().path();
        if !path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("manifest-")
        {
            continue;
        }
        let raw = fs::read_to_string(path).unwrap();
        let m: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let sesno = m["sesno"].as_u64().unwrap() as u32;
        let root = crate::model::service::parse_refno(m["refno"].as_str().unwrap()).unwrap();
        let db = sets.at(sesno).unwrap();
        let mut stack = vec![root];
        let mut seen = HashSet::new();
        let mut actual = BTreeMap::new();
        while let Some(r) = stack.pop() {
            assert!(seen.insert(id(r)), "duplicate at {sesno} {r:?}");
            let el = db.element(r);
            let noun = el.element_type().unwrap();
            if types.iter().any(|kind| kind.eq_ignore_ascii_case(&noun)) {
                actual.insert(key(r), (noun, el.owner().unwrap().map(|x| key(x.refno()))));
            } else {
                stack.extend(el.member_refnos().unwrap());
            }
        }
        let mut members = BTreeMap::new();
        for unit in m["units"].as_array().unwrap() {
            let name = unit["unit_refno"].as_str().unwrap().to_owned();
            let owner = unit["owner"].as_str().map(str::to_owned);
            assert!(
                members
                    .insert(name, (unit["noun"].as_str().unwrap().to_owned(), owner))
                    .is_none()
            );
        }
        assert_eq!(actual, members, "session {sesno}");
        checked += 1;
        memberships += actual.len();
    }
    println!("Raw AMS membership check: {checked} sessions, {memberships} memberships");
    assert!(checked > 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reuse_requires_equivalent_inputs_and_both_uda_endpoints() {
        let mut d = ElementDiff {
            refno: "1/2".into(),
            noun: "EQUI".into(),
            type_changed: None,
            owner_changed: None,
            members: None,
            attributes: vec![],
            opaque: false,
        };
        assert_eq!(classify(&d, &[], &[]), "index_rewrite");
        d.opaque = true;
        assert_eq!(classify(&d, &[], &[]), "unknown");
        d.opaque = false;
        d.attributes = vec!["#2902D6E2".into()];
        let text = ExplicitAttribute {
            hash: 0x2902d6e2,
            type_code: 0,
            data_words: 1,
            is_uda: true,
            value: ExplicitValue::Text("x".into()),
        };
        let number = ExplicitAttribute {
            value: ExplicitValue::Real(1.0),
            ..text.clone()
        };
        assert_eq!(classify(&d, &[], &[]), "unknown");
        assert_eq!(classify(&d, &[], std::slice::from_ref(&text)), "metadata");
        assert_eq!(classify(&d, &[number], &[text]), "unknown");
        d.owner_changed = Some((None, Some("1/3".into())));
        assert_eq!(classify(&d, &[], &[]), "owner_changed");
        d.owner_changed = None;
        d.attributes = vec!["POS".into()];
        assert_eq!(classify(&d, &[], &[]), "geometry_input");
        d.attributes.clear();
        d.members = Some(e3d_model::element_diff::MemberDelta {
            added: vec!["1/5".into()],
            removed: vec![],
            reordered: false,
        });
        assert_eq!(classify(&d, &[], &[]), "geometry_input");
        d.noun = "WORL".into();
        assert_eq!(classify(&d, &[], &[]), "container_members");
        d.attributes.push("ORI".into());
        assert_eq!(classify(&d, &[], &[]), "geometry_input");
    }

    #[test]
    fn manifest_pages_preserve_empty_and_final_page() {
        assert_eq!(page(&[1, 2, 3], 0, 2).unwrap(), (vec![1, 2], Some(2)));
        assert_eq!(page(&[1, 2, 3], 2, 2).unwrap(), (vec![3], None));
        assert_eq!(page::<i32>(&[], 0, 5).unwrap(), (vec![], None));
        assert!(page(&[1], 2, 1).is_err());
        assert!(page(&[1], 0, 0).is_err());
    }
}
