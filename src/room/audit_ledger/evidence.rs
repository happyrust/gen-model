//! 手动整库复核的证据契约。写入时按原始字节计数和哈希，读取时独立核对来源、结论和候选。
//! SHA-256 用来检测截断、串轮和修改，不是签名。旧版无来源清单，仅供浏览。
use super::*;
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::io::BufRead;

pub(super) const SCHEMA_VERSION: u32 = 4;
pub(super) const ORACLE_VERSION: &str = "winding-union-column-v7";

pub(super) fn manifest(summary: &Value) -> Value {
    let mut row = json!({"kind":"manifest","status":"info"});
    for key in [
        "run_id",
        "dbnum",
        "roots",
        "mode",
        "schema_version",
        "generation",
        "watermark",
        "predicate_version",
        "oracle_version",
    ] {
        row[key] = summary[key].clone();
    }
    row
}

pub(super) fn mark_incomplete(row: &mut Value) {
    row["incomplete_input"] = json!(true);
    row["confidence"] = json!("incomplete");
    if row["kind"] == "shadow_primary" {
        row["provisional"] = json!(true);
        if row["status"] == "review" {
            row["status"] = json!("unknown");
        }
    }
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub(super) struct Counts {
    pub findings_rows: usize,
    pub issues: usize,
    pub unchecked: usize,
    pub observed_failures: usize,
    pub changed_primary: usize,
    pub provisional_changes: usize,
    pub reason_counts: BTreeMap<String, usize>,
    pub evidence_counts: BTreeMap<String, usize>,
    pub union_counts: BTreeMap<String, usize>,
}

impl Counts {
    pub fn observe(&mut self, row: &Value) {
        self.findings_rows += 1;
        let kind = row["kind"].as_str().unwrap_or("");
        let status = row["status"].as_str().unwrap_or("");
        let incomplete = row["incomplete_input"] == true;
        *self.evidence_counts.entry(kind.to_owned()).or_default() += 1;
        if kind == "room_union" {
            *self.union_counts.entry(status.to_owned()).or_default() += 1;
        }
        if kind == "shadow_primary" && row["changed"] == true {
            if row["provisional"] == true {
                self.provisional_changes += 1;
            } else {
                self.changed_primary += 1;
            }
        }
        if status == "fail" {
            self.observed_failures += 1;
            self.issues += usize::from(!incomplete);
        }
        if status == "unknown" || incomplete {
            self.unchecked += 1;
            let reason = row["reason"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(if incomplete { "incomplete_input" } else { kind });
            *self.reason_counts.entry(reason.to_owned()).or_default() += 1;
        }
    }
}

fn has_watermark(s: &Value) -> bool {
    ["applied_sesno", "model_sesno", "state_revision"]
        .iter()
        .all(|&k| s["watermark"][k].is_u64())
}

pub(super) fn set_verdict(data: &mut Value) {
    let complete = data["status"] == "completed"
        && data["failed_roots"] == 0
        && data["unchecked"] == 0
        && has_watermark(data)
        && data["processed"].as_u64().is_some_and(|n| n > 0)
        && data["processed"] == data["roots"]
        && data["scanned_roots"] == data["roots"];
    let counts = &data["evidence_counts"];
    let verified = complete
        && data["observed_failures"] == 0
        && data["issues"] == 0
        && data["provisional_changes"] == 0
        && data["watermark"]["model_sesno"]
            .as_u64()
            .is_some_and(|n| n > 0)
        && data["watermark"]["model_sesno"] == data["watermark"]["applied_sesno"]
        && data["watermark"]["model_room_generation"] == data["generation"]
        && data["distinct_elements"].as_u64().is_some_and(|n| n > 0)
        && counts["source_replay"] == 1
        && counts["root_replay"] == data["roots"]
        && counts["shadow_primary"] == data["distinct_elements"]
        && counts["room_union"].as_u64().is_some_and(|n| n > 0)
        && counts.get("pair").is_none()
        && counts.get("stored_fields").is_none();
    data["v2_verdict"] = json!(if verified {
        "passed"
    } else if data["issues"].as_u64().is_some_and(|n| n > 0) {
        "failed"
    } else {
        "incomplete"
    });
    data["confidence"] = json!(if complete { "complete" } else { "incomplete" });
    data["verdict"] = json!(if data["issues"].as_u64().is_some_and(|n| n > 0) {
        "failed"
    } else if complete {
        "review_required"
    } else {
        "incomplete"
    });
}

type Item = (String, String, String, String);
type Elements = BTreeMap<String, u64>;

#[derive(Default, PartialEq, Eq)]
struct Scope {
    roots: BTreeMap<RefNo, (Elements, u64)>,
    instances: Elements,
    candidates: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Default)]
pub(super) struct Checked {
    pub summary: Value,
    pub items: BTreeSet<Item>,
    scope: Scope,
}

impl Checked {
    pub fn trusted(&self) -> bool {
        self.summary["confidence"] == "complete" && !self.scope.instances.is_empty()
    }

    pub fn diff(&self, after: &Checked) -> Result<Value> {
        let original = &self.summary;
        let next = &after.summary;
        ensure!(
            original["run_id"] != next["run_id"]
                && [
                    "mode",
                    "dbnum",
                    "schema_version",
                    "generation",
                    "predicate_version",
                    "oracle_version"
                ]
                .iter()
                .all(|&k| original[k] == next[k])
                && ["applied_sesno", "model_sesno", "state_revision"]
                    .iter()
                    .all(|&k| original["watermark"][k] == next["watermark"][k])
                && has_watermark(original)
                && next["watermark"]["model_room_generation"] == next["generation"],
            "复验库或输入版本不一致"
        );
        ensure!(self.scope == after.scope, "复验范围、来源或候选不一致");
        let verified = self.trusted() && after.trusted();
        let gone = self.items.difference(&after.items).collect::<Vec<_>>();
        Ok(
            json!({"recheck":next["run_id"],"remaining":self.items.intersection(&after.items).collect::<Vec<_>>(),
            "introduced":after.items.difference(&self.items).collect::<Vec<_>>(),
            "resolved":if verified {gone.clone()}else{vec![]},"unverified":if verified {vec![]}else{gone}}),
        )
    }
}

fn field<'a>(row: &'a Value, name: &str) -> Result<&'a str> {
    row[name]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("无效字段 {name}"))
}

