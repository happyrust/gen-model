//! Session-specific hierarchy and change list for the replay tree.
//! The predecessor is always the previous save in the database chain, never
//! the last frame the user happened to visit.
use super::attribute_history::{diff_attribute_tables, has_visible_change, read_side};
use super::element_versions::{SessionSets, modified_record, resolve_unit_root};
use super::historical_model::source_service;
use super::history_manifest::check_revision;
use super::history_sessions::{SessionPin, Snapshot, verify_pins};
use super::node_diff_summary::DiffScope;
use super::unit_versions::UnitVersionsError as Error;
use crate::e3d_direct::element_attributes::ElementAttributeService;
use crate::model_domain::generation_root::{configured_delivery_unit_types, is_delivery_unit_noun};
use crate::model_domain::model_impact::OperationImpact;
use aios_e3d_record::db_file_header::session_chain;
use e3d_io::db_element::DbSet;
use e3d_io::refno::RefNo;
use serde::Serialize;
use std::collections::BTreeMap;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize)]
pub struct TreeNode {
    pub refno: String,
    pub parent: Option<String>,
    pub name: Option<String>,
    pub noun: String,
    pub unit: Option<String>,
    pub has_children: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_dbnum: Option<u32>,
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
#[derive(Debug, Clone, Serialize)]
pub struct Change {
    pub refno: String,
    pub noun: String,
    pub name: Option<String>,
    pub kind: ChangeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_dbnum: Option<u32>,
    pub before_owner: Option<String>,
    pub after_owner: Option<String>,
}
#[derive(Debug, Clone, Serialize)]
pub struct HistoryTree {
    pub scope: DiffScope,
    pub dbnum: u32,
    pub refno: String,
    pub sesno: u32,
    pub previous: Option<u32>,
    pub revision: String,
    pub nodes: Vec<TreeNode>,
    pub changes: Vec<Change>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub page: Option<TreePage>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub sources: BTreeMap<u32, SessionPin>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub previous_sources: BTreeMap<u32, SessionPin>,
}
#[derive(Debug, Clone, Serialize)]
pub struct TreePage {
    pub offset: usize,
    pub total: usize,
    pub next_offset: Option<usize>,
    pub total_changes: usize,
    pub parent_refno: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecordKey {
    pub refno: String,
    pub noun: String,
    pub name: Option<String>,
    pub kind: ChangeKind,
    pub attributes: Vec<String>,
}

// Search keys contain names only. Values always come from the pinned
// attribute-diff route, even on geometry cache hits.
pub(crate) fn record_key(
    attributes: &ElementAttributeService,
    sets: &SessionSets,
    a: (&Arc<DbSet>, u32),
    b: (&Arc<DbSet>, u32),
    id: RefNo,
    kind: ChangeKind,
) -> Result<RecordKey, Error> {
    let removed = matches!(kind, ChangeKind::Deleted | ChangeKind::Left);
    let element = if removed { a.0 } else { b.0 }.element(id);
    let read = |(set, sesno): (&Arc<DbSet>, u32)| {
        read_side(attributes, set, &sets.pin(sesno), id).attributes
    };
    let names = if matches!(kind, ChangeKind::Added | ChangeKind::Deleted) {
        Vec::new()
    } else if let (Some(old), Some(new)) = (read(a), read(b)) {
        diff_attribute_tables(&old, &new)
            .into_iter()
            .map(|v| v.name)
            .collect()
    } else {
        Vec::new()
    };
    Ok(RecordKey {
        refno: key(id),
        noun: element.element_type().map_err(incomplete)?,
        name: element.stored_name().ok().flatten(),
        kind,
        attributes: names,
    })
}

fn key(id: RefNo) -> String {
    format!("{}_{}", id.word0, id.word1)
}
fn incomplete(err: impl std::fmt::Display) -> Error {
    Error::new("HISTORY_INCOMPLETE", err)
}

fn enumerate(
    snapshot: &mut Snapshot<'_>,
    root: RefNo,
    types: &[String],
    scope: DiffScope,
) -> Result<(Vec<TreeNode>, Vec<RefNo>), Error> {
    let set = snapshot.set.clone();
    let mut nodes = Vec::new();
    let mut refs = Vec::new();
    if !set.element(root).exists().map_err(incomplete)? {
        return Ok((nodes, refs));
    }
    let first = resolve_unit_root(&set, root, types)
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
        snapshot.ensure(id.dbno())?;
        let e = set.element(id);
        let noun = e.element_type().map_err(incomplete)?;
        let unit = if is_delivery_unit_noun(&noun, types) {
            Some(id)
        } else {
            inherited
        };
        let name = e.stored_name().ok().flatten();
        let members = match scope {
            DiffScope::SelfOnly => Vec::new(),
            DiffScope::Subtree => e.member_refnos().map_err(incomplete)?,
        };
        nodes.push(TreeNode {
            source_dbnum: (id.dbno() != root.dbno()).then_some(id.dbno()),
            has_children: !members.is_empty(),
            refno: key(id),
            parent: parent.map(key),
            name,
            noun,
            unit: unit.map(key),
        });
        refs.push(id);
        for child in members {
            if child.dbno() != id.dbno() && unit.is_some() {
                return Err(incomplete(format!(
                    "库 {} 的跨库构件 {} 位于单元内部，无法保证几何来源一致",
                    child.dbno(),
                    key(child)
                )));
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
    history_tree_in_scope(dbnum, root, sesno, revision, attributes, DiffScope::Subtree)
}

pub fn history_tree_in_scope(
    dbnum: u32,
    root: RefNo,
    sesno: u32,
    revision: String,
    attributes: &ElementAttributeService,
    scope: DiffScope,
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
    let mut now_snapshot = Snapshot::new(
        &service,
        current.clone(),
        dbnum,
        sesno,
        &revision,
        chain[index].local_time().map(|t| t.timestamp()),
    );
    let (nodes, refs) = enumerate(&mut now_snapshot, root, &types, scope)?;
    let mut previous_sources = BTreeMap::new();
    let mut changes = Vec::new();
    if let Some(prev) = previous {
        let before = sets.at(prev)?;
        let mut old_snapshot = Snapshot::new(
            &service,
            before.clone(),
            dbnum,
            prev,
            &revision,
            chain[index - 1].local_time().map(|t| t.timestamp()),
        );
        let (prior, old_refs) = enumerate(&mut old_snapshot, root, &types, scope)?;
        let dbs = now_snapshot
            .foreign
            .keys()
            .chain(old_snapshot.foreign.keys())
            .copied()
            .collect::<HashSet<_>>();
        for db in dbs {
            now_snapshot.ensure(db)?;
            old_snapshot.ensure(db)?;
        }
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
            if now && was && id.dbno() == dbnum && !touched.contains(&refkey) {
                continue;
            }
            let existed = was || before.element(*id).exists().map_err(incomplete)?;
            let exists = now || current.element(*id).exists().map_err(incomplete)?;
            let before_owner = if existed { owner(&before, *id)? } else { None };
            let after_owner = if exists { owner(&current, *id)? } else { None };
            let old_at = old_snapshot.pin(id.dbno()).sesno;
            let new_at = now_snapshot.pin(id.dbno()).sesno;
            if now && was && old_at == new_at && before_owner == after_owner {
                continue;
            }
            let impact = if was && now && before_owner == after_owner {
                match modified_record(&before, &current, *id, new_at).map_err(incomplete)? {
                    Some(record) if record.uda_only => Some(OperationImpact::Skip),
                    Some(record) => Some(record.impact),
                    None if has_visible_change(
                        attributes,
                        now_snapshot.reader(id.dbno(), &sets),
                        (&before, old_at),
                        (&current, new_at),
                        *id,
                    )? =>
                    {
                        Some(OperationImpact::Skip)
                    }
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
                    source_dbnum: row.source_dbnum,
                    refno: row.refno.clone(),
                    noun: row.noun.clone(),
                    name: row.name.clone(),
                    kind,
                    before_owner,
                    after_owner,
                });
            }
        }
        old_snapshot.verify()?;
        previous_sources = old_snapshot.foreign;
    }
    now_snapshot.verify()?;
    check_revision(&file, &revision)?;
    Ok(HistoryTree {
        scope,
        sources: now_snapshot.foreign,
        previous_sources,
        dbnum,
        refno: key(root),
        sesno,
        previous,
        revision,
        nodes,
        changes,
        page: None,
    })
}

// Build each immutable BFS once. Only complete snapshots are cached.
// Check the source before serving a hit and after slicing the response.
type Snapshots = std::sync::Mutex<VecDeque<Arc<HistoryTree>>>;
static SNAPSHOTS: std::sync::OnceLock<Snapshots> = std::sync::OnceLock::new();

impl HistoryTree {
    fn slice(&self, offset: usize, limit: usize, parent: Option<String>) -> Result<Self, Error> {
        if !(1..=5000).contains(&limit) {
            return Err(Error::new("INVALID_PAGE", "分页大小须为 1 至 5000"));
        }
        let mut total = self.nodes.len();
        let nodes = if let Some(parent) = parent.as_deref() {
            if !self.nodes.iter().any(|n| n.refno == parent) {
                return Err(Error::new("INVALID_PAGE", "父级不在该历史范围内"));
            }
            let children = self
                .nodes
                .iter()
                .filter(|n| n.parent.as_deref() == Some(parent));
            total = children.clone().count();
            children.skip(offset).take(limit).cloned().collect()
        } else {
            self.nodes
                .iter()
                .skip(offset)
                .take(limit)
                .cloned()
                .collect()
        };
        let total_changes = if parent.is_some() {
            0
        } else {
            self.changes.len()
        };
        let count = total.max(total_changes);
        if offset > count {
            return Err(Error::new("INVALID_PAGE", "分页起点超出历史范围"));
        }
        let end = offset + limit;
        Ok(Self {
            scope: self.scope,
            sources: self.sources.clone(),
            previous_sources: self.previous_sources.clone(),
            dbnum: self.dbnum,
            refno: self.refno.clone(),
            sesno: self.sesno,
            previous: self.previous,
            revision: self.revision.clone(),
            nodes,
            changes: self
                .changes
                .iter()
                .take(total_changes)
                .skip(offset)
                .take(limit)
                .cloned()
                .collect(),
            page: Some(TreePage {
                offset,
                total,
                total_changes,
                parent_refno: parent,
                next_offset: (end < count).then_some(end),
            }),
        })
    }
}

pub struct PageRequest {
    pub offset: usize,
    pub limit: usize,
    pub parent: Option<String>,
}
pub fn tree_page(
    dbnum: u32,
    root: RefNo,
    sesno: u32,
    revision: String,
    attributes: &ElementAttributeService,
    request: PageRequest,
) -> Result<HistoryTree, Error> {
    tree_page_in_scope(
        dbnum,
        root,
        sesno,
        revision,
        attributes,
        request,
        DiffScope::Subtree,
    )
}

pub fn tree_page_in_scope(
    dbnum: u32,
    root: RefNo,
    sesno: u32,
    revision: String,
    attributes: &ElementAttributeService,
    request: PageRequest,
    scope: DiffScope,
) -> Result<HistoryTree, Error> {
    if !(1..=5000).contains(&request.limit) || request.offset > 400_000 {
        return Err(Error::new("INVALID_PAGE", "分页范围无效"));
    }
    let file = source_service()
        .map_err(incomplete)?
        .source_file(dbnum)
        .map_err(incomplete)?
        .to_path_buf();
    check_revision(&file, &revision)?;
    let cache = SNAPSHOTS.get_or_init(Default::default);
    let root_key = key(root);
    let cached = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|s| {
            s.scope == scope
                && s.dbnum == dbnum
                && s.refno == root_key
                && s.sesno == sesno
                && s.revision == revision
        })
        .cloned();
    let snapshot = if let Some(data) = cached {
        data
    } else {
        let data = Arc::new(history_tree_in_scope(
            dbnum,
            root,
            sesno,
            revision.clone(),
            attributes,
            scope,
        )?);
        let mut entries = cache.lock().unwrap_or_else(|e| e.into_inner());
        while entries.len() >= 5
            || (!entries.is_empty()
                && entries
                    .iter()
                    .map(|s| s.nodes.len() + s.changes.len())
                    .sum::<usize>()
                    + data.nodes.len()
                    + data.changes.len()
                    > 200_000)
        {
            entries.pop_front();
        }
        entries.push_back(data.clone());
        data
    };
    if !snapshot.sources.is_empty() || !snapshot.previous_sources.is_empty() {
        let service = source_service().map_err(incomplete)?;
        verify_pins(
            &service,
            snapshot
                .sources
                .values()
                .chain(snapshot.previous_sources.values()),
        )?;
    }
    let result = snapshot.slice(request.offset, request.limit, request.parent)?;
    check_revision(&file, &revision)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    #[test]
    fn versioned_pages_cover_every_node_and_preserve_parent_scope() {
        let tree = HistoryTree {
            scope: DiffScope::Subtree,
            sources: BTreeMap::new(),
            previous_sources: BTreeMap::new(),
            dbnum: 1,
            refno: "1_1".into(),
            sesno: 4,
            previous: Some(2),
            revision: "rev".into(),
            nodes: (1..=7)
                .map(|i| TreeNode {
                    refno: format!("1_{i}"),
                    parent: if i == 1 {
                        None
                    } else {
                        Some(format!("1_{}", i / 2))
                    },
                    name: None,
                    unit: None,
                    noun: "SITE".into(),
                    source_dbnum: None,
                    has_children: i < 4,
                })
                .collect(),
            changes: vec![],
            page: None,
        };
        let mut ids = vec![];
        let mut at = Some(0);
        while let Some(offset) = at {
            let page = tree.slice(offset, 2, None).unwrap();
            assert_eq!(page.revision, "rev");
            ids.extend(page.nodes.into_iter().map(|n| n.refno));
            at = page.page.unwrap().next_offset;
        }
        assert_eq!(
            ids,
            tree.nodes
                .iter()
                .map(|n| n.refno.clone())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            tree.slice(1, 1, Some("1_2".into())).unwrap().nodes[0].refno,
            "1_5"
        );
        assert!(tree.slice(0, 1, Some("1_9".into())).is_err());
        assert!(tree.slice(0, 0, None).is_err());
        assert!(tree.slice(8, 1, None).is_err());
    }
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

#[cfg(test)]
#[test]
#[ignore = "requires an isolated AMS copy with the real 8000 save chain"]
fn ams_tree_and_manifest_resolve_self_before_descending() {
    use super::history_manifest::manifest_in_scope;
    use crate::e3d_direct::element_attributes::ElementAttributeProvider;
    crate::init_host_bridges();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_stack_size(64 * 1024 * 1024)
        .enable_all()
        .build()
        .unwrap();
    let attrs = rt
        .block_on(ElementAttributeProvider::new("AvevaMarineSample", "/ALL").get())
        .unwrap();
    for (id, at, unit) in [
        (46, 6, None),
        (46, 711, None),
        (2506, 711, Some(2506)),
        (2507, 711, Some(2506)),
    ] {
        let root = RefNo::new(24384, id);
        if id == 46 {
            // Deliberately populate both caches with the same save, different scope.
            let all =
                manifest_in_scope(8000, root, at, None, 0, 1, None, DiffScope::Subtree).unwrap();
            assert_eq!(all.total, 110);
            let full = tree_page(
                8000,
                root,
                at,
                all.revision,
                &attrs,
                PageRequest {
                    offset: 0,
                    limit: 1,
                    parent: None,
                },
            )
            .unwrap();
            assert_eq!(full.page.unwrap().total, 3265);
        }
        let m =
            manifest_in_scope(8000, root, at, None, 0, 1000, None, DiffScope::SelfOnly).unwrap();
        assert!(m.exists && m.complete && m.total == m.units.len());
        assert_eq!(m.scope, DiffScope::SelfOnly);
        let expected = unit.map(|n| format!("24384_{n}"));
        assert_eq!(m.units.len(), usize::from(unit.is_some()));
        assert_eq!(m.units.first().map(|v| &v.unit_refno), expected.as_ref());
        let t = tree_page_in_scope(
            8000,
            root,
            at,
            m.revision,
            &attrs,
            PageRequest {
                offset: 0,
                limit: 4096,
                parent: None,
            },
            DiffScope::SelfOnly,
        )
        .unwrap();
        assert_eq!(t.scope, DiffScope::SelfOnly);
        assert_eq!(t.nodes.len(), 1);
        assert_eq!(t.nodes[0].unit, expected);
        assert_eq!(t.nodes[0].refno, key(root));
        assert!(!t.nodes[0].has_children);
        assert_eq!(t.previous, Some(at - 1));
        assert!(t.changes.iter().all(|c| c.refno == key(root)));
        eprintln!(
            "AMS scope=self root={} save={} units={} changes={}",
            key(root),
            at,
            m.total,
            t.changes.len()
        );
    }
}
