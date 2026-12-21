use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub type Map<T> = BTreeMap<String, T>;
pub type Set = BTreeSet<String>;

pub const RULES: &str = "rvm-increment-v1";

pub fn digest(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub enabled: bool,
    pub dbnums: BTreeSet<u32>,
    pub revision: u64,
    pub position_mm: f64,
    pub angle_deg: f64,
    pub number: f64,
    pub surface_p95_mm: f64,
    pub surface_max_mm: f64,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            enabled: false,
            dbnums: BTreeSet::new(),
            revision: 0,
            position_mm: 1.,
            angle_deg: 0.05,
            number: 0.01,
            surface_p95_mm: 12.,
            surface_max_mm: 30.,
        }
    }
}

impl Policy {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.enabled || !self.dbnums.is_empty(),
            "启用前请选择验证库"
        );
        anyhow::ensure!(
            self.dbnums.iter().all(|v| (1..=262143).contains(v)),
            "库号须在 1 到 262143 之间"
        );
        anyhow::ensure!(
            [
                self.position_mm,
                self.angle_deg,
                self.number,
                self.surface_p95_mm,
                self.surface_max_mm
            ]
            .iter()
            .all(|n| n.is_finite() && *n >= 0.)
                && self.surface_max_mm >= self.surface_p95_mm
                && self.angle_deg <= 180.,
            "容差必须为非负有限值，表面最大值不得小于 P95"
        );
        Ok(())
    }
    pub fn admits(&self, dbnum: u32) -> bool {
        self.enabled && self.dbnums.contains(&dbnum)
    }
}

#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq, Eq)]
pub struct Scope {
    pub changed: Set,
    pub roots: Set,
    #[serde(default)]
    pub targets: Set,
    pub problems: Set,
    pub windows: BTreeSet<(u32, u32)>,
    #[serde(default)]
    pub cross_db: std::collections::BTreeMap<u32, Set>,
    #[serde(default)]
    pub removed_roots: Set,
    #[serde(default)]
    pub window_recorded: bool,
}

impl Scope {
    pub(crate) fn record_work(
        &mut self,
        items: &[crate::model_domain::model_update_plan::ModelWorkItem],
        cross: &BTreeMap<u32, Vec<String>>,
    ) {
        use crate::model_domain::model_update_plan::ModelWorkAction::*;
        for item in items
            .iter()
            .filter(|i| matches!(i.action, RegenRoot | DeleteCleanup | Transform))
        {
            let Some(id) = parse_ref(&item.target_refno).map(id_of) else {
                self.problems.insert("计划中存在无法路由的生成根".into());
                continue;
            };
            if item.action == DeleteCleanup {
                self.removed_roots.insert(id.clone());
            }
            // Transform and cleanup can name a child or an entire hierarchy.
            // Resolve them against both pinned sessions before reading geometry.
            if item.action == RegenRoot {
                self.roots.insert(id);
            } else {
                self.targets.insert(id);
            }
        }
        for (dbnum, ids) in cross {
            if !ids.is_empty() {
                self.cross_db
                    .entry(*dbnum)
                    .or_default()
                    .extend(ids.iter().cloned());
                self.problems
                    .insert(format!("跨库交接到库 {dbnum} 的对象须由目标库批次另行验证"));
            }
        }
    }