fn root_id(s: &str, dbnum: u32) -> Result<RefNo> {
    let (a, b) = s.split_once('/').context("无效根标识")?;
    let root = RefNo::new(a.parse()?, b.parse()?);
    ensure!(
        root.to_string() == s && aios_e3d_record::refno_route::refno_dbnum_of(root) == Some(dbnum),
        "根标识无效或不属于本库 {s}"
    );
    Ok(root)
}

fn strings(row: &Value, name: &str) -> Result<BTreeSet<String>> {
    let ids: Vec<String> = serde_json::from_value(row[name].clone())?;
    let mut result = BTreeSet::new();
    for id in ids {
        ensure!(
            !id.trim().is_empty() && result.insert(id),
            "{name} 标识重复或为空"
        );
    }
    Ok(result)
}

type Rank = (String, f64, u8, f64, Option<String>);

fn rank_order(a: &Rank, b: &Rank) -> std::cmp::Ordering {
    b.1.total_cmp(&a.1)
        .then(b.2.cmp(&a.2))
        .then(a.3.total_cmp(&b.3))
        .then(a.4.cmp(&b.4))
        .then(a.0.cmp(&b.0))
}

#[derive(Default)]
struct Candidates {
    rooms: BTreeSet<String>,
    ranked: BTreeMap<String, f64>,
    v2: BTreeSet<String>,
    uncertain: bool,
}

impl Candidates {
    fn insert(&mut self, row: &Value) -> Result<()> {
        let room = field(row, "room")?;
        ensure!(self.rooms.insert(room.to_owned()), "候选房间重复 {room}");
        let status = field(row, "status")?;
        ensure!(
            matches!(status, "agree" | "review" | "unknown" | "fail"),
            "无效候选状态"
        );
        if status == "unknown" {
            field(row, "reason")?;
        }
        self.uncertain |= matches!(status, "unknown" | "fail") || row["incomplete_input"] == true;
        if row["v2_member"].as_bool().context("缺少 V2 归属")? {
            self.v2.insert(room.to_owned());
        }
        let contact = row.get("contact").context("缺少接触类型")?;
        ensure!(
            contact.is_null()
                || matches!(
                    contact.as_str(),
                    Some("touch_face" | "touch_edge" | "touch_point")
                ),
            "接触类型无效"
        );
        if matches!(status, "agree" | "review") {
            let [lo, hi]: [f64; 2] = serde_json::from_value(row["interval"].clone())?;
            let value = row["v3_fraction"].as_f64().context("候选无交叠比例")?;
            ensure!(
                lo >= 0.
                    && hi <= 1.
                    && lo <= hi
                    && (value - lo).abs() <= 0.001
                    && (value - hi).abs() <= 0.001
                    && (lo > 0. || hi == 0.)
                    && (lo > 0.) == (value > 0.)
                    && row["v2_member"] == (lo > 0. || !contact.is_null())
                    && (status == "review") == !contact.is_null()
                    && (contact.is_null() || hi == 0.),
                "独立区间、接触或归属与结论不符"
            );
        }
        if let Some(f) = row.get("v3_fraction") {
            let f = f.as_f64().context("无效比例")?;
            ensure!((0.0..=1.0).contains(&f), "比例越界");
            if f > 0. || !contact.is_null() {
                self.ranked.insert(room.to_owned(), f);
            }
        } else {
            ensure!(status == "unknown", "候选缺少比例");
        }
        Ok(())
    }

