use super::{database, key};
use crate::e3d_direct::element_attributes::ElementAttributeService;
use crate::history::{
    attribute_history::diff_attribute_tables,
    cancel::CancelToken,
    element_versions::{SessionSets, ancestor_placement_changed, impact_of, modified_record},
    historical_model::source_service,
    history_manifest::{check_geometry_revision, revision},
    history_sessions::Snapshot,
    unit_versions::UnitVersionImpact,
};
use crate::model::{
    mesh_store::is_valid_mesh_key, service::E3dModelService, source_inputs::scan_index,
};
use crate::model_domain::generation_root::{configured_delivery_unit_types, is_delivery_unit_noun};
use aios_e3d_record::{db_file_header::SessionStamp, frozen_source::FrozenSource};
use anyhow::{Context, Result, ensure};
use e3d_io::refno::RefNo;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    path::PathBuf,
};

#[derive(Debug, Clone)]
pub struct Source {
    pub generation: String,
    pub revision: String,
    pub sessions: Vec<u32>,
    pub file: PathBuf,
    pub db_type: String,
    pub times: Vec<Option<String>>,
    pub mesh_dir: PathBuf,
}

pub fn inspect(dbnum: u32) -> Result<Source> {
    let service = source_service()?;
    let file = service.source_file(dbnum)?;
    let rev = revision(file)?;
    let source = FrozenSource::capture(file)?;
    ensure!(source.dbnum() as u32 == dbnum, "归档库身份发生变化");
    let stamps = source.verified_session_chain()?;
    let sessions: Vec<_> = stamps.iter().map(|s| s.sesno).collect();
    ensure!(
        !sessions.is_empty() && sessions.windows(2).all(|w| w[0] < w[1]),
        "库 {dbnum} 保存链为空或顺序异常"
    );
    // A generation with pre-v2 semantics must never receive v2 change rows.
    let generation = format!(
        "inputs-v4:{}",
        source.reopen_verified_at(sessions[0])?.identity_digest()
    );
    check_geometry_revision(&service, dbnum, &rev)?;
    Ok(Source {
        generation,
        revision: rev,
        sessions,
        mesh_dir: service.mesh_dir.clone(),
        file: file.canonicalize()?,
        db_type: source.db_type().to_owned(),
        times: stamps.iter().map(SessionStamp::rfc3339).collect(),
    })
}

struct Element {
    id: RefNo,
    noun: String,
    name: Option<String>,
    owner: Option<RefNo>,
    members: Vec<RefNo>,
    path: Vec<RefNo>,
    unit: Option<RefNo>,
}
impl Element {
    fn row(&self, dbnum: u32) -> Result<Value> {
        let mut row = json!({"refno":key(self.id),"noun":self.noun,"name":self.name,"parent":self.owner.map(key),"has_children":!self.members.is_empty(),"unit":self.unit.map(key),"members":self.members.iter().copied().map(key).collect::<Vec<_>>()});
        let db = database(self.id)?;
        if db != dbnum {
            row["source_dbnum"] = json!(db);
        }
        Ok(row)
    }
}

fn enumerate(
    view: &mut Snapshot<'_>,
    service: &E3dModelService,
    dbnum: u32,
    at: u32,
    types: &[String],
) -> Result<BTreeMap<RefNo, Element>> {
    let index = scan_index(service.source_file(dbnum)?, Some(at))?;
    ensure!(index.dbnum == dbnum, "历史库身份改变");
    let mut todo: VecDeque<_> = index
        .owners
        .keys()
        .map(|&(a, b)| RefNo::new(a, b))
        .collect();
    let mut all = BTreeMap::new();
    let mut visited = HashSet::new();
    while let Some(id) = todo.pop_front() {
        if !visited.insert(id) {
            continue;
        }
        let db = database(id)?;
        view.ensure(db)?;
        let e = view.set.element(id);
        ensure!(e.exists()?, "保存 {at} 缺少成员 {id}");
        let noun = e.element_type()?;
        let members = e.member_refnos()?;
        for &child in &members {
            if db != dbnum || database(child)? != db {
                todo.push_back(child);
            }
        }
        let owner = e
            .owner()?
            .map(|x| x.refno())
            .filter(|o| *o != id && o.is_valid());
        if db == dbnum
            && let Some(o) = owner
            && database(o)? != db
        {
            // A foreign owner anchors a local subtree; siblings are not
            // part of this archive unless reached by a member relation.
            view.ensure(database(o)?)?;
        }
        let unit = is_delivery_unit_noun(&noun, types).then_some(id);
        all.insert(
            id,
            Element {
                id,
                noun,
                name: e.stored_name()?,
                owner,
                members,
                path: Vec::new(),
                unit,
            },
        );
    }
    let mut resolved = Vec::with_capacity(all.len());
    for (&id, el) in &all {
        let mut path = vec![id];
        let mut owner = el.owner;
        let mut unit = el.unit;
        while let Some(parent) = owner {
            ensure!(
                !path.contains(&parent) && path.len() < 256,
                "库 {dbnum} 保存 {at} 的 {id} 上级关系循环或过深"
            );
            path.push(parent);
            let Some(p) = all.get(&parent) else { break };
            unit = unit.or(p.unit);
            owner = p.owner;
        }
        if let Some(root) = unit {
            ensure!(
                database(root)? == database(id)?,
                "{id} 跨库位于交付单元 {root} 内，历史几何无法确定"
            );
        }
        resolved.push((id, path, unit));
    }
    for (id, path, unit) in resolved {
        let x = all.get_mut(&id).expect("indexed element");
        x.path = path;
        x.unit = unit;
    }
    Ok(all)
}

