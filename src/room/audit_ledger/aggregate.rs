//! 手动复核先收齐所有根。最小来源根负责计算与记账，其他来源根复用同一份结论。
use super::*;
pub(super) const EMPTY: &str = "空根，尚未证明可豁免";
use crate::room::model::{BakedRoomInput as Geometry, RoomInput};

#[derive(Default)]
struct Element {
    owners: BTreeSet<RefNo>,
    raw: usize,
    instances: BTreeMap<(String, [u64; 16]), Geometry>,
    conflict: bool,
}

#[derive(Default)]
pub(super) struct Inventory {
    elements: BTreeMap<String, Element>,
    pub notes: BTreeMap<RefNo, String>,
    roots: BTreeMap<RefNo, (BTreeMap<String, usize>, usize)>,
    excluded: BTreeMap<RefNo, BTreeMap<RefNo, usize>>,
    pub incomplete: bool,
}

impl Inventory {
    pub fn matches_instances(&self, counts: &BTreeMap<String, usize>) -> bool {
        !self.incomplete
            && self.elements.len() == counts.len()
            && self
                .elements
                .iter()
                .all(|(id, g)| !g.conflict && counts.get(id) == Some(&g.instances.len()))
    }
    pub fn excluded_panels(&self, root: RefNo) -> Option<&BTreeMap<RefNo, usize>> {
        self.excluded.get(&root)
    }

    pub fn matches_root(&self, root: RefNo, counts: &BTreeMap<String, usize>) -> bool {
        self.roots
            .get(&root)
            .is_some_and(|(elements, _)| elements == counts)
    }
    pub fn collect(&mut self, root: RefNo, mut rows: Vec<Geometry>, calc: &MemoryRoomCalculator) {
        if rows.is_empty() {
            self.notes.insert(root, EMPTY.into());
        }
        // 与 audit_inputs 及 Shadow::inspect 同口径。面板本身不应占用构件名额。
        let before = rows.len();
        let mut excluded = BTreeMap::new();
        rows.retain(|row| {
            if calc.room_panels().contains(&row.element()) {
                let id = crate::model_domain::generation_root::refno_to_e3d(row.element());
                *excluded.entry(id).or_default() += 1;
                false
            } else {
                true
            }
        });
        self.excluded.insert(root, excluded);
        let mut elements = BTreeMap::new();
        for row in &rows {
            *elements.entry(row.element().to_string()).or_default() += 1;
        }
        self.roots.insert(root, (elements, before - rows.len()));
        self.insert(root, rows);
    }

    pub fn root_row(
        &mut self,
        root: RefNo,
        report: &AuditReport,
        inputs: &[Geometry],
        stored_checked: bool,
        has_note: bool,
    ) -> Value {
        let (elements, excluded_panels) = self.roots.remove(&root).unwrap_or_default();
        let mut evaluated = BTreeMap::<String, usize>::new();
        for input in inputs {
            *evaluated.entry(input.element().to_string()).or_default() += 1;
        }
        let failed_elements: BTreeSet<_> = report.failures.iter().map(|f| &f.element).collect();
        json!({"kind":"root_inventory","status":if stored_checked || has_note {"info"} else {"unknown"}, "elements":elements,
            "evaluated":evaluated, "excluded_panels":excluded_panels,"failed_elements":failed_elements,
            "stored_checked":stored_checked})
    }

    fn insert(&mut self, root: RefNo, rows: Vec<Geometry>) {
        for row in rows {
            let group = self.elements.entry(row.element().to_string()).or_default();
            group.owners.insert(root);
            group.raw += 1;
            let transform = row
                .mesh_to_world()
                .to_cols_array()
                .map(|x| if x == 0. { 0 } else { x.to_bits() });
            let key = (row.mesh_id().to_owned(), transform);
            match group.instances.entry(key) {
                std::collections::btree_map::Entry::Vacant(v) => {
                    v.insert(row);
                }
                std::collections::btree_map::Entry::Occupied(v) => {
                    group.conflict |= v.get().world_bounds() != row.world_bounds();
                }
            }
        }
    }

