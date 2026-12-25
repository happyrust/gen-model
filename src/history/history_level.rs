//! Small read-only tree preview. No full-tree totals, changes or geometry
//! reuse hints are inferred from a partial traversal.
use super::element_versions::{SessionSets, resolve_unit_root};
use super::historical_model::source_service;
use super::history_manifest::{check_revision, revision};
use super::history_sessions::{SessionPin, Snapshot};
use super::history_tree::TreeNode;
use super::unit_versions::UnitVersionsError as Error;
use crate::model_domain::generation_root::{configured_delivery_unit_types, is_delivery_unit_noun};
use aios_e3d_record::db_file_header::session_chain;
use e3d_io::refno::RefNo;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Serialize)]
pub struct Level {
    pub dbnum: u32,
    pub refno: String,
    pub parent_refno: String,
    pub sesno: u32,
    pub revision: String,
    pub previous: Option<u32>,
    pub root: TreeNode,
    pub children: Vec<TreeNode>,
    pub offset: usize,
    pub total_children: usize,
    pub next_offset: Option<usize>,
    pub sources: BTreeMap<u32, SessionPin>,
}

fn key(id: RefNo) -> String {
    format!("{}_{}", id.word0, id.word1)
}
fn incomplete(reason: impl std::fmt::Display) -> Error {
    Error::new("HISTORY_INCOMPLETE", reason)
}

fn describe(
    snapshot: &mut Snapshot<'_>,
    dbnum: u32,
    id: RefNo,
    parent: Option<RefNo>,
    inherited: Option<RefNo>,
    types: &[String],
) -> Result<TreeNode, Error> {
    snapshot.ensure(id.dbno())?;
    let element = snapshot.set.element(id);
    let noun = element.element_type().map_err(incomplete)?;
    let unit = if is_delivery_unit_noun(&noun, types) {
        Some(id)
    } else {
        inherited
    };
    Ok(TreeNode {
        refno: key(id),
        parent: parent.map(key),
        name: element.stored_name().ok().flatten(),
        noun,
        unit: unit.map(key),
        has_children: element.member_count().map_err(incomplete)? != 0,
        source_dbnum: (id.dbno() != dbnum).then_some(id.dbno()),
    })
}

// Follow OWNER only to validate the requested path. Validate the inverse
// membership at each step too; a free-standing foreign ref is not a child.
fn checked_parent(
    snapshot: &mut Snapshot<'_>,
    root: RefNo,
    parent: RefNo,
    types: &[String],
    initial: Option<RefNo>,
) -> Result<Option<RefNo>, Error> {
    if root == parent {
        return Ok(initial);
    }
    let mut here = parent;
    let mut visited = HashSet::new();
    let mut unit = None;
    let mut foreign = false;
    for _ in 0..64 {
        if !visited.insert((here.word0, here.word1)) {
            break;
        }
        snapshot.ensure(here.dbno())?;
        let node = snapshot.set.element(here);
        let noun = node.element_type().map_err(incomplete)?;
        if is_delivery_unit_noun(&noun, types) {
            if foreign {
                return Err(incomplete("交付单元内部跨库，无法确定几何来源"));
            }
            unit.get_or_insert(here);
        }
        let Some(owner) = node.owner().map_err(incomplete)? else {
            break;
        };
        let up = owner.refno();
        snapshot.ensure(up.dbno())?;
        if !owner.member_refnos().map_err(incomplete)?.contains(&here) {
            break;
        }
        foreign |= up.dbno() != here.dbno();
        if up == root {
            if foreign && initial.is_some() {
                return Err(incomplete("交付单元内部跨库，无法确定几何来源"));
            }
            return Ok(unit.or(initial));
        }
        here = up;
    }
    Err(Error::new("INVALID_PAGE", "父级不在所选历史范围内"))
}

/// Initial replay from a tree selection starts at the first save in
/// which the root exists. Walk the real chain, including gaps and time
/// rollbacks. An index lookup is enough; do not build the subtree here.
pub fn initial_level(dbnum: u32, root: RefNo, limit: usize) -> Result<Level, Error> {
    if root.dbno() != dbnum {
        return Err(Error::new("INVALID_REFNO", key(root)));
    }
    if !(1..=4096).contains(&limit) {
        return Err(Error::new("INVALID_PAGE", "历史子级页长无效"));
    }
    let service = source_service().map_err(incomplete)?;
    let file = service.source_file(dbnum).map_err(incomplete)?;
    let version = revision(file)?;
    let started = std::time::Instant::now();
    for stamp in session_chain(file).map_err(incomplete)? {
        if started.elapsed() > std::time::Duration::from_secs(3) {
            return Err(Error::new(
                "COMPUTATION_TIMEOUT",
                "初次保存定位超时，等待完整时间轴",
            ));
        }
        let mut db = e3d_io::ReadOnlyEngine::open_at(file, stamp.sesno).map_err(incomplete)?;
        if db.find_element(root).map_err(incomplete)?.is_some() {
            return history_level(dbnum, root, stamp.sesno, Some(&version), None, 0, limit);
        }
    }
    check_revision(file, &version)?;
    Err(Error::new("REFNO_NOT_FOUND", key(root)))
}

