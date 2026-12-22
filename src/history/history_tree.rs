//! Session-specific hierarchy and change list for the replay tree.
//! The predecessor is always the previous save in the database chain, never
//! the last frame the user happened to visit.
use super::attribute_history::has_visible_change;
use super::element_versions::{SessionSets, modified_record, resolve_unit_root};
use super::historical_model::source_service;
use super::history_manifest::check_revision;
use super::unit_versions::UnitVersionsError as Error;
use crate::e3d_direct::element_attributes::ElementAttributeService;
use crate::model_domain::generation_root::{configured_delivery_unit_types, is_delivery_unit_noun};
use crate::model_domain::model_impact::OperationImpact;
use aios_e3d_record::db_file_header::session_chain;
use e3d_io::db_element::DbSet;
use e3d_io::refno::RefNo;
use serde::Serialize;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

#[derive(Debug, Serialize)]
pub struct TreeNode {
    pub refno: String,
    pub parent: Option<String>,
    pub name: Option<String>,
    pub noun: String,
    pub unit: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Deleted,
    Entered,
    Left,
    Reparented,
    Modified,
    Metadata,
}
#[derive(Debug, Serialize)]
pub struct Change {
    pub refno: String,
    pub noun: String,
    pub name: Option<String>,
    pub kind: ChangeKind,
    pub before_owner: Option<String>,
    pub after_owner: Option<String>,
}
#[derive(Debug, Serialize)]
pub struct HistoryTree {
    pub dbnum: u32,
    pub refno: String,
    pub sesno: u32,
    pub previous: Option<u32>,
    pub revision: String,
    pub nodes: Vec<TreeNode>,
    pub changes: Vec<Change>,
}
fn key(id: RefNo) -> String {
    format!("{}_{}", id.word0, id.word1)
}
fn incomplete(err: impl std::fmt::Display) -> Error {
    Error::new("HISTORY_INCOMPLETE", err)
}

fn enumerate(
    set: &Arc<DbSet>,
    root: RefNo,
    types: &[String],
) -> Result<(Vec<TreeNode>, Vec<RefNo>), Error> {
    let mut nodes = Vec::new();
    let mut refs = Vec::new();
    if !set.element(root).exists().map_err(incomplete)? {
        return Ok((nodes, refs));
    }
    let first = resolve_unit_root(set, root, types)
        .map_err(incomplete)?
        .map(|(unit, _)| unit);
    let mut todo = VecDeque::from([(root, None, first)]);
    let mut seen = HashSet::new();
    while let Some((id, parent, inherited)) = todo.pop_front() {
        if !seen.insert((id.word0, id.word1)) {
            return Err(incomplete(format!("历史树包含重复或循环成员 {}", key(id))));
        }
        if seen.len() > 200_000 {
            return Err(incomplete("历史树超过 200000 个节点，请缩小范围"));
        }
        let e = set.element(id);
        let noun = e.element_type().map_err(incomplete)?;
        let unit = if is_delivery_unit_noun(&noun, types) {
            Some(id)
        } else {
            inherited
        };
        let name = e.stored_name().ok().flatten();
        nodes.push(TreeNode {
            refno: key(id),
            parent: parent.map(key),
            name,
            noun,
            unit: unit.map(key),
        });
        refs.push(id);
        for child in e.member_refnos().map_err(incomplete)? {
            if child.dbno() != root.dbno() {
                return Err(incomplete(format!("跨库成员 {} 缺少对应会话", key(child))));
            }
            todo.push_back((child, Some(id), unit));
        }
    }
    Ok((nodes, refs))
}

fn owner(set: &Arc<DbSet>, id: RefNo) -> Result<Option<String>, Error> {
    Ok(set
        .element(id)
        .owner()
        .map_err(incomplete)?
        .map(|e| key(e.refno())))
}

fn changed_kind(
    was_inside: bool,
    inside: bool,
    existed: bool,
    exists: bool,
    owner_changed: bool,
    impact: Option<OperationImpact>,
) -> Option<ChangeKind> {
    match (was_inside, inside) {
        (false, false) => None,
        (false, true) => Some(if existed {
            ChangeKind::Entered
        } else {
            ChangeKind::Added
        }),
        (true, false) => Some(if exists {
            ChangeKind::Left
        } else {
            ChangeKind::Deleted
        }),
        (true, true) if owner_changed => Some(ChangeKind::Reparented),
        (true, true) => impact.map(|op| match op {
            OperationImpact::Skip => ChangeKind::Metadata,
            _ => ChangeKind::Modified,
        }),
    }
}