    fn verify(mut self, row: &Value) -> Result<BTreeSet<String>> {
        ensure!(
            row["candidates"] == self.rooms.len() && strings(row, "candidate_rooms")? == self.rooms,
            "候选数量或身份不一致"
        );
        let rank: Vec<Rank> = serde_json::from_value(row["ranked"].clone())?;
        ensure!(
            rank.windows(2).all(|w| rank_order(&w[0], &w[1]).is_lt()),
            "房间排名顺序错误"
        );
        for (room, fraction, count, distance, _) in &rank {
            ensure!(
                self.ranked.remove(room) == Some(*fraction)
                    && *count <= 8
                    && distance.is_finite()
                    && *distance >= 0.,
                "排名与候选不符 {room}"
            );
        }
        ensure!(self.ranked.is_empty(), "排名缺少候选");
        let old = row.get("v2_primary").context("缺少原主房间")?;
        let best = row.get("v3_primary").context("缺少试算主房间")?;
        ensure!(
            *best == json!(rank.first().map(|r| &r.0)) && row["changed"] == (old != best),
            "主房间或变化标志错误"
        );
        let pending = row["status"] == "unknown";
        ensure!(
            (pending || row["status"] == "review")
                && row["provisional"] == pending
                && ((!self.uncertain && row["incomplete_input"] != true) || pending),
            "待核标志不符"
        );
        // V3 整件并集不能还原 V2 最强实例的首选。单独核对直接边及排序。
        let direct: Vec<crate::room::audit::primary::Choice> =
            serde_json::from_value(row["v2_ranked"].clone())?;
        let mut panels = BTreeSet::new();
        let mut members = BTreeSet::new();
        for edge in &direct {
            for id in [&edge.room, &edge.panel] {
                let r = aios_core::RefnoEnum::from(id.as_str());
                ensure!(
                    r.is_valid() && r.to_string() == *id,
                    "无效的 V2 房间或面板标识"
                );
            }
            ensure!(
                panels.insert(&edge.panel)
                    && !edge.number.trim().is_empty()
                    && edge.corners.is_some_and(|n| n <= 8)
                    && edge.distance.is_some_and(|n| n.is_finite() && n >= 0.)
                    && edge.fraction.map_or(pending, |v| (0.0..=1.0).contains(&v)),
                "V2 排名缺少强度或面板重复"
            );
            members.insert(edge.room.clone());
        }
        ensure!(
            direct.windows(2).all(|p| p[0].compare(&p[1]).is_lt())
                && *old == json!(direct.first().map(|entry| &entry.room))
                && self.v2.is_subset(&members)
                && members
                    .iter()
                    .all(|room| self.v2.contains(room) || (pending && !self.rooms.contains(room))),
            "V2 排名与首选或候选不符"
        );
        Ok(self.rooms)
    }
}

#[derive(Default)]
struct Source {
    roots: BTreeSet<RefNo>,
    records: u64,
    conflict: bool,
}

#[derive(Default)]
struct Validator {
    dbnum: u32,
    checked: Checked,
    counts: Counts,
    sources: BTreeMap<String, Source>,
    conclusions: BTreeSet<String>,
    classes: BTreeSet<String>,
    pairs: BTreeMap<String, Candidates>,
    notes: BTreeSet<RefNo>,
    failed: BTreeSet<RefNo>,
    empty: BTreeSet<RefNo>,
    read_failed: bool,
    evaluated: BTreeSet<String>,
    without_instances: BTreeSet<String>,
    invalid_rooms: BTreeSet<String>,
    replay: BTreeMap<RefNo, Elements>,
    zones: BTreeSet<RefNo>,
    replay_summary: Option<Value>,
    outside: BTreeSet<String>,
    no_member: BTreeSet<String>,
    gaps: BTreeSet<String>,
    complete_primaries: bool,
    unmarked_inputs: bool,
}

impl Validator {
    fn root(&mut self, row: &Value) -> Result<()> {
        let id = root_id(field(row, "root")?, self.dbnum)?;
        let elements: Elements = serde_json::from_value(row["elements"].clone())?;
        let excluded = row["excluded_panels"].as_u64().context("面板计数错误")?;
        ensure!(elements.values().all(|&n| n > 0), "来源记录数为零");
        let failed_elements = strings(row, "failed_elements")?;
        ensure!(
            failed_elements.iter().all(|e| elements.contains_key(e)),
            "失败构件不属于本根"
        );
        if !failed_elements.is_empty() {
            self.failed.insert(id);
        }
        let stored = row["stored_checked"]
            .as_bool()
            .context("缺少存储检查状态")?;
        ensure!(
            row["status"]
                == if stored || self.notes.contains(&id) {
                    "info"
                } else {
                    "unknown"
                },
            "根检查状态错误"
        );
        let evaluated: Elements = serde_json::from_value(row["evaluated"].clone())?;
        for (key, n) in evaluated {
            ensure!(
                self.checked.scope.instances.get(&key) == Some(&n)
                    && self.sources.get(&key).and_then(|s| s.roots.first()) == Some(&id)
                    && self.evaluated.insert(key),
                "本根实际计算实例与来源不符"
            );
        }
        ensure!(
            self.checked
                .scope
                .roots
                .insert(id, (elements, excluded))
                .is_none(),
            "重复根清单 {id}"
        );
        Ok(())
    }

    fn source(&mut self, row: &Value) -> Result<()> {
        let element = field(row, "element")?.to_owned();
        let refs: Vec<String> = serde_json::from_value(row["source_roots"].clone())?;
        let roots: BTreeSet<_> = refs
            .iter()
            .map(|r| root_id(r, self.dbnum))
            .collect::<Result<_>>()?;
        ensure!(
            !refs.is_empty()
                && roots
                    .iter()
                    .map(ToString::to_string)
                    .eq(refs.iter().cloned())
                && row["root"] == refs[0],
            "来源根重复、乱序或记账根不符"
        );
        let records = row["records"].as_u64().context("缺少来源记录数")?;
        let instances = row["instances"].as_u64().context("缺少去重实例数")?;
        let conflict = row["bounds_conflict"].as_bool().context("缺少包围盒检查")?;
        ensure!(
            instances > 0
                && instances <= records
                && records >= roots.len() as u64
                && (!conflict || instances < records),
            "无效来源统计"
        );
        ensure!(
            row["status"] == if conflict { "unknown" } else { "info" },
            "来源冲突与状态不符"
        );
        ensure!(
            self.sources
                .insert(
                    element.clone(),
                    Source {
                        roots,
                        records,
                        conflict
                    }
                )
                .is_none(),
            "重复来源 {element}"
        );
        self.checked.scope.instances.insert(element, instances);
        Ok(())
    }