    pub fn distribute(&mut self) -> BTreeMap<RefNo, Batch> {
        let mut batches = BTreeMap::<RefNo, Batch>::new();
        for (id, group) in std::mem::take(&mut self.elements) {
            let owner = *group.owners.first().unwrap();
            let batch = batches.entry(owner).or_default();
            let shared = group.owners.len() > 1;
            batch.evidence.push(json!({"kind":"instance_sources","element":id,
                "source_roots":group.owners.iter().map(ToString::to_string).collect::<Vec<_>>(),
                "records":group.raw,"instances":group.instances.len(),
                "status":if group.conflict{"unknown"}else{"info"},"bounds_conflict":group.conflict}));
            if shared {
                batch
                    .others
                    .insert(id.clone(), group.owners.into_iter().skip(1).collect());
            }
            if group.conflict {
                batch.conflicts.insert(id);
            }
            batch.inputs.extend(group.instances.into_values());
        }
        batches
    }
}

#[derive(Default)]
pub(super) struct Batch {
    pub inputs: Vec<Geometry>,
    pub evidence: Vec<Value>,
    pub others: BTreeMap<String, Vec<RefNo>>,
    pub conflicts: BTreeSet<String>,
}

#[derive(Default)]
pub(super) struct Shared {
    report: AuditReport,
    panels: HashMap<String, BTreeSet<String>>,
    unchecked: bool,
}

impl Shared {
    pub fn copy(
        &mut self,
        id: &str,
        report: &AuditReport,
        stored: Option<&HashMap<String, BTreeSet<String>>>,
        records: usize,
    ) {
        self.report.records += records;
        if let Some(label) = report.elements.get(id) {
            self.report.elements.insert(id.to_owned(), label.clone());
        }
        if let Some(detail) = report.unresolved_owners.get(id) {
            self.report
                .unresolved_owners
                .insert(id.to_owned(), detail.clone());
        }
        if let Some(fields) = report.stored_issues.get(id) {
            self.report
                .stored_issues
                .insert(id.to_owned(), fields.clone());
        }
        self.report
            .rows
            .extend(report.rows.iter().filter(|r| r.element == id).cloned());
        self.report
            .failures
            .extend(report.failures.iter().filter(|r| r.element == id).cloned());
        self.unchecked |= stored.is_none();
        if let Some(panels) = stored.and_then(|s| s.get(id)) {
            self.panels.insert(id.to_owned(), panels.clone());
        }
    }