pub fn history_tree(
    dbnum: u32,
    root: RefNo,
    sesno: u32,
    revision: String,
    attributes: &ElementAttributeService,
) -> Result<HistoryTree, Error> {
    if root.dbno() != dbnum {
        return Err(Error::new("INVALID_REFNO", key(root)));
    }
    let service = source_service().map_err(incomplete)?;
    let file = service.source_file(dbnum).map_err(incomplete)?;
    check_revision(&file, &revision)?;
    let chain = session_chain(&file).map_err(incomplete)?;
    let index = chain
        .iter()
        .position(|s| s.sesno == sesno)
        .ok_or_else(|| Error::new("SESSION_NOT_FOUND", sesno))?;
    let previous = index.checked_sub(1).map(|i| chain[i].sesno);
    let types = configured_delivery_unit_types();
    let mut sets = SessionSets::open(&service, dbnum)?;
    let current = sets.at(sesno)?;
    let (nodes, refs) = enumerate(&current, root, &types)?;
    let mut changes = Vec::new();
    if let Some(prev) = previous {
        let before = sets.at(prev)?;
        let (prior, old_refs) = enumerate(&before, root, &types)?;
        let ids = |items: &[RefNo]| {
            items
                .iter()
                .map(|id| (id.word0, id.word1))
                .collect::<HashSet<_>>()
        };
        let prior_ids = ids(&old_refs);
        let current_ids = ids(&refs);
        let diff = e3d_model::increment::collect_window(&file, prev, sesno).map_err(incomplete)?;
        let touched: HashSet<_> = diff
            .diff
            .changes
            .iter()
            .map(|change| {
                let id = change.refno();
                (id.word0, id.word1)
            })
            .collect();
        for (id, row) in refs.iter().zip(&nodes).chain(
            old_refs
                .iter()
                .zip(&prior)
                .filter(|(id, _)| !current_ids.contains(&(id.word0, id.word1))),
        ) {
            let refkey = (id.word0, id.word1);
            let was = prior_ids.contains(&refkey);
            let now = current_ids.contains(&refkey);
            // Rows present in both snapshots are considered only once, on the new side.
            if now && was && !touched.contains(&refkey) {
                continue;
            }
            let existed = was || before.element(*id).exists().map_err(incomplete)?;
            let exists = now || current.element(*id).exists().map_err(incomplete)?;
            let before_owner = if existed { owner(&before, *id)? } else { None };
            let after_owner = if exists { owner(&current, *id)? } else { None };
            let impact = if was && now && before_owner == after_owner {
                match modified_record(&before, &current, *id, sesno).map_err(incomplete)? {
                    Some(record) if record.uda_only => Some(OperationImpact::Skip),
                    Some(record) => Some(record.impact),
                    None if has_visible_change(
                        attributes,
                        &sets,
                        (&before, prev),
                        (&current, sesno),
                        *id,
                    )? => Some(OperationImpact::Skip),
                    None => None,
                }
            } else {
                None
            };
            if let Some(kind) = changed_kind(
                was,
                now,
                existed,
                exists,
                before_owner != after_owner,
                impact,
            ) {
                changes.push(Change {
                    refno: row.refno.clone(),
                    noun: row.noun.clone(),
                    name: row.name.clone(),
                    kind,
                    before_owner,
                    after_owner,
                });
            }
        }
    }
    check_revision(&file, &revision)?;
    Ok(HistoryTree {
        dbnum,
        refno: key(root),
        sesno,
        previous,
        revision,
        nodes,
        changes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn moving_between_zones_is_not_creation_or_deletion() {
        use ChangeKind::*;
        assert_eq!(
            changed_kind(true, false, true, true, true, None),
            Some(Left)
        );
        assert_eq!(
            changed_kind(false, true, true, true, true, None),
            Some(Entered)
        );
        assert_eq!(
            changed_kind(true, true, true, true, true, None),
            Some(Reparented)
        );
        assert_eq!(
            changed_kind(true, false, true, true, false, None),
            Some(Left)
        );
        assert_eq!(changed_kind(false, false, true, true, true, None), None);
        assert_eq!(
            changed_kind(false, true, false, true, false, None),
            Some(Added)
        );
        assert_eq!(
            changed_kind(true, false, true, false, false, None),
            Some(Deleted)
        );
        assert_eq!(
            changed_kind(true, true, true, true, false, Some(OperationImpact::Skip)),
            Some(Metadata)
        );
        assert_eq!(changed_kind(true, true, true, true, false, None), None);
    }
}