    fn element(&mut self, row: &Value, kind: &str) -> Result<()> {
        let subject = if kind == "pair" {
            &row["evidence"]
        } else {
            row
        };
        let e = field(subject, "element")?;
        let source = self.sources.get(e).context("构件缺少来源")?;
        ensure!(
            source
                .roots
                .first()
                .is_some_and(|r| row["root"] == r.to_string()),
            "构件来源根不一致 {e}"
        );
        if matches!(kind, "shadow_primary" | "room_union" | "invalid_solid") {
            let incomplete = row["incomplete_input"] == true;
            ensure!(!source.conflict || incomplete, "包围盒冲突未标记 {e}");
            self.unmarked_inputs |= !incomplete;
        }
        match kind {
            "room_union" => {
                ensure!(!self.conclusions.contains(e), "候选位于结论之后 {e}");
                self.pairs.entry(e.to_owned()).or_default().insert(row)?;
            }
            "shadow_primary" | "invalid_solid" => {
                ensure!(self.conclusions.insert(e.to_owned()), "重复构件结论 {e}");
                let candidates = self.pairs.remove(e);
                if kind == "invalid_solid" {
                    ensure!(
                        candidates.is_none() && row["status"] == "unknown",
                        "无效构件仍有候选"
                    );
                } else {
                    let ids = candidates.unwrap_or_default().verify(row)?;
                    if row["status"] == "review"
                        && row["v2_primary"].is_null()
                        && row["v3_primary"].is_null()
                    {
                        self.no_member.insert(e.to_owned());
                    }
                    self.complete_primaries |= row["status"] == "review";
                    self.checked.scope.candidates.insert(e.to_owned(), ids);
                }
            }
            "outside_verified" => {
                ensure!(
                    self.classes.insert(e.to_owned())
                        && self.outside.insert(e.to_owned())
                        && row["status"] == "info"
                        && row["sub"] == "outside"
                        && row["rooms"] == json!([]),
                    "未匹配构件的证据不符"
                );
            }
            "pair" | "stored_fields" => ensure!(row.get("status").is_none(), "附属明细状态错误"),
            "primary_query_mismatch" => ensure!(row["status"] == "fail", "查询明细状态错误"),
            _ => {
                ensure!(self.classes.insert(e.to_owned()), "重复构件分类 {e}");
                let expected = if matches!(kind, "no_room" | "undecidable") {
                    "unknown"
                } else {
                    "fail"
                };
                ensure!(row["status"] == expected, "构件分类状态错误");
            }
        }
        Ok(())
    }

