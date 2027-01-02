//! Two endpoint adapters feed the same grouping, membership and ancestor rules.
//! This is a work estimate, not a claim about the meshes ultimately rendered.
use super::*;
use crate::history::comparison_inputs::Inputs;
use crate::history::history_sessions::Snapshot;
use std::collections::BTreeSet;

type Result<T> = std::result::Result<T, UnitVersionsError>;

pub(crate) struct Record {
    pub noun: String,
    pub name: Option<String>,
    pub parent: Option<RefNo>,
    pub members: Vec<RefNo>,
    pub unit: Option<RefNo>,
}

#[derive(Default)]
pub(crate) struct Endpoint {
    pub records: BTreeMap<RefNo, Record>,
    /// First delivery root reached on each manifest path, including the
    /// enclosing unit when a subcomponent is the requested root.
    pub units: BTreeMap<RefNo, (String, Option<String>)>,
    pub ancestors: BTreeSet<RefNo>,
}

fn incomplete(message: impl std::fmt::Display) -> UnitVersionsError {
    UnitVersionsError::new("HISTORY_INCOMPLETE", message)
}

impl Endpoint {
    pub(super) fn live(
        view: &mut Snapshot<'_>,
        root: RefNo,
        scope: DiffScope,
        types: &[String],
    ) -> Result<Self> {
        let mut side = Self::default();
        let set = view.set.clone();
        if !set.element(root).exists().map_err(incomplete)? {
            return Ok(side);
        }
        let outer = resolve_unit_root(&set, root, types)
            .map_err(incomplete)?
            .map(|v| v.0);
        if scope == DiffScope::Subtree {
            side.ancestors
                .extend(crate::history::element_versions::strict_ancestors_of(
                    &set, root,
                ));
        }
        let mut todo = VecDeque::from([(root, outer)]);
        while let Some((id, inherited)) = todo.pop_front() {
            if side.records.len() >= MAX_SUBTREE_WALK || side.records.contains_key(&id) {
                return Err(incomplete("历史子树重复、成环或超过枚举上限"));
            }
            view.ensure(
                aios_e3d_record::refno_route::refno_dbnum_of(id)
                    .ok_or_else(|| incomplete("历史成员参考号无效"))?,
            )?;
            let element = set.element(id);
            let noun = element.element_type().map_err(incomplete)?;
            let name = element.stored_name().map_err(incomplete)?;
            let unit = inherited.or_else(|| is_delivery_unit_noun(&noun, types).then_some(id));
            if let Some(unit) = unit
                && !side.units.contains_key(&unit)
            {
                let top = set.element(unit);
                side.units.insert(
                    unit,
                    (
                        top.element_type().map_err(incomplete)?,
                        top.stored_name().map_err(incomplete)?,
                    ),
                );
            }
            let parent = element
                .owner()
                .map_err(incomplete)?
                .map(|v| v.refno())
                .filter(|v| *v != id && v.is_valid());
            let members = element.member_refnos().map_err(incomplete)?;
            if scope == DiffScope::Subtree {
                todo.extend(members.iter().map(|&child| (child, unit)));
            }
            side.records.insert(
                id,
                Record {
                    noun,
                    name,
                    unit,
                    parent,
                    members,
                },
            );
        }
        Ok(side)
    }
}

pub(crate) struct Evidence {
    pub impact: Option<UnitVersionImpact>,
    pub partial: bool,
    pub unknown: bool,
}

impl Evidence {
    pub(super) fn live(
        a: &Snapshot<'_>,
        b: &Snapshot<'_>,
        sets: &SessionSets,
        reader: Option<&ElementAttributeService>,
        id: RefNo,
        left: &Record,
        right: &Record,
        structural: bool,
    ) -> Result<Self> {
        let db = aios_e3d_record::refno_route::refno_dbnum_of(id)
            .ok_or_else(|| incomplete("无效的历史成员"))?;
        let mut partial = false;
        let mut visible = left.name != right.name;
        if let Some(reader) = reader {
            let read = |view: &Snapshot<'_>| {
                let pin = view.reader(db, sets).pin(view.pin(db).sesno);
                reader
                    .read_pinned(&view.set, &pin, id)
                    .map_err(incomplete)?
                    .ok_or_else(|| incomplete(format!("缺少 {id} 的属性记录")))
            };
            let (x, y) = (read(a)?, read(b)?);
            partial = !x.complete || !y.complete;
            visible |= !crate::history::attribute_history::diff_attribute_tables(
                &x.attributes,
                &y.attributes,
            )
            .is_empty();
        }
        let old = Inputs::read(&a.set, id, &left.noun).map_err(incomplete)?;
        let new = Inputs::read(&b.set, id, &right.noun).map_err(incomplete)?;
        Ok(Self {
            impact: old.compare(&new, structural, visible),
            partial,
            unknown: false,
        })
    }
}