    pub fn merge(
        self,
        report: &mut AuditReport,
        stored: &mut Option<HashMap<String, BTreeSet<String>>>,
    ) {
        report.records += self.report.records;
        report.elements.extend(self.report.elements);
        report
            .unresolved_owners
            .extend(self.report.unresolved_owners);
        report.stored_issues.extend(self.report.stored_issues);
        report.rows.extend(self.report.rows);
        report.failures.extend(self.report.failures);
        if self.unchecked {
            *stored = None;
        } else if let Some(s) = stored {
            s.extend(self.panels);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{DMat4, DVec3};
    fn input(x: f64) -> Geometry {
        Geometry {
            element: aios_core::RefnoEnum::from("24384_2943"),
            label: "same".into(),
            world_bounds: [[0.; 3], [1.; 3]],
            mesh_id: "box".into(),
            mesh_to_world: DMat4::from_translation(DVec3::X * x),
        }
    }

    #[test]
    fn identical_geometry_is_shared_but_distinct_placements_survive() {
        let (a, b) = (RefNo::new(24384, 1), RefNo::new(24384, 2));
        for order in [[a, b], [b, a]] {
            let mut inv = Inventory::default();
            for root in order {
                inv.insert(
                    root,
                    if root == a {
                        vec![input(0.)]
                    } else {
                        vec![input(-0.), input(1.)]
                    },
                );
            }
            let mut batches = inv.distribute();
            assert_eq!(batches.len(), 1);
            let batch = batches.remove(&a).unwrap();
            assert_eq!(batch.inputs.len(), 2);
            assert_eq!(batch.others["24384_2943"], [b]);
            assert_eq!(batch.evidence[0]["records"], 3);
            assert!(batch.conflicts.is_empty());
        }
    }

    #[test]
    fn invalid_duplicate_is_visible_and_shared_roots_keep_their_members() {
        let mut inv = Inventory::default();
        let mut bad = input(0.);
        bad.world_bounds[0][0] = f32::NAN;
        let root = RefNo::new(24384, 1);
        inv.insert(root, vec![input(0.), bad]);
        let batches = inv.distribute();
        assert_eq!(batches[&root].evidence[0]["status"], "unknown");
        let mut report = AuditReport::default();
        report.elements.insert("e".into(), "label".into());
        report.elements.insert("unrelated".into(), "label".into());
        let mut shared = Shared::default();
        shared.copy("e", &report, None, 2);
        let mut other = AuditReport::default();
        let mut stored = Some(HashMap::new());
        shared.merge(&mut other, &mut stored);
        assert_eq!(other.records, 2);
        assert_eq!(other.elements.len(), 1);
        assert!(stored.is_none());
    }
}

#[test]
fn whole_element_ranks_ninety_percent_above_a_small_fully_contained_instance() {
    use crate::room::audit::{audit_inputs, shadow::Shadow};
    use crate::room::model::{MemoryRoomCalculator, RoomPanelMap, RoomPanels, box_mesh_for_test};
    use glam::{DMat4, DVec3, Mat4, Vec3};
    let cuboid = |a, b| box_mesh_for_test(Vec3::new(a, 0., 0.), Vec3::new(b, 1., 1.));
    let panels = [
        aios_core::RefnoEnum::from("7000_1"),
        "7000_2".into(),
        "7000_3".into(),
    ];
    let calc = MemoryRoomCalculator::from_memory_panels(
        RoomPanelMap {
            rooms: vec![
                RoomPanels {
                    room: "7000_4".into(),
                    room_num: "A".into(),
                    panels: vec![panels[0]],
                },
                RoomPanels {
                    room: "7000_5".into(),
                    room_num: "B".into(),
                    panels: panels[1..].to_vec(),
                },
            ],
            all_panels: panels.into_iter().collect(),
        },
        [
            (panels[0], cuboid(0., 1.), Mat4::IDENTITY),
            (panels[1], cuboid(2., 8.), Mat4::IDENTITY),
            (panels[2], cuboid(6., 11.), Mat4::IDENTITY),
        ],
    )
    .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let mesh_id = temp.path().join("instance");
    crate::model::mesh_store::ensure_mesh_file(&mesh_id.with_extension("mesh"), &cuboid(0., 1.))
        .unwrap();
    let part = |a: f32, b: f32| Geometry {
        element: "24384_2943".into(),
        label: "same".into(),
        world_bounds: [[a, 0., 0.], [b, 1., 1.]],
        mesh_id: mesh_id.to_string_lossy().into_owned(),
        mesh_to_world: DMat4::from_translation(DVec3::X * b as f64)
            * DMat4::from_scale(DVec3::new((a - b) as f64, 1., 1.)),
    };
    let mut inv = Inventory::default();
    inv.insert(RefNo::new(24384, 2), vec![part(0., 1.), part(2., 11.)]);
    inv.insert(RefNo::new(24384, 1), vec![part(0., 1.)]);
    let batch = inv.distribute().into_values().next().unwrap();
    let report = audit_inputs(&calc, &batch.inputs);
    let results = Shadow::new(&calc).inspect(&calc, &batch.inputs, &report, &Default::default());
    let primary = results.last().unwrap();
    assert_eq!(primary["v3_primary"], "7000_5", "{results:?}");
    for (i, f) in [0.9, 0.1].into_iter().enumerate() {
        assert!((primary["ranked"][i][1].as_f64().unwrap() - f).abs() < 1e-9);
    }
}