pub fn history_level(
    dbnum: u32,
    root: RefNo,
    sesno: u32,
    expected: Option<&str>,
    parent: Option<RefNo>,
    offset: usize,
    limit: usize,
) -> Result<Level, Error> {
    if root.dbno() != dbnum {
        return Err(Error::new("INVALID_REFNO", key(root)));
    }
    if !(1..=4096).contains(&limit)
        || offset >= 200_000
        || ((parent.is_some() || offset > 0) && expected.is_none())
    {
        return Err(Error::new(
            "INVALID_PAGE",
            "历史子级请求需要有效的页长和来源版本",
        ));
    }
    let service = source_service().map_err(incomplete)?;
    let file = service.source_file(dbnum).map_err(incomplete)?;
    let version = revision(file)?;
    if let Some(expected) = expected {
        check_revision(file, expected)?;
    }
    let chain = session_chain(file).map_err(incomplete)?;
    let i = chain
        .iter()
        .position(|s| s.sesno == sesno)
        .ok_or_else(|| Error::new("SESSION_NOT_FOUND", sesno))?;
    let set = SessionSets::open(&service, dbnum)?.at(sesno)?;
    if !set.element(root).exists().map_err(incomplete)? {
        return Err(Error::new("REFNO_NOT_FOUND", key(root)));
    }
    let types = configured_delivery_unit_types();
    let inherited = resolve_unit_root(&set, root, &types)
        .map_err(incomplete)?
        .map(|x| x.0);
    let mut snap = Snapshot::new(
        &service,
        set,
        dbnum,
        sesno,
        &version,
        chain[i].local_time().map(|t| t.timestamp()),
    );
    let parent = parent.unwrap_or(root);
    let unit = checked_parent(&mut snap, root, parent, &types, inherited)?;
    let members = snap
        .set
        .element(parent)
        .member_refnos()
        .map_err(incomplete)?;
    if members.len() >= 200_000 {
        return Err(incomplete("历史范围超过 200000 个节点，请缩小范围"));
    }
    if offset > members.len() {
        return Err(Error::new("INVALID_PAGE", "子级分页越界"));
    }
    let mut seen = HashSet::new();
    let mut children = Vec::new();
    for &child in members.iter().skip(offset).take(limit) {
        if child == root || child == parent || !seen.insert((child.word0, child.word1)) {
            return Err(incomplete("历史子级重复或循环"));
        }
        if child.dbno() != parent.dbno() && unit.is_some() {
            return Err(incomplete("交付单元内部跨库，无法确定几何来源"));
        }
        children.push(describe(
            &mut snap,
            dbnum,
            child,
            Some(parent),
            unit,
            &types,
        )?);
    }
    let root_row = describe(&mut snap, dbnum, root, None, inherited, &types)?;
    snap.verify()?;
    check_revision(file, &version)?;
    let end = offset + children.len();
    Ok(Level {
        dbnum,
        refno: key(root),
        parent_refno: key(parent),
        sesno,
        revision: version,
        previous: i.checked_sub(1).map(|j| chain[j].sesno),
        root: root_row,
        children,
        offset,
        total_children: members.len(),
        next_offset: (end < members.len()).then_some(end),
        sources: snap.foreign,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn continuation_is_never_unpinned() {
        let id = RefNo::new(24384, 1);
        for (parent, offset, limit) in [
            (None, 1, 100),
            (Some(id), 0, 100),
            (None, 0, 0),
            (None, 0, 4097),
        ] {
            assert_eq!(
                history_level(8000, id, 1, None, parent, offset, limit)
                    .unwrap_err()
                    .code,
                "INVALID_PAGE"
            );
        }
        assert_eq!(
            history_level(7999, id, 1, None, None, 0, 10)
                .unwrap_err()
                .code,
            "INVALID_REFNO"
        );
    }
}