fn attributes_at(
    view: &Snapshot<'_>,
    sets: &SessionSets,
    reader: &ElementAttributeService,
    id: RefNo,
) -> Result<crate::e3d_direct::element_attributes::ElementAttributesResponse> {
    let db = database(id)?;
    let pin = view.reader(db, sets).pin(view.pin(db).sesno);
    reader
        .read_pinned(&view.set, &pin, id)?
        .with_context(|| format!("库 {db} 会话 {} 缺少 {id} 的历史属性", pin.sesno))
}

fn path_of(e: Option<&Element>) -> Vec<String> {
    e.into_iter()
        .flat_map(|n| n.path.iter().copied())
        .map(key)
        .collect()
}

fn capture_metadata(
    frozen: &super::HistorySourceSnapshot,
    service: &E3dModelService,
    dbnum: u32,
    stamp: &SessionStamp,
    previous: Option<&SessionStamp>,
    rev: &str,
    reader: &ElementAttributeService,
    prior: Option<&Value>,
) -> Result<(Value, HashSet<String>)> {
    let at = stamp.sesno;
    let sets = SessionSets::open(service, dbnum)?;
    let types = configured_delivery_unit_types();
    let mut view = Snapshot::new(
        service,
        frozen.set.clone(),
        dbnum,
        at,
        rev,
        stamp.local_time().map(|t| t.timestamp()),
    );
    let now = enumerate(&mut view, service, dbnum, at, &types)?;
    let prior = prior.filter(|p| {
        p["sources"].as_object().is_some_and(|x| x.is_empty()) && view.foreign.is_empty()
    });
    let mut old = BTreeMap::new();
    let mut before = None;
    let mut previous_input = None;
    let mut touched = BTreeSet::new();
    if let Some(p) = previous {
        let input = super::HistorySourceSnapshot::new(service, dbnum, p.sesno)?;
        let mut snap = Snapshot::new(
            service,
            input.set.clone(),
            dbnum,
            p.sesno,
            rev,
            p.local_time().map(|t| t.timestamp()),
        );
        old = enumerate(&mut snap, service, dbnum, p.sesno, &types)?;
        let all_dbs = view
            .foreign
            .keys()
            .chain(snap.foreign.keys())
            .copied()
            .collect::<BTreeSet<_>>();
        for db in all_dbs {
            view.ensure(db)?;
            snap.ensure(db)?;
        }
        let window =
            e3d_model::increment::collect_window(service.source_file(dbnum)?, p.sesno, at)?;
        touched.extend(window.diff.changes.iter().map(|c| c.refno()));
        for &id in now.keys().chain(old.keys()) {
            let db = database(id)?;
            if db != dbnum
                && (view.pin(db).sesno != snap.pin(db).sesno
                    || now.contains_key(&id) != old.contains_key(&id))
            {
                touched.insert(id);
            }
        }
        previous_input = Some(input);
        before = Some(snap);
    } else {
        touched.extend(now.keys().copied());
    }
    // Never trust the scope of a single root on changes to membership.
    // Re-evaluate the nearest root on both sides, any enclosing delivery
    // units, and units beneath an edited ancestor.
    let mut dirty = HashSet::new();
    if prior.is_some() {
        for id in &touched {
            for side in [&old, &now] {
                if let Some(node) = side.get(id) {
                    for ancestor in &node.path {
                        if side
                            .get(ancestor)
                            .is_some_and(|p| p.unit == Some(*ancestor))
                        {
                            dirty.insert(*ancestor);
                        }
                    }
                }
            }
        }
        for (&id, node) in &now {
            if node.unit == Some(id) && node.path.iter().any(|ancestor| touched.contains(ancestor))
            {
                dirty.insert(id);
            }
        }
    }
    let mut reuse = HashSet::new();
    let mut attributes = serde_json::Map::new();
    let mut nodes = Vec::with_capacity(now.len());
    let mut units = Vec::new();
    let mut changes = Vec::new();
    let mut diagnostics = HashMap::new();
    for (&id, e) in &now {
        nodes.push(e.row(dbnum)?);
        if e.unit == Some(id) {
            let db = database(id)?;
            let mut unit = json!({"unit_refno":key(id),"owner":e.owner.map(key),"noun":e.noun});
            if db != dbnum {
                unit["source_dbnum"] = json!(db);
            }
            if prior.is_some() && db == dbnum && !dirty.contains(&id) {
                reuse.insert(key(id));
            }
            units.push(unit);
        }
        if let Some(previous) = prior
            && !touched.contains(&id)
        {
            let attr_key = key(id);
            let mut encoded = previous["attributes"][&attr_key].clone();
            let ix = encoded["diagnostics"]
                .as_u64()
                .context("前驱缺少属性诊断编号")? as usize;
            let diag = previous["diagnostics"][ix]
                .as_str()
                .context("前驱缺少属性诊断")?;
            let next = diagnostics.len();
            let index = *diagnostics.entry(diag.to_owned()).or_insert(next);
            encoded["diagnostics"] = json!(index);
            attributes.insert(attr_key, encoded);
            continue;
        }
        let values = attributes_at(&view, &sets, reader, id)
            .with_context(|| format!("库 {dbnum} 保存 {at}，读取 {id}"))?;
        let inputs = crate::history::comparison_inputs::Inputs::read(&view.set, id, &e.noun)
            .with_context(|| format!("库 {dbnum} 保存 {at}，读取 {id} 的模型输入"))?;
        let diag = serde_json::to_string(&values.diagnostics)?;
        let ix = diagnostics.len();
        let index = *diagnostics.entry(diag).or_insert(ix);
        let encoded = serde_json::to_string(&values.attributes)?;
        attributes.insert(
            key(id),
            json!({"rows":encoded,"complete":values.complete,"diagnostics":index,"model_inputs":inputs}),
        );
        if !touched.contains(&id) {
            continue;
        }
        let prev = old.get(&id);
        let mut complete = values.complete;
        let mut moves = false;
        let mut only_attr = false;
        let mut fields = Vec::new();
        let (kind, impact) = if let (Some(p), Some(pv)) = (prev, &before) {
            let record = modified_record(&pv.set, &view.set, id, at).map_err(anyhow::Error::msg)?;
            let prev_attrs = attributes_at(pv, &sets, reader, id)?;
            complete &= prev_attrs.complete;
            fields = diff_attribute_tables(&prev_attrs.attributes, &values.attributes);
            let changed_owner = e.owner != p.owner;
            let raw = record.as_ref().map(|r| impact_of(r.impact));
            only_attr = record.as_ref().is_some_and(|r| r.uda_only) || record.is_none();
            if raw.is_none() && !changed_owner && e.members == p.members && fields.is_empty() {
                continue;
            }
            moves =
                changed_owner || ancestor_placement_changed(&pv.set, &view.set, id).unwrap_or(true);
            if changed_owner {
                ("reparented", UnitVersionImpact::Mesh)
            } else if only_attr || raw == Some(UnitVersionImpact::Noop) {
                ("metadata", UnitVersionImpact::Noop)
            } else {
                ("modified", raw.unwrap_or(UnitVersionImpact::Mesh))
            }
        } else {
            ("added", UnitVersionImpact::Delivery)
        };
        let mut change = change_row(prev, Some(e), kind, impact, only_attr, moves, dbnum)?;
        change["unit_noun"] = json!(
            e.unit
                .and_then(|unit| now.get(&unit))
                .map(|n| n.noun.as_str())
        );
        change["complete"] = json!(complete);
        change["attributes"] = json!(fields.iter().map(|x| &x.name).collect::<Vec<_>>());
        if prev.is_none() {
            fields = diff_attribute_tables(&[], &values.attributes);
        }
        change["delta"] = json!(fields);
        changes.push(change);
    }
    for (&id, e) in &old {
        if now.contains_key(&id) {
            continue;
        }
        let mut change = change_row(
            Some(e),
            None,
            "deleted",
            UnitVersionImpact::Tombstone,
            false,
            false,
            dbnum,
        )?;
        change["unit_noun"] = json!(
            e.unit
                .and_then(|unit| old.get(&unit))
                .map(|n| n.noun.as_str())
        );
        if let Some(pv) = &before {
            let values = attributes_at(pv, &sets, reader, id)?;
            change["complete"] = json!(values.complete);
            change["delta"] = json!(diff_attribute_tables(&values.attributes, &[]));
        }
        changes.push(change);
    }
    let mut diag = vec![String::new(); diagnostics.len()];
    for (value, pos) in diagnostics {
        diag[pos] = value;
    }
    if let Some(pv) = &before {
        pv.verify()?;
        previous_input
            .as_ref()
            .context("缺少历史前驱输入")?
            .proof()?;
    }
    view.verify()?;
    let mut result = json!({"format":1,"dbnum":dbnum,"sesno":at,"previous":previous.map(|p|p.sesno),"revision":rev,
        "session_time":stamp.rfc3339(),"user":stamp.user,"comment":stamp.comment,"sources":view.foreign,"previous_sources":before.as_ref().map(|p|&p.foreign)});
    result["comparison_schema"] = json!(2);
    result["nodes"] = Value::Array(nodes);
    result["units"] = Value::Array(units);
    result["attributes"] = Value::Object(attributes);
    result["diagnostics"] = json!(diag);
    result["changes"] = Value::Array(changes);
    Ok((result, reuse))
}