    fn accept(&mut self, row: &Value) -> Result<()> {
        let kind = field(row, "kind")?;
        ensure!(
            row.get("incomplete_input").is_none_or(Value::is_boolean),
            "输入不全标志无效"
        );
        if row["incomplete_input"] == true {
            ensure!(row["confidence"] == "incomplete", "输入不全却未标明可信度");
        }
        if self.counts.findings_rows == 0 {
            ensure!(
                row == &manifest(&self.checked.summary),
                "明细任务、版本或水位与摘要不符"
            );
        } else {
            match kind {
                "root_inventory" => self.root(row)?,
                "root_replay" => {
                    let id = root_id(field(row, "root")?, self.dbnum)?;
                    let zone = root_id(field(row, "zone")?, self.dbnum)?;
                    let elements: Elements = serde_json::from_value(row["elements"].clone())?;
                    let nodes = row["nodes"].as_u64().context("重放缺少节点数")?;
                    if row["status"] == "unknown" {
                        let gaps = strings(row, "unverified_nodes")?;
                        // 与空根、读取失败按根去重，单独含面板的根也可能有待核节点。
                        self.failed.insert(id);
                        ensure!(
                            row["reason"] == "unexplained_empty_root"
                                && elements.is_empty()
                                && !gaps.is_empty()
                                && gaps.len() as u64 <= nodes,
                            "无效的空根待核证据"
                        );
                        for node in gaps {
                            root_id(&node, self.dbnum)?;
                        }
                    } else {
                        ensure!(
                            row["status"] == "info"
                                && row.get("unverified_nodes").is_none()
                                && row.get("reason").is_none(),
                            "根重放状态不符"
                        );
                    }
                    ensure!(
                        nodes > 0
                            && row["line_only"].as_u64().is_some_and(|n| n <= nodes)
                            && row["session"] == self.checked.summary["watermark"]["model_sesno"]
                            && row["empty"] == elements.is_empty()
                            && self.replay.insert(id, elements).is_none(),
                        "重复或无效根重放"
                    );
                    self.zones.insert(zone);
                }
                "source_replay" => {
                    ensure!(
                        self.replay_summary.is_none()
                            && row["status"] == "info"
                            && row["session"] == self.checked.summary["watermark"]["model_sesno"],
                        "重复或无效源重放"
                    );
                    self.replay_summary = Some(row.clone());
                }
                "catalogue_gap" => {
                    root_id(field(row, "zone")?, self.dbnum)?;
                    field(row, "detail")?;
                    field(row, "noun")?;
                    ensure!(
                        row["status"] == "review"
                            && self.gaps.insert(field(row, "element")?.to_owned()),
                        "重复或无效目录缺口"
                    );
                }
                "source_explained" => {
                    let proof = &row["proof"];
                    root_id(field(proof, "zone")?, self.dbnum)?;
                    field(proof, "detail")?;
                    ensure!(
                        row["status"] == "info"
                            && field(row, "noun")? == field(proof, "noun")?
                            && proof["session"] == self.checked.summary["watermark"]["model_sesno"]
                            && matches!(
                                field(proof, "basis")?,
                                "consumed" | "non_solid" | "line_only" | "no_visible_solid"
                            )
                            && self
                                .without_instances
                                .insert(field(row, "element")?.to_owned()),
                        "非独立节点证据不符"
                    );
                }
                "source_unverified" => ensure!(row["status"] == "unknown", "源未验证"),
                "outside_verified" => self.element(row, kind)?,

                "instance_sources" => self.source(row)?,
                "empty_root" | "read_failure" => {
                    let root = root_id(field(row, "root")?, self.dbnum)?;
                    ensure!(
                        self.notes.insert(root) && row["status"] == "unknown",
                        "根异常重复或状态错误"
                    );
                    self.failed.insert(root);
                    if kind == "empty_root" {
                        self.empty.insert(root);
                    }
                }
                "room_model_failed" if row.get("element").is_none() => {
                    ensure!(
                        row["status"] == "unknown"
                            && self.invalid_rooms.insert(field(row, "room")?.to_owned()),
                        "重复或无效的房间模型错误"
                    );
                }
                "room_union"
                | "shadow_primary"
                | "invalid_solid"
                | "pair"
                | "stored_fields"
                | "primary_query_mismatch"
                | "no_room"
                | "undecidable"
                | "wrong"
                | "stale_edge"
                | "element_model_missing"
                | "room_model_failed" => self.element(row, kind)?,
                "source_without_instance" => {
                    field(row, "noun")?;
                    ensure!(
                        row["status"] == "unknown"
                            && self
                                .without_instances
                                .insert(field(row, "element")?.to_owned()),
                        "无实例来源重复或状态不符"
                    );
                }
                "protected_edge" => {
                    ensure!(
                        self.sources.contains_key(field(row, "element")?)
                            && row["status"] == "unknown"
                            && !field(row, "panel")?.is_empty(),
                        "受保护边来源或状态无效"
                    );
                }
                "query_unavailable" | "missing_panel" | "unnumbered_panel" | "unaccounted_edge" => {
                    ensure!(row["status"] == "unknown", "待核证据无效 {kind}")
                }
                "empty_room"
                | "multiple_panel_owners"
                | "topology_missing"
                | "topology_mismatch"
                | "orphan_edge" => ensure!(row["status"] == "fail", "差异证据无效 {kind}"),
                "shared_room_number" => ensure!(row["status"] == "review", "同号房间状态无效"),
                _ => bail!("未知明细类型 {kind}"),
            }
            if !matches!(row["status"].as_str(), Some("agree" | "review" | "info"))
                || row["incomplete_input"] == true
            {
                let name = |k: &str| {
                    row[k]
                        .as_str()
                        .or_else(|| row["evidence"][k].as_str())
                        .unwrap_or("")
                        .to_owned()
                };
                self.checked.items.insert((
                    name("element"),
                    name("room"),
                    name("panel"),
                    kind.to_owned(),
                ));
            }
        }
        self.counts.observe(row);
        Ok(())
    }