pub(crate) struct Comparison {
    pub elements: StatusCounts,
    pub units: UnitTally,
    pub groups: Vec<DiffGroup>,
}

/// Track actual edited rows once. A moved ancestor or an old owner can
/// invalidate a unit without any direct edit inside that unit.
pub(crate) fn compare(
    root: RefNo,
    left: &Endpoint,
    right: &Endpoint,
    moved_above: bool,
    stats: &mut DiffSummaryStats,
    mut evidence: impl FnMut(RefNo, &Record, &Record, bool) -> Result<Evidence>,
) -> Result<Comparison> {
    use UnitVersionImpact as Impact;
    let mut elements = StatusCounts::default();
    let mut rows = Vec::new();
    let mut affected = BTreeSet::new();
    let mut moved = BTreeSet::new();
    let units: BTreeMap<_, _> = left
        .units
        .iter()
        .chain(&right.units)
        .map(|(&id, data)| (id, data))
        .collect();
    let labels = units
        .iter()
        .map(|(id, (_, name))| ((id.word0, id.word1), name.clone()))
        .collect();
    let keys: BTreeSet<_> = left
        .records
        .keys()
        .chain(right.records.keys())
        .copied()
        .collect();
    for id in keys {
        let x = left.records.get(&id);
        let y = right.records.get(&id);
        let (row, impact) = match (x, y) {
            (None, Some(y)) => (y, Impact::Delivery),
            (Some(x), None) => (x, Impact::Tombstone),
            (Some(x), Some(y)) => {
                let reparented = x.parent != y.parent || x.noun != y.noun;
                let structural = reparented || x.members != y.members;
                let e = evidence(id, x, y, structural)?;
                stats.partial_attributes += usize::from(e.partial);
                stats.unknown_inputs += usize::from(e.unknown);
                if reparented || e.impact == Some(Impact::Placement) || e.unknown {
                    moved.insert(id);
                }
                if x.unit != y.unit {
                    affected.extend(x.unit);
                    affected.extend(y.unit);
                }
                let Some(impact) = e.impact else { continue };
                (y, impact)
            }
            (None, None) => unreachable!(),
        };
        let status = match impact {
            Impact::Delivery => DiffStatus::Added,
            Impact::Tombstone => DiffStatus::Deleted,
            Impact::Noop => DiffStatus::Noop,
            _ => DiffStatus::Modified,
        };
        if status != DiffStatus::Noop {
            affected.extend(x.and_then(|v| v.unit));
            affected.extend(y.and_then(|v| v.unit));
        }
        let unit = row.unit.map(|u| (u, units[&u].0.clone()));
        elements.bump(status);
        rows.push((
            unit,
            DiffRow {
                refno: refno_text(id),
                noun: Some(row.noun.clone()),
                status,
                impact,
                is_node: id == root,
            },
        ));
    }
    for &unit in units.keys() {
        if moved_above || !left.units.contains_key(&unit) || !right.units.contains_key(&unit) {
            affected.insert(unit);
            continue;
        }
        for side in [left, right] {
            let mut key = unit;
            let mut seen = HashSet::new();
            while let Some(record) = side.records.get(&key) {
                if !seen.insert(key) || seen.len() > 256 {
                    return Err(incomplete("历史单元上级关系成环或过深"));
                }
                if moved.contains(&key) {
                    affected.insert(unit);
                    break;
                }
                let Some(next) = record.parent else { break };
                key = next;
            }
        }
    }
    let mut groups = group_rows(rows, &labels);
    let mut pending: BTreeMap<_, _> = affected.iter().map(|&u| (refno_text(u), u)).collect();
    for g in &mut groups {
        if let Some(id) = &g.unit_root {
            g.geometry_changed = pending.remove(id).is_some();
        }
    }
    for (name, id) in pending {
        let (noun, label) = units[&id];
        groups.push(DiffGroup {
            unit_root: Some(name),
            unit_noun: Some(noun.clone()),
            unit_name: label.clone(),
            counts: Default::default(),
            geometry_changed: true,
            rows: vec![],
            rows_truncated: 0,
        });
    }
    groups.sort_by_key(|g| g.unit_root.is_none());
    stats.attribute_only_units = groups
        .iter()
        .filter(|g| g.unit_root.is_some() && !g.geometry_changed && g.counts.noop > 0)
        .count();
    let changed = affected.len();
    let total = units.len();
    Ok(Comparison {
        groups,
        elements,
        units: UnitTally {
            changed,
            total,
            unchanged: total - changed,
            complete: true,
        },
    })
}