fn change_row(
    old: Option<&Element>,
    new: Option<&Element>,
    kind: &str,
    impact: UnitVersionImpact,
    only: bool,
    moved: bool,
    dbnum: u32,
) -> Result<Value> {
    let e = new.or(old).context("变更缺少两端")?;
    let mut change = json!({"refno":key(e.id),"name":e.name,"noun":e.noun,"kind":kind,"impact":impact,
        "before_owner":old.and_then(|x|x.owner.map(key)),"after_owner":new.and_then(|x|x.owner.map(key)),
        "before_unit":old.and_then(|x|x.unit.map(key)),"after_unit":new.and_then(|x|x.unit.map(key)),
        "before_path":path_of(old),"after_path":path_of(new),"attribute_only":only,"ancestor_moved":moved,
        "attributes":[],"delta":[]});
    if let (Some(a), Some(b)) = (old, new)
        && a.members != b.members
    {
        change["members"] = json!(crate::history::attribute_history::diff_members(
            &a.members, &b.members
        ));
    }
    if database(e.id)? != dbnum {
        change["source_dbnum"] = json!(database(e.id)?);
    }
    Ok(change)
}

pub async fn capture(
    dbnum: u32,
    sesno: u32,
    attributes: &ElementAttributeService,
) -> Result<Value> {
    capture_after(dbnum, sesno, attributes, None).await
}