    fn finish(mut self, sha: String) -> Result<Checked> {
        let summary = &self.checked.summary;
        let roots = &self.checked.scope.roots;
        let count = roots.len();
        ensure!(
            count > 0
                && summary["roots"] == count
                && summary["processed"] == count
                && summary["scanned_roots"] == count,
            "根数量不符"
        );
        ensure!(summary["findings_sha256"] == sha, "证据 SHA-256 不符");
        for (key, value) in json!(self.counts).as_object().unwrap() {
            ensure!(summary.get(key) == Some(value), "摘要计数不符 {key}");
        }
        ensure!(
            self.failed.iter().all(|r| roots.contains_key(r))
                && summary["failed_roots"] == self.failed.len()
                && summary["empty_roots"] == self.empty.len(),
            "空根或失败根计数不符"
        );
        ensure!(
            summary["root_coverage"] == json!((count - self.failed.len()) as f64 / count as f64),
            "覆盖率不符"
        );
        ensure!(
            self.sources.keys().eq(self.conclusions.iter())
                && self.evaluated == self.conclusions
                && self.without_instances.is_disjoint(&self.conclusions)
                && self.pairs.is_empty()
                && summary["distinct_elements"] == self.conclusions.len(),
            "构件缺少结论或计数不符"
        );
        let shared = self.sources.values().filter(|s| s.roots.len() > 1).count();
        ensure!(summary["shared_elements"] == shared, "共享构件数不符");
        if let Some(proof) = &self.replay_summary {
            let instances = self
                .checked
                .scope
                .instances
                .values()
                .try_fold(0u64, |a, n| a.checked_add(*n))
                .context("实例数溢出")?;
            ensure!(
                self.replay.keys().eq(roots.keys())
                    && proof["roots"] == count
                    && proof["instances"] == instances
                    && proof["elements"] == self.sources.len()
                    && proof["catalogue_gaps"] == self.gaps.len()
                    && proof["zones"]
                        .as_u64()
                        .is_some_and(|n| n >= self.zones.len() as u64)
                    && proof["nodes"].as_u64().is_some_and(|n| n >= count as u64)
                    && proof["without_instances"] == self.without_instances.len()
                    && self.gaps.is_disjoint(&self.conclusions),
                "源重放清单或数量不符"
            );
        } else {
            ensure!(
                self.replay.is_empty()
                    && self.gaps.is_empty()
                    && !self.counts.evidence_counts.contains_key("source_explained"),
                "缺少源重放总账"
            );
        }
        ensure!(self.outside.is_subset(&self.no_member), "未匹配与候选矛盾");
        if summary["v2_verdict"] == "passed" {
            ensure!(
                self.outside == self.no_member && self.classes == self.outside,
                "未匹配构件清单不全"
            );
        }
        for (id, (elements, excluded)) in roots {
            if let Some(replayed) = self.replay.get(id) {
                ensure!(replayed == elements, "源重放与持久化根清单不符");
            }
            if elements.is_empty() && *excluded == 0 {
                ensure!(
                    self.notes.contains(id) || self.replay.contains_key(id),
                    "未声明空根 {id}"
                );
                self.read_failed |= self.notes.contains(id) && !self.empty.contains(id);
            } else {
                ensure!(!self.empty.contains(id), "空根存在记录 {id}");
            }
            for (e, n) in elements {
                let source = self.sources.get_mut(e).context("根清单中构件缺少来源")?;
                ensure!(source.roots.remove(id), "来源根集合不符 {e}");
                source.records = source.records.checked_sub(*n).context("来源记录数不符")?;
            }
        }
        ensure!(
            self.sources
                .values()
                .all(|s| s.roots.is_empty() && s.records == 0),
            "来源根或记录数不符"
        );
        ensure!(
            !self.read_failed || !self.unmarked_inputs,
            "读取失败未标注输入不全"
        );
        ensure!(
            !self.complete_primaries
                || (self.invalid_rooms.is_empty()
                    && !self.counts.evidence_counts.contains_key("missing_panel")),
            "房间模型不全却给出确定结论"
        );
        let mut derived = summary.clone();
        set_verdict(&mut derived);
        ensure!(
            summary["v2_verdict"] == derived["v2_verdict"]
                && summary["verdict"] == derived["verdict"]
                && summary["confidence"] == derived["confidence"],
            "结论或可信度与明细不符"
        );
        Ok(self.checked)
    }
}