    pub(crate) fn record_window(
        &mut self,
        range: &BTreeMap<u32, Vec<crate::e3d_direct::ele_ops::EleOperationData>>,
        plan: &crate::model_domain::model_update_plan::ModelUpdatePlan,
    ) {
        use crate::model_domain::unit_rollup::{NetOp, merge_net_change_details};
        self.window_recorded = true;
        self.changed.extend(
            merge_net_change_details(range)
                .into_iter()
                .filter(|d| d.net != NetOp::Cancelled)
                .map(|d| id_of(crate::model_domain::generation_root::refno_to_e3d(d.refno))),
        );
        self.record_work(&plan.work_items, &plan.cross_db_elements);
        for id in plan
            .units
            .iter()
            .map(|u| &u.root_refno)
            .chain(plan.transform_units.iter().map(|u| &u.root_refno))
        {
            if let Some(root) = parse_ref(id) {
                self.roots.insert(id_of(root));
            } else {
                self.problems.insert("模型计划中的交付单元标识无效".into());
            }
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Ticket {
    pub key: String,
    pub site: String,
    pub project: String,
    pub mdb: String,
    pub task_id: String,
    pub dbnum: u32,
    pub start: i32,
    pub end: i32,
    pub sessions: Vec<u32>,
    pub base: i32,
    pub source_token: String,
    #[serde(default)]
    pub session_seal: Option<super::session::SessionSeal>,
    pub dependencies: Map<String>,
    pub generator: String,
    pub rules: String,
    pub policy: Policy,
    pub scope: Scope,
    pub model_only: bool,
    pub changed_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Field {
    pub kind: String,
    pub origin: String,
    pub value: Value,
    pub unset: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Element {
    pub noun: String,
    pub name: String,
    pub fields: Map<Field>,
    /// Optional type defaults for non-implicit descriptors in catalog-free
    /// schemas. These are never stored fields or required ATTLIST members.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tty_defaults: Map<String>,
    pub members: Vec<String>,
    pub deleted: bool,
    pub owner: Option<String>,
    pub old_noun: Option<String>,
    pub stored_name: Option<String>,
    pub aliases: Map<String>,
    pub angles: Set,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Stored {
    pub pe: Value,
    pub row: Value,
    pub udas: Map<Value>,
    pub owners: Vec<String>,
    pub residual: Vec<String>,
    pub children: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Instance {
    pub root: String,
    pub refno: String,
    pub tube: Option<(String, String, u32)>,
    pub translation: [f64; 3],
    pub rotation: [f64; 4],
    pub bounds: [f64; 6],
    pub meshes: Vec<(String, [f32; 16])>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Evidence {
    #[serde(default)]
    pub mesh_sha256: Map<String>,
    #[serde(default)]
    pub delete_witnesses: Map<String>,
    #[serde(default)]
    pub attribute_gaps: Map<Set>,
    pub elements: Map<Element>,
    pub stored: Map<Stored>,
    pub instances: Vec<Instance>,
    pub roots: Set,
    pub root_of: Map<String>,
    pub gaps: Set,
    pub uda_names: Map<Set>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ambiguous_udas: Map<Set>,
    /// Name -> DICT RefNo, only for uniquely resolved ALLP expansions with
    /// neither a current nor a historical value on this particular object.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub allp_only: Map<Map<String>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub empty_unused: Set,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub spatial_index: Map<SpatialIndex>,
    pub uda_defs: Map<String>,
    #[serde(default)]
    pub uda_schema: Map<(i32, Option<String>)>,
    #[serde(default)]
    pub unreadable_roots: Set,
    pub names: Map<String>,
    pub changes: Set,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpatialIndex {
    pub session: u32,
    pub keys: BTreeMap<u32, u32>,
    pub bounds_mm: [f64; 6],
}

/// Match model/window_root_plan's exclusion of system bookkeeping. Keep
/// an element if either side was a design object or a model write targeted it.
pub(super) fn db_metadata(noun: &str) -> bool {
    matches!(noun, "DBMDAT" | "DBMETA" | "MNUM")
}

impl Evidence {
    pub fn exclude_db_metadata(&mut self, scope: &Scope) -> bool {
        let ignored: Set = self
            .elements
            .iter()
            .filter(|(id, e)| {
                db_metadata(&e.noun)
                    && e.old_noun.as_deref().is_none_or(db_metadata)
                    && (e.noun != "MNUM"
                        || (e.owner.is_none()
                            && e.members.is_empty()
                            && self.stored.get(*id).is_none_or(|s| {
                                s.children.is_empty()
                                    && s.owners.is_empty()
                                    && s.residual.is_empty()
                            })))
                    && !scope.roots.contains(*id)
                    && !scope.targets.contains(*id)
                    && !scope.removed_roots.contains(*id)
                    && !self.unreadable_roots.contains(*id)
                    && !self
                        .instances
                        .iter()
                        .any(|i| &i.root == *id || &i.refno == *id)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ignored {
            self.elements.remove(id);
            self.changes.remove(id);
            self.attribute_gaps.remove(id);
            self.delete_witnesses.remove(id);
            self.roots.remove(id);
            self.root_of.remove(id);
        }
        !ignored.is_empty()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Counts {
    pub checked: usize,
    pub different: usize,
    pub unavailable: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Finding {
    pub refno: String,
    pub noun: String,
    pub category: String,
    pub field: String,
    pub reason: String,
    pub expected: Value,
    pub actual: Value,
    pub rebuilt: Option<Value>,
    pub diagnosis: String,
    pub gap: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Report {
    // Only the diagnostic child fills this map, and only for requested fields.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub observations: Map<Option<Observation>>,
    pub geometry: Counts,
    pub attributes: Counts,
    pub storage: Counts,
    /// Aggregate independent replay check. Never counted as a Design read.
    #[serde(default)]
    pub rebuild: Counts,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub not_applicable: Map<Set>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reserved_slots: Map<Set>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub design_bounds_mm: Map<[f64; 6]>,
    pub findings: Vec<Finding>,
    pub objects: usize,
    pub verified_objects: usize,
    pub elapsed_ms: u64,
    pub rules: String,
    pub evidence_sha256: String,
    pub diagnosis_status: String,
    pub samples: Vec<Value>,
    pub source_sha256: String,
    pub att_sha256: String,
    pub truth_sha256: String,
    #[serde(default)]
    pub initial_sha256: String,
    pub rvm_sha256: Map<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rebuild_sha256: String,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded_metadata_roots: Set,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Observation {
    pub expected: Value,
    pub actual: Value,
    pub matches: bool,
}

pub fn observation_key(id: &str, category: &str, field: &str) -> String {
    format!("{id}/{category}/{field}")
}

impl Report {
    pub fn verdict(&self) -> &'static str {
        let counts = [
            &self.attributes,
            &self.storage,
            &self.geometry,
            &self.rebuild,
        ];
        if self.findings.iter().any(|f| !f.gap) || counts.iter().any(|c| c.different != 0) {
            "different"
        } else if !self.findings.is_empty()
            || counts.iter().any(|c| c.unavailable != 0)
            || self.objects == 0
            || self.verified_objects != self.objects
            || self.geometry.checked + self.attributes.checked + self.storage.checked == 0
        {
            "incomplete"
        } else {
            "passed"
        }
    }
    pub fn count(&mut self, cat: &str) -> &mut Counts {
        match cat {
            "geometry" => &mut self.geometry,
            "attributes" => &mut self.attributes,
            "rebuild" => &mut self.rebuild,
            _ => &mut self.storage,
        }
    }
    pub fn gap(&mut self, id: &str, cat: &str, field: &str, why: impl Into<String>) {
        self.count(cat).unavailable += 1;
        self.findings.push(Finding {
            refno: id.into(),
            noun: String::new(),
            category: cat.into(),
            field: field.into(),
            reason: why.into(),
            expected: Value::Null,
            actual: Value::Null,
            rebuilt: None,
            diagnosis: "unverified".into(),
            gap: true,
        });
    }
    pub fn check(
        &mut self,
        id: &str,
        cat: &str,
        field: &str,
        expected: Value,
        actual: Value,
        ok: bool,
        why: &str,
    ) {
        if !self.observations.is_empty()
            && let Some(entry) = self.observations.get_mut(&observation_key(id, cat, field))
        {
            *entry = Some(Observation {
                expected: expected.clone(),
                actual: actual.clone(),
                matches: ok,
            });
        }
        self.count(cat).checked += 1;
        if ok {
            return;
        }
        self.count(cat).different += 1;
        self.findings.push(Finding {
            refno: id.into(),
            noun: String::new(),
            category: cat.into(),
            field: field.into(),
            reason: why.into(),
            expected,
            actual,
            rebuilt: None,
            diagnosis: "pending".into(),
            gap: false,
        });
    }
    pub fn complete(&mut self, evidence: &Evidence) {
        self.objects = evidence.elements.len();
        let mut bad = Set::new();
        for f in &mut self.findings {
            if let Some(e) = evidence.elements.get(&f.refno) {
                f.noun = e.noun.clone();
                if f.gap {
                    bad.insert(f.refno.clone());
                }
            }
        }
        self.verified_objects = if self
            .findings
            .iter()
            .any(|f| f.gap && !evidence.elements.contains_key(&f.refno))
        {
            0
        } else {
            self.objects.saturating_sub(bad.len())
        };
        self.rules = RULES.into();
    }
    pub fn summary(&self) -> Value {
        let mut reasons = Map::<usize>::new();
        for f in &self.findings {
            if reasons.len() < 32 || reasons.contains_key(&f.reason) {
                *reasons.entry(f.reason.clone()).or_default() += 1;
            } else {
                *reasons.entry("其他".into()).or_default() += 1;
            }
        }
        json!({"verdict":self.verdict(),"objects":self.objects,"verified_objects":self.verified_objects,
        "geometry":self.geometry,"attributes":self.attributes,"storage":self.storage,
        "rebuild":self.rebuild,
        "not_applicable":self.not_applicable.values().map(Set::len).sum::<usize>(),
        "reserved_slots":self.reserved_slots.values().map(Set::len).sum::<usize>(),
        "reasons":reasons,"elapsed_ms":self.elapsed_ms,"diagnosis_status":self.diagnosis_status,
        "rules":self.rules,"evidence_sha256":self.evidence_sha256,
        "source_sha256":self.source_sha256,"att_sha256":self.att_sha256,"rvm_files":self.rvm_sha256.len(),
        "truth_sha256":self.truth_sha256,"initial_sha256":self.initial_sha256,
        "rebuild_sha256": self.rebuild_sha256})
    }
}

pub fn typed_link(v: &Value, table: &str, id: &str) -> bool {
    v.as_str()
        .and_then(|s| s.split_once(':'))
        .is_some_and(|(kind, key)| kind == table && canonical_ref(key).as_deref() == Some(id))
}

pub fn canonical_ref(raw: &str) -> Option<String> {
    let raw = raw
        .trim()
        .rsplit(':')
        .next()?
        .trim_matches(['=', '⟨', '⟩', '\u{0060}']);
    let (a, b) = raw.split_once(['/', '_'])?;
    let a = a.parse::<u32>().ok()?;
    let b = b.parse::<i64>().ok()?;
    if !(i64::from(i32::MIN)..=i64::from(u32::MAX)).contains(&b) {
        return None;
    }
    Some(format!("{a}/{}", b as u32))
}

pub fn id_of(refno: e3d_io::refno::RefNo) -> String {
    format!("{}/{}", refno.word0, refno.word1)
}

pub fn parse_ref(id: &str) -> Option<e3d_io::refno::RefNo> {
    let raw = canonical_ref(id)?;
    let (a, b) = raw.split_once('/')?;
    let r = e3d_io::refno::RefNo::new(a.parse().ok()?, b.parse().ok()?);
    r.is_valid().then_some(r)
}