/// Reuse verified records only within the same frozen source set. Passing a
/// stale or unrelated prefix falls back to a full read of this save.
pub async fn capture_after(
    dbnum: u32,
    sesno: u32,
    attributes: &ElementAttributeService,
    prior: Option<&Value>,
) -> Result<Value> {
    let service = source_service()?;
    let file = service.source_file(dbnum)?;
    let rev = revision(file)?;
    let source = FrozenSource::capture_at(file, sesno)?;
    ensure!(source.dbnum() as u32 == dbnum, "历史源库号不匹配");
    let chain = source.verified_session_chain()?;
    let pos = chain
        .iter()
        .position(|s| s.sesno == sesno)
        .context("会话不在源链中")?;
    let generator = crate::model::generator_identity::generator_fingerprint();
    let mut frozen = super::HistorySourceSnapshot::new(&service, dbnum, sesno)?;
    let prior = prior.filter(|p| {
        frozen.reusable(p)
            && p["format"] == 1
            && p["comparison_schema"] == 2
            && p["dbnum"] == dbnum
            && p["revision"] == rev
            && p["generator"] == generator
            && p["unit_time_from_frame"] == true
            && pos
                .checked_sub(1)
                .is_some_and(|i| p["sesno"] == chain[i].sesno)
    });
    let (mut row, reuse) = capture_metadata(
        &frozen,
        &service,
        dbnum,
        &chain[pos],
        pos.checked_sub(1).map(|i| &chain[i]),
        &rev,
        attributes,
        prior,
    )?;
    for (db, pin) in row["sources"].as_object().context("缺失外库记录")? {
        frozen.confirm(
            db.parse()?,
            u32::try_from(pin["sesno"].as_u64().context("外库保存缺失")?)?,
        )?;
    }
    row["source_identity"] = json!(source.identity_digest());
    row["generator"] = json!(generator);
    row["unit_time_from_frame"] = json!(true);
    let previous_units: HashMap<&str, &Value> = prior
        .into_iter()
        .flat_map(|p| p["units"].as_array())
        .flatten()
        .filter_map(|row| row["unit_refno"].as_str().map(|id| (id, row)))
        .collect();
    let mut jobs: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (i, unit) in row["units"]
        .as_array_mut()
        .context("归档清单")?
        .iter_mut()
        .enumerate()
    {
        let id = unit["unit_refno"].as_str().context("单元参考号无效")?;
        if reuse.contains(id)
            && let Some(base) = previous_units.get(id)
            && base["owner"] == unit["owner"]
            && base["noun"] == unit["noun"]
            && base["geometry"]["unit_refno"] == id
            && base["geometry"]["stats"]["failed"] == 0
        {
            unit["geometry"] = base["geometry"].clone();
            continue;
        }
        jobs.entry(unit["source_dbnum"].as_u64().map_or(dbnum, |n| n as u32))
            .or_default()
            .push(i);
    }
    let mut meshes: BTreeSet<String> = BTreeSet::new();
    for (db, entries) in jobs {
        let pin = &row["sources"][db.to_string()];
        let (at, version) = if db == dbnum {
            (sesno, rev.clone())
        } else {
            (
                pin["sesno"].as_u64().context("缺少外库会话")? as u32,
                pin["revision"]
                    .as_str()
                    .context("缺少外库修订")?
                    .to_string(),
            )
        };
        check_geometry_revision(&service, db, &version)?;
        for chunk in entries.chunks(16) {
            let ids = chunk
                .iter()
                .map(|&i| {
                    row["units"][i]["unit_refno"]
                        .as_str()
                        .expect("known unit")
                        .to_owned()
                })
                .collect::<Vec<_>>();
            let _slot = crate::history::realtime::RealtimeHistoryState::global()
                .gate()
                .try_acquire()
                .map_err(|_| anyhow::anyhow!("HISTORY_BUSY 历史几何繁忙"))?;
            for (&i, id) in chunk.iter().zip(ids) {
                let unit = crate::model::service::parse_refno(&id)?;
                let val = frozen
                    .compute(&service, db, at, unit, &CancelToken::new())
                    .with_context(|| format!("历史模型库 {db} 保存 {at} 单元 {id}"))?;
                let mut body: Value = serde_json::from_slice(&val.body)?;
                ensure!(
                    body["unit_refno"] == row["units"][i]["unit_refno"]
                        && body["dbnum"] == db
                        && body["sesno"] == at
                        && body["stats"]["failed"] == 0,
                    "历史几何来源未对齐"
                );
                // Exclude timing and nested source save stamps from persistent
                // geometry. They are supplied by the containing frame at read time.
                body["stats"]
                    .as_object_mut()
                    .context("几何统计缺失")?
                    .remove("elapsed_ms");
                if db == dbnum {
                    let header = body.as_object_mut().context("几何响应无效")?;
                    header.remove("sesno");
                    header.remove("session_time");
                    for k in ["instances", "tubes"] {
                        for obj in body[k].as_array_mut().context("几何行缺失")? {
                            if let Some(direct) = obj["direct_model"].as_object_mut() {
                                direct.remove("sesno");
                            }
                        }
                    }
                }
                row["units"][i]["geometry"] = body;
            }
        }
    }
    for unit in row["units"].as_array().context("缺少交付单元")? {
        for kind in ["instances", "tubes"] {
            for obj in unit["geometry"][kind]
                .as_array()
                .context("历史几何明细缺失")?
            {
                if kind == "tubes" && obj["invalid"] == true {
                    continue;
                }
                let mesh = obj["mesh_id"].as_str().context("历史网格没有标识")?;
                ensure!(is_valid_mesh_key(mesh), "网格标识无效");
                meshes.insert(mesh.to_owned());
            }
        }
    }
    for mesh in &meshes {
        ensure!(
            service.mesh_dir.join(format!("{mesh}.mesh")).is_file(),
            "历史网格文件缺失 {mesh}"
        );
    }
    row["meshes"] = json!(meshes);
    row["snapshot"] = frozen.proof()?;
    super::validate_proof(&row)?;
    check_geometry_revision(&service, dbnum, &rev)?;
    source.reopen_verified()?;
    Ok(row)
}