pub(super) fn check(summary: Value, mut reader: impl BufRead) -> Result<Checked> {
    ensure!(
        summary["schema_version"] == SCHEMA_VERSION
            && summary["mode"] == "manual"
            && summary["oracle_version"] == ORACLE_VERSION
            && summary["predicate_version"] == crate::room::predicate::PREDICATE_VERSION,
        "历史或未知版本仅供查阅，请重新复核"
    );
    ensure!(
        summary["status"] == "completed" && summary["error"].is_null(),
        "任务未完整执行"
    );
    field(&summary, "run_id")?;
    field(&summary, "generation")?;
    let dbnum = u32::try_from(summary["dbnum"].as_u64().context("缺少库号")?)?;
    let mut v = Validator {
        dbnum,
        checked: Checked {
            summary,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut digest = Sha256::new();
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 {
        ensure!(line.last() == Some(&b'\n'), "证据截断");
        digest.update(&line);
        v.accept(&serde_json::from_slice(&line)?)
            .with_context(|| format!("第 {} 条证据不符", v.counts.findings_rows + 1))?;
        line.clear();
    }
    v.finish(hex::encode(digest.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> (Value, Vec<Value>) {
        let mut run = Run::new(
            42,
            1,
            "g".into(),
            json!({
                "applied_sesno":7,"model_sesno":7,"model_room_generation":"g","state_revision":9
            }),
        );
        run.status = "completed";
        run.distinct_elements = 1;
        run.processed = 1;
        run.scanned_roots = 1;
        let summary = run.summary();
        let mut rows = vec![
            manifest(&summary),
            json!({"kind":"instance_sources","status":"info","source_roots":["42/1"],"records":2,"instances":1,"bounds_conflict":false}),
            json!({"kind":"room_union","room":"10_2","v2_member":true,"contact":null,"v3_fraction":0.5,"interval":[0.5,0.5],"status":"agree"}),
            json!({"kind":"room_union","room":"10_3","v2_member":true,"contact":null,"v3_fraction":0.5,"interval":[0.5,0.5],"status":"agree"}),
            json!({"kind":"shadow_primary","status":"review",
                   "v2_ranked":[{"room":"10_3","panel":"10_30","number":"B","fraction":0.8,"corners":3,"distance":1.0},
                                {"room":"10_2","panel":"10_20","number":"A","fraction":0.4,"corners":3,"distance":1.0}],
                   "v2_primary":"10_3","v3_primary":"10_2","changed":true,
                   "provisional":false,"candidates":2,"candidate_rooms":["10_2","10_3"],"ranked":[["10_2",0.5,5,2.0,"A"],["10_3",0.5,5,2.0,"B"]]}),
            json!({"kind":"stale_edge","status":"fail"}),
        ];
        for row in &mut rows[1..] {
            row["element"] = json!("42_2");
            row["root"] = json!("42/1");
        }
        rows.push(json!({"kind":"root_inventory","root":"42/1","status":"info","elements":{"42_2":2},
                         "evaluated":{"42_2":1},"excluded_panels":0,"failed_elements":[],"stored_checked":true}));
        (summary, rows)
    }

    // 重算所有统计和摘要，单独验证语义校验能否拦下内容自相矛盾的证据。
    fn seal(mut summary: Value, rows: &[Value]) -> (Value, Vec<u8>) {
        let mut bytes = vec![];
        let mut counts = Counts::default();
        for row in rows {
            serde_json::to_writer(&mut bytes, row).unwrap();
            bytes.push(b'\n');
            counts.observe(row);
        }
        for (k, v) in json!(counts).as_object().unwrap() {
            summary[k] = v.clone();
        }
        summary["findings_sha256"] = json!(hex::encode(Sha256::digest(&bytes)));
        set_verdict(&mut summary);
        (summary, bytes)
    }

    #[test]
    fn acceptance_requires_the_replayed_scope_and_independent_fractions() {
        let (s, mut rows) = example();
        rows.remove(5);
        rows.push(json!({"kind":"root_replay","status":"info","root":"42/1","zone":"42/9","session":7,"nodes":2,"empty":false,"line_only":0,"elements":{"42_2":2}}));
        rows.push(json!({"kind":"source_replay","status":"info","session":7,"roots":1,"zones":1,"nodes":3,"elements":1,"instances":1,"catalogue_gaps":0,"without_instances":0}));
        let (summary, bytes) = seal(s.clone(), &rows);
        assert_eq!(summary["v2_verdict"], "passed");
        assert_eq!(summary["verdict"], "review_required");
        check(summary, bytes.as_slice()).unwrap();
        for (i, key, value) in [
            (6, "root", json!("42/4")),
            (6, "session", json!(8)),
            (6, "elements", json!({"42_2":3})),
            (6, "empty", json!(true)),
            (7, "instances", json!(3)),
            (7, "without_instances", json!(1)),
            (7, "catalogue_gaps", json!(2)),
            (2, "interval", json!([0.7, 0.8])),
            (2, "v2_member", json!(false)),
            (3, "contact", json!("touch_face")),
        ] {
            let mut bad = rows.clone();
            bad[i][key] = value;
            let (summary, bytes) = seal(s.clone(), &bad);
            assert!(check(summary, bytes.as_slice()).is_err(), "{key}");
        }
        let mut switched = rows.clone();
        switched[4]["v2_primary"] = json!("10_2");
        switched[4]["changed"] = json!(false);
        let (summary, bytes) = seal(s.clone(), &switched);
        assert!(check(summary, bytes.as_slice()).is_err());
        let mut missing = rows.clone();
        missing.remove(3);
        missing[3]["v2_primary"] = json!("10_2");
        missing[3]["changed"] = json!(false);
        missing[3]["ranked"].as_array_mut().unwrap().pop();
        missing[3]["candidate_rooms"] = json!(["10_2"]);
        missing[3]["candidates"] = json!(1);
        let (summary, bytes) = seal(s.clone(), &missing);
        assert!(check(summary, bytes.as_slice()).is_err());
        for (i, key, value) in [
            (6, "zone", json!("43/9")),
            (4, "v2_ranked", Value::Null),
            (
                4,
                "v2_ranked",
                json!([rows[4]["v2_ranked"][1], rows[4]["v2_ranked"][0]]),
            ),
        ] {
            let mut bad = rows.clone();
            bad[i][key] = value;
            let (summary, bytes) = seal(s.clone(), &bad);
            assert!(check(summary, bytes.as_slice()).is_err(), "{key}");
        }
        rows.pop();
        let (summary, bytes) = seal(s, &rows);
        assert_ne!(summary["v2_verdict"], "passed");
        assert!(check(summary, bytes.as_slice()).is_err());
    }

    #[test]
    fn unexplained_panel_only_root_does_not_erase_other_replay_evidence() {
        let (mut summary, mut rows) = example();
        rows.remove(5);
        for key in ["roots", "processed", "scanned_roots"] {
            summary[key] = json!(2);
        }
        summary["failed_roots"] = json!(1);
        summary["root_coverage"] = json!(0.5);
        rows[0] = manifest(&summary);
        rows.extend([
            json!({"kind":"root_replay","status":"info","root":"42/1","zone":"42/9","session":7,"nodes":2,"empty":false,"line_only":0,"elements":{"42_2":2}}),
            json!({"kind":"root_inventory","root":"42/4","status":"info","elements":{},"evaluated":{},"excluded_panels":1,"failed_elements":[],"stored_checked":true}),
            json!({"kind":"root_replay","status":"unknown","reason":"unexplained_empty_root","unverified_nodes":["42/6"],"root":"42/4","zone":"42/9","session":7,"nodes":3,"empty":true,"line_only":0,"elements":{}}),
            json!({"kind":"source_replay","status":"info","session":7,"roots":2,"zones":1,"nodes":6,"elements":1,"instances":1,"catalogue_gaps":0,"without_instances":0}),
        ]);
        let (first, bytes) = seal(summary.clone(), &rows);
        let report = check(first, bytes.as_slice()).unwrap();
        assert_eq!(report.summary["v2_verdict"], "incomplete");
        assert!(!report.trusted());
        for (key, val) in [
            ("status", json!("info")),
            ("unverified_nodes", json!([])),
            ("unverified_nodes", json!(["43/6"])),
        ] {
            let mut bad = rows.clone();
            bad[8][key] = val;
            let (s, b) = seal(summary.clone(), &bad);
            assert!(check(s, b.as_slice()).is_err());
        }
        summary["failed_roots"] = json!(0);
        summary["root_coverage"] = json!(1.0);
        let (s, b) = seal(summary, &rows);
        assert!(check(s, b.as_slice()).is_err());
    }

    #[test]
    fn evidence_verifies_raw_bytes_and_correlated_fields_independently() {
        let (s, rows) = example();
        let (sealed, bytes) = seal(s.clone(), &rows);
        assert!(check(sealed.clone(), bytes.as_slice()).unwrap().trusted());
        for key in [
            "schema_version",
            "findings_rows",
            "findings_sha256",
            "issues",
            "unchecked",
            "reason_counts",
            "root_coverage",
            "dbnum",
            "generation",
        ] {
            let mut bad = sealed.clone();
            bad[key] = Value::Null;
            assert!(check(bad, bytes.as_slice()).is_err(), "{key}");
        }
        let mut changed = bytes.clone();
        changed.insert(0, b' ');
        assert!(check(sealed, changed.as_slice()).is_err());
        for (i, key, value) in [
            (1, "instances", json!(2)),
            (1, "records", json!(3)),
            (1, "source_roots", json!(["42/1", "42/1"])),
            (2, "root", json!("42/2")),
            (2, "v3_fraction", json!(0.7)),
            (2, "room", json!("10_3")),
            (4, "candidates", json!(1)),
            (4, "candidate_rooms", json!(["10_2", "10_4"])),
            (4, "changed", json!(false)),
            (4, "v3_primary", json!("10_3")),
            (4, "provisional", json!(true)),
            (
                4,
                "ranked",
                json!([["10_3", 0.5, 5, 2.0, "B"], ["10_2", 0.5, 5, 2.0, "A"]]),
            ),
            (6, "elements", json!({"42_2":1})),
            (6, "root", json!("42/4")),
        ] {
            let mut bad = rows.clone();
            bad[i][key] = value;
            let (summary, bytes) = seal(s.clone(), &bad);
            assert!(check(summary, bytes.as_slice()).is_err(), "{key}");
        }
        for i in [1, 2, 4, 6] {
            let mut bad = rows.clone();
            bad.remove(i);
            let (summary, bytes) = seal(s.clone(), &bad);
            assert!(check(summary, bytes.as_slice()).is_err(), "缺少 {i}");
            let mut bad = rows.clone();
            bad.push(rows[i].clone());
            let (summary, bytes) = seal(s.clone(), &bad);
            assert!(check(summary, bytes.as_slice()).is_err(), "重复 {i}");
        }
    }

    #[test]
    fn incomplete_input_cannot_hide_a_failure_or_resolve_a_previous_issue() {
        let (s, mut rows) = example();
        let (orig, bytes) = seal(s.clone(), &rows);
        let original = check(orig, bytes.as_slice()).unwrap();
        rows[1]["status"] = json!("unknown");
        rows[1]["bounds_conflict"] = json!(true);
        rows[2]["status"] = json!("fail");
        rows[2]["reason"] = json!("geometry_conflict");
        rows[3]["status"] = json!("unknown");
        rows[3]["reason"] = json!("budget_time");
        for row in &mut rows[2..=4] {
            mark_incomplete(row);
        }
        rows.remove(5);
        assert_eq!(rows[2]["status"], "fail");
        let mut next = s;
        next["run_id"] = json!("2");
        rows[0] = manifest(&next);
        let (summary, bytes) = seal(next, &rows);
        let incomplete = check(summary, bytes.as_slice()).unwrap();
        assert_eq!(incomplete.summary["issues"], 0);
        assert_eq!(incomplete.summary["observed_failures"], 1);
        assert_eq!(incomplete.summary["reason_counts"]["budget_time"], 1);
        assert!(!incomplete.trusted());
        let diff = original.diff(&incomplete).unwrap();
        assert_eq!(diff["resolved"], json!([]));
        assert_eq!(diff["unverified"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn diff_requires_both_run_scope_and_input_versions() {
        let (s, mut rows) = example();
        let (original, bytes) = seal(s.clone(), &rows);
        let before = check(original, bytes.as_slice()).unwrap();
        rows.remove(5);
        let mut s = s;
        s["run_id"] = json!("2");
        rows[0] = manifest(&s);
        let (s, bytes) = seal(s, &rows);
        let mut after = check(s, bytes.as_slice()).unwrap();
        assert_eq!(
            before.diff(&after).unwrap()["resolved"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        for key in [
            "dbnum",
            "generation",
            "oracle_version",
            "predicate_version",
            "schema_version",
        ] {
            let saved = after.summary[key].take();
            assert!(before.diff(&after).is_err(), "{key}");
            after.summary[key] = saved;
        }
        after.scope.instances = BTreeMap::from([("42_3".to_owned(), 1)]);
        assert!(before.diff(&after).is_err());
    }
}
