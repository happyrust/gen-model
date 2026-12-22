//! Membership is always read at the requested session. An optional base is
//! only a hint for reusing geometry already installed by this same client.
use super::element_versions::{SessionSets, resolve_unit_root, strict_ancestors_of};
use super::historical_model::{source_fingerprint, source_service};
use super::unit_versions::{UnitVersionsError as Error, ensure_delivery_unit};
use crate::model_domain::generation_root::{configured_delivery_unit_types, is_delivery_unit_noun};
use aios_e3d_record::db_file_header::session_chain;
use e3d_io::{db_element::DbSet, refno::RefNo};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    time::Instant,
    path::Path,
    sync::Arc,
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
}

#[derive(Debug, Serialize)]
pub struct ReuseStats {
    pub reasons: BTreeMap<&'static str, usize>,
    pub elapsed_ms: u128,
}

#[derive(Debug, Serialize)]
pub struct Manifest {
    pub reuse_stats: ReuseStats,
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

fn revision(file: &Path) -> Result<String, Error> {
    let design = source_fingerprint(file).map_err(failed)?;
    let sources = super::realtime::source_set_fingerprint(file).map_err(failed)?;
    Ok(format!("{design}-{sources}"))
}

pub fn check_revision(file: &Path, expected: &str) -> Result<(), Error> {
    if revision(file)? != expected {
        return Err(Error::new(
            "SOURCE_CHANGED",
            "历史数据源已变化，请重新打开回放",
        ));
    }
    Ok(())
}

pub(crate) fn validate_unit(
    dbnum: u32,
    unit: RefNo,
    sesno: u32,
    expected: &str,
) -> Result<Option<String>, Error> {
    let service = source_service().map_err(failed)?;
    let file = service.source_file(dbnum).map_err(failed)?;
    check_revision(&file, expected)?;
    let stamp = session_chain(&file)
        .map_err(failed)?
        .into_iter()
        .find(|s| s.sesno == sesno)
        .ok_or_else(|| Error::new("SESSION_NOT_FOUND", sesno))?;
    let set = SessionSets::open(&service, dbnum)?.at(sesno)?;
    let root = set.element(unit);
    if !root.exists().map_err(failed)? {
        return Err(Error::new("REFNO_NOT_FOUND", key(unit)));
    }
    ensure_delivery_unit(
        &root.element_type().map_err(failed)?,
        &configured_delivery_unit_types(),
        unit,
    )?;
    Ok(stamp.rfc3339())
}

type Id = (u32, u32);
fn id(r: RefNo) -> Id {
    (r.word0, r.word1)
}

// Evaluate both ownership chains. A reparent invalidates the old root as well
// as the new one. An index rewrite is a conservative cache miss.
type Invalidations = HashMap<Id, &'static str>;
fn invalidations(
    file: &Path,
    sets: &mut SessionSets,
    base: u32,
    target: u32,
    types: &[String],
) -> Result<Invalidations, Error> {
    let window = e3d_model::increment::collect_window(file, base.min(target), base.max(target))
        .map_err(|e| Error::new("INDEX_DIFF_FAILED", e))?;
    let mut dirty = Invalidations::new();
    for set in [sets.at(base)?, sets.at(target)?] {
        for change in &window.diff.changes {
            let item = change.refno();
            dirty.insert(id(item), "index_rewrite");
            if set.element(item).exists().map_err(failed)? {
                if let Some((root, _)) = resolve_unit_root(&set, item, types).map_err(failed)? {
                    dirty.insert(id(root), "index_rewrite");
                }
            }
        }
    }
    Ok(dirty)
}

fn enumerate(
    set: &Arc<DbSet>,
    root: RefNo,
    types: &[String],
    dirty: Option<&Invalidations>,
    missing: &'static str,
) -> Result<Vec<Member>, Error> {
    let mut result = Vec::new();
    let first = resolve_unit_root(set, root, types)
        .map_err(failed)?
        .map_or(root, |pair| pair.0);
    let changed = |r: RefNo| match dirty {
        None => Some(missing),
        Some(ids) => ids.get(&id(r)).copied(),
    };
    let moved = strict_ancestors_of(set, first).into_iter().find_map(changed);
    let mut queue = VecDeque::from([(first, moved)]);
    let mut seen = HashSet::new();
    while let Some((r, parent_dirty)) = queue.pop_front() {
        if !seen.insert(id(r)) {
            continue;
        }
        if seen.len() > 200_000 {
            return Err(Error::new(
                "HISTORY_INCOMPLETE",
                "子树超过 200000 个节点，请缩小范围",
            ));
        }
        let element = set.element(r);
        let noun = element.element_type().map_err(failed)?;
        let dirty = parent_dirty.or_else(|| changed(r));
        if is_delivery_unit_noun(&noun, types) {
            result.push(Member {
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

fn page<T>(rows: Vec<T>, offset: usize, limit: usize) -> Result<(Vec<T>, Option<usize>), Error> {
    if limit == 0 || limit > 5000 || offset > rows.len() {
        return Err(Error::new("INVALID_PAGE", "invalid offset or limit"));
    }
    let end = offset + limit;
    let next = (end < rows.len()).then_some(end);
    Ok((rows.into_iter().skip(offset).take(limit).collect(), next))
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
    let mut sets = SessionSets::open(&service, dbnum)?;
    let set = sets.at(sesno)?;
    let exists = set.element(root).exists().map_err(failed)?;
    let units = if exists {
        let dirty = match base {
            None => None,
            Some(from) if from == sesno => Some(Invalidations::new()),
            // A failed optimization must still work as an independent full read.
            Some(from) => invalidations(&file, &mut sets, from, sesno, &types).ok(),
        };
        enumerate(&set, root, &types, dirty.as_ref(),
            if base.is_none() { "no_base" } else { "unknown" })?
    } else {
        Vec::new()
    };
    let total = units.len();
    let (units, next_offset) = page(units, offset, limit)?;
    check_revision(&file, &revision)?;
    let mut reasons = BTreeMap::new();
    for unit in &units {
        *reasons.entry(unit.reason).or_default() += 1;
    }
    Ok(Manifest {
        reuse_stats: ReuseStats { reasons, elapsed_ms: started.elapsed().as_millis() },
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
    fn manifest_pages_preserve_empty_and_final_page() {
        assert_eq!(page(vec![1, 2, 3], 0, 2).unwrap(), (vec![1, 2], Some(2)));
        assert_eq!(page(vec![1, 2, 3], 2, 2).unwrap(), (vec![3], None));
        assert_eq!(page(Vec::<i32>::new(), 0, 5).unwrap(), (vec![], None));
        assert!(page(vec![1], 2, 1).is_err());
        assert!(page(vec![1], 0, 0).is_err());
    }
}
