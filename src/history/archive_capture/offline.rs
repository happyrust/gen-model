//! Pure reads over an immutable, published prefix. No source service, mutable
//! model state or current database lookup is reachable through the loader.
use super::{database, key};
use crate::history::{
    node_diff_summary::{confirm_gate, confirm_threshold_units},
    node_versions::{WindowChanges, fold_window},
    time_resolve::{VersionInstant, resolve_at_rows},
    unit_versions::{RootChange, UnitVersionImpact, UnitVersionsError as Error},
};
use crate::model_domain::model_impact::OperationImpact;
use e3d_io::refno::RefNo;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    sync::Arc,
};

type Result<T> = std::result::Result<T, Error>;
type Params = BTreeMap<String, String>;
fn missing(s: impl std::fmt::Display) -> Error {
    Error::new("HISTORY_INCOMPLETE", s)
}
fn invalid(s: &str) -> Error {
    Error::new("INVALID_FIELD", format!("无效参数 {s}"))
}
fn stale() -> Error {
    Error::new("SOURCE_CHANGED", "历史归档修订已变化，请重新加载")
}
fn not_found(s: &str) -> Error {
    Error::new("REFNO_NOT_FOUND", s)
}
fn bad_page() -> Error {
    Error::new("INVALID_PAGE", "分页超出归档范围，或缺少修订标识")
}
fn id(s: &str) -> Result<RefNo> {
    let x = crate::model::service::parse_refno(s).map_err(|_| Error::new("INVALID_REFNO", s))?;
    database(x).map_err(|_| Error::new("INVALID_REFNO", s))?;
    Ok(x)
}
fn number(p: &Params, k: &str) -> Result<Option<u32>> {
    p.get(k)
        .map(|v| {
            v.parse::<u32>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| invalid(k))
        })
        .transpose()
}
fn required(p: &Params, k: &str) -> Result<u32> {
    number(p, k)?.ok_or_else(|| invalid(k))
}
fn index(p: &Params, k: &str, default: usize) -> Result<usize> {
    p.get(k)
        .map_or(Ok(default), |v| v.parse::<usize>().map_err(|_| invalid(k)))
}
fn scope(p: &Params) -> Result<bool> {
    match p.get("scope").map(String::as_str).unwrap_or("subtree") {
        "subtree" => Ok(true),
        "self" | "self_only" => Ok(false),
        _ => Err(invalid("scope")),
    }
}
fn parse_flag(p: &Params, k: &str) -> Result<bool> {
    match p.get(k).map(String::as_str).unwrap_or("false") {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(invalid(k)),
    }
}
fn string<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| missing(format!("缺少 {k}")))
}
fn rows<'a>(v: &'a Value, k: &str) -> Result<&'a [Value]> {
    v.get(k)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| missing(format!("缺少 {k}")))
}
fn page(
    p: &Params,
    total: usize,
    default: usize,
    max: usize,
) -> Result<(usize, usize, Option<usize>)> {
    let offset = index(p, "offset", 0)?;
    let limit = index(p, "limit", default)?;
    if offset > total || !(1..=max).contains(&limit) {
        return Err(bad_page());
    }
    let end = offset.saturating_add(limit).min(total);
    Ok((offset, end, (end < total).then_some(end)))
}
fn slash(v: &Value) -> Value {
    v.as_str()
        .map_or(Value::Null, |x| Value::String(x.replace('_', "/")))
}
fn tags(v: &Value, k: &str) -> Vec<String> {
    v[k].as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(String::from)
        .collect()
}

pub fn query(
    dbnum: u32,
    revision: &str,
    sessions: &[u32],
    route: &str,
    params: &Params,
    mut load: impl FnMut(u32) -> anyhow::Result<Value>,
) -> Result<Value> {
    query_shared(dbnum, revision, sessions, route, params, |at| {
        load(at).map(Arc::new)
    })
}

pub fn query_shared(
    dbnum: u32,
    revision: &str,
    sessions: &[u32],
    route: &str,
    params: &Params,
    load: impl FnMut(u32) -> anyhow::Result<Arc<Value>>,
) -> Result<Value> {
    if sessions.is_empty()
        || revision.is_empty()
        || sessions[0] == 0
        || sessions.windows(2).any(|w| w[1] <= w[0])
    {
        return Err(missing("未发布或乱序的保存链"));
    }
    if number(params, "archive_dbnum")?.is_some_and(|n| n != dbnum) {
        return Err(stale());
    }
    for k in ["archive_revision", "revision", "manifest_revision"] {
        if params.get(k).is_some_and(|s| s != revision) {
            return Err(stale());
        }
    }
    let route = route.trim_matches('/');
    let route = route.strip_prefix("api/v1/").unwrap_or(route);
    let db = number(params, "dbnum")?.unwrap_or(dbnum);
    let name = if route == "model/history/geometry" {
        "unit_refno"
    } else {
        "refno"
    };
    let root = id(params.get(name).ok_or_else(|| invalid(name))?)?;
    if database(root).map_err(missing)? != db {
        return Err(Error::new("INVALID_REFNO", "参考号与历史库不匹配"));
    }
    let mut repo = Archive {
        dbnum,
        db,
        revision,
        sessions,
        load,
    };
    let k = key(root);
    match route {
        "node/versions"
        | "node/versions/resolve"
        | "element/versions"
        | "element/attribute-history"
        | "model/versions" => repo.timeline(route, params, &k),
        "node/history-tree" | "node/history-level" | "node/history-manifest" => {
            repo.frame(route, params, &k)
        }
        "model/history/geometry" => repo.geometry(params, &k),
        "element/attributes-at" => {
            let at = required(params, "sesno")?;
            let frame = repo.at(at)?;
            let fields = props(&frame, &k)?;
            let node = rows(&frame, "nodes")?.iter().find(|n| n["refno"] == k);
            if node.is_none() && fields.is_some() {
                return Err(missing("属性缺少对应的历史节点"));
            }
            let mut reply = json!({"refno":root.to_string(),"dbnum":db,"sesno":at,"exists":node.is_some(),"noun":node.map(|n|&n["noun"]),"elapsed_ms":0,"complete":true,"attributes":[],"diagnostics":{}});
            if node.is_some() {
                let fields = fields.ok_or_else(|| missing("历史属性未归档"))?;
                reply["attributes"] = fields;
                let meta = &frame["attributes"][&k];
                reply["complete"] = meta.get("complete").cloned().unwrap_or(json!(true));
                if let Some(i) = meta["diagnostics"].as_u64() {
                    reply["diagnostics"] = serde_json::from_str(
                        frame["diagnostics"][i as usize]
                            .as_str()
                            .ok_or_else(|| missing("历史属性诊断缺失"))?,
                    )
                    .map_err(missing)?;
                }
            }
            Ok(reply)
        }
        "element/attribute-diff" | "node/diff-summary" => {
            let a = required(params, "a")?;
            let b = required(params, "b")?;
            if a >= b {
                return Err(Error::new("INVALID_VERSION_PAIR", "A 必须早于 B"));
            }
            let old = repo.at(a)?;
            let new = repo.at(b)?;
            let x = Frame::new(&old)?;
            let y = Frame::new(&new)?;
            if route == "element/attribute-diff" {
                let mut out = delta(&x, &y, &k)?;
                out["dbnum"] = json!(db);
                out["refno"] = json!(root.to_string());
                out["a"] = json!(a);
                out["b"] = json!(b);
                out["file_latest_sesno"] = json!(repo.head());
                Ok(out)
            } else {
                summary(&x, &y, &k, scope(params)?, db, a, b)
            }
        }
        _ => Err(Error::new("INVALID_FIELD", "未登记的历史查询")),
    }
}

struct Archive<'a, F> {
    dbnum: u32,
    db: u32,
    revision: &'a str,
    sessions: &'a [u32],
    load: F,
}
impl<F: FnMut(u32) -> anyhow::Result<Arc<Value>>> Archive<'_, F> {
    fn head(&self) -> u32 {
        *self.sessions.last().unwrap()
    }
    fn get(&mut self, i: usize) -> Result<Arc<Value>> {
        let at = self.sessions[i];
        let x = (self.load)(at).map_err(missing)?;
        if x["dbnum"] != self.dbnum
            || x["sesno"] != at
            || x["format"] != 1
            || i > 0 && x["previous"] != self.sessions[i - 1]
        {
            return Err(missing(format!(
                "归档库 {} 会话 {at} 的格式、编号或前驱不一致",
                self.dbnum
            )));
        }
        Ok(x)
    }
    fn at(&mut self, at: u32) -> Result<Arc<Value>> {
        if self.db == self.dbnum {
            let i = self
                .sessions
                .binary_search(&at)
                .map_err(|_| Error::new("SESSION_NOT_FOUND", at))?;
            return self.get(i);
        }
        let peer = self.db.to_string();
        for i in (0..self.sessions.len()).rev() {
            let row = self.get(i)?;
            if row["sources"][&peer]["sesno"] == at {
                return Ok(row);
            }
        }
        Err(missing("归档内无对应的跨库时点"))
    }
    fn geometry(&mut self, p: &Params, k: &str) -> Result<Value> {
        let at = required(p, "sesno")?;
        let row = self.at(at)?;
        let u = rows(&row, "units")?
            .iter()
            .find(|u| u["unit_refno"] == k)
            .ok_or_else(|| not_found(k))?;
        let mut v = u["geometry"].clone();
        if row["unit_time_from_frame"] == true && self.db == self.dbnum {
            if !v.is_object() || v.get("sesno").is_some() {
                return Err(missing("历史几何保存标志不符"));
            }
            v["sesno"] = json!(at);
            v["session_time"] = row["session_time"].clone();
            for kind in ["instances", "tubes"] {
                for obj in v[kind]
                    .as_array_mut()
                    .ok_or_else(|| missing("几何行不可用"))?
                {
                    if let Some(direct) = obj["direct_model"].as_object_mut() {
                        direct.insert("sesno".to_string(), json!(at));
                    }
                }
            }
        }
        if v["dbnum"] != self.db
            || v["sesno"] != at
            || v["unit_refno"] != k
            || v["stats"]["failed"] != 0
            || v["geometryKey"].as_str().is_none_or(str::is_empty)
        {
            return Err(missing("历史几何未完整归档或与会话不匹配"));
        }
        rows(&v, "instances")?;
        rows(&v, "tubes")?;
        v["stats"]["elapsed_ms"] = json!(0);
        Ok(v)
    }
    fn frame(&mut self, route: &str, p: &Params, k: &str) -> Result<Value> {
        let at = match number(p, "sesno")? {
            Some(v) => v,
            None if route == "node/history-level"
                && !p.contains_key("parent_refno")
                && !p.contains_key("revision")
                && index(p, "offset", 0)? == 0 =>
            {
                let mut first = None;
                for i in 0..self.sessions.len() {
                    let r = self.get(i)?;
                    if rows(&r, "nodes")?.iter().any(|n| n["refno"] == k) {
                        first = Some(self.sessions[i]);
                        break;
                    }
                }
                first.ok_or_else(|| not_found(k))?
            }
            _ => return Err(invalid("sesno")),
        };
        let subtree = route == "node/history-level" || scope(p)?;
        let current = self.at(at)?;
        let frame = Frame::from_scope(&current, k, subtree)?;
        if route == "node/history-manifest" {
            let base = number(p, "base_sesno")?;
            if (base.is_some() || index(p, "offset", 0)? > 0) && !p.contains_key("revision") {
                return Err(bad_page());
            }
            let prior = base.map(|s| self.at(s)).transpose()?;
            let base_frame = prior
                .as_deref()
                .map(|data| Frame::from_scope(data, k, subtree))
                .transpose()?;
            return manifest(
                &frame,
                base_frame.as_ref(),
                self.db,
                at,
                base,
                k,
                self.revision,
                p,
                subtree,
            );
        }
        if route == "node/history-tree" && !p.contains_key("revision") {
            return Err(invalid("revision"));
        }
        tree(
            &frame,
            self.db,
            at,
            k,
            self.revision,
            p,
            route == "node/history-level",
            subtree,
        )
    }
}

fn pins(data: &Value, revision: &str) -> Value {
    let mut table = data.as_object().cloned().unwrap_or_default();
    for p in table.values_mut() {
        p["revision"] = json!(revision);
    }
    Value::Object(table)
}

struct Frame<'a> {
    data: &'a Value,
    nodes: HashMap<&'a str, &'a Value>,
    children: HashMap<&'a str, Vec<&'a str>>,
    units: HashMap<&'a str, &'a Value>,
}

impl<'a> Frame<'a> {
    // An archived snapshot is already materialized. For self reads, avoid
    // rebuilding its hierarchy and indexing unrelated units or member lists.
    fn from_scope(data: &'a Value, root: &str, subtree: bool) -> Result<Self> {
        if subtree {
            return Self::new(data);
        }
        let mut frame = Self {
            data,
            nodes: HashMap::new(),
            children: HashMap::new(),
            units: HashMap::new(),
        };
        let nodes = rows(data, "nodes")?;
        for row in nodes.iter().filter(|n| n["refno"] == root) {
            if frame.nodes.insert(string(row, "refno")?, row).is_some() {
                return Err(missing("归档节点重复"));
            }
        }
        if let Some(unit) = frame.nodes.get(root).and_then(|n| n["unit"].as_str()) {
            if unit != root {
                for row in nodes.iter().filter(|n| n["refno"] == unit) {
                    if frame.nodes.insert(unit, row).is_some() {
                        return Err(missing("归档所属单元节点重复"));
                    }
                }
            }
            for row in rows(data, "units")?
                .iter()
                .filter(|u| u["unit_refno"] == unit)
            {
                if frame.units.insert(unit, row).is_some() {
                    return Err(missing("交付单元重复"));
                }
            }
        }
        Ok(frame)
    }
    fn new(data: &'a Value) -> Result<Self> {
        let mut nodes = HashMap::new();
        let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
        for row in rows(data, "nodes")? {
            let id = string(row, "refno")?;
            if nodes.insert(id, row).is_some() {
                return Err(missing("归档节点重复"));
            }
            if let Some(parent) = row["parent"].as_str() {
                children.entry(parent).or_default().push(id);
            }
        }
        // Prefer the stored member list over refno sorting.
        for (&id, n) in &nodes {
            if let Some(v) = n["members"].as_array() {
                let keys = v.iter().filter_map(Value::as_str).collect::<Vec<_>>();
                if keys.len() != v.len() {
                    return Err(missing("成员引用无效"));
                }
                children.insert(id, keys);
            }
        }
        let mut units = HashMap::new();
        if let Some(list) = data.get("units") {
            for u in list.as_array().ok_or_else(|| missing("单元清单损坏"))? {
                if units.insert(string(u, "unit_refno")?, u).is_some() {
                    return Err(missing("交付单元重复"));
                }
            }
        }
        Ok(Self {
            data,
            nodes,
            children,
            units,
        })
    }
    fn walk(&self, root: &str, stop_at_unit: bool) -> Result<Vec<&'a str>> {
        let Some((&first, _)) = self.nodes.get_key_value(root) else {
            return Ok(Vec::new());
        };
        let mut bfs = VecDeque::from([first]);
        let mut result = Vec::new();
        let mut seen = HashSet::new();
        while let Some(k) = bfs.pop_front() {
            if !seen.insert(k) || seen.len() > 200_000 {
                return Err(missing("归档子树重复、成环或超过节点上限"));
            }
            if !self.nodes.contains_key(k) {
                return Err(missing(format!("缺少归档子节点 {k}")));
            }
            result.push(k);
            if stop_at_unit && self.nodes[k]["unit"] == k {
                if !self.units.contains_key(k) {
                    return Err(missing(format!("缺少归档单元 {k}")));
                }
                continue;
            }
            if let Some(items) = self.children.get(k) {
                bfs.extend(items.iter().copied())
            }
        }
        Ok(result)
    }
    fn node(&self, k: &str, root: &str) -> Value {
        let mut v = self.nodes[k].clone();
        v.as_object_mut().unwrap().remove("members");
        if k == root {
            v["parent"] = Value::Null;
        }
        v
    }
    fn manifest_units_in_scope(&self, k: &str, subtree: bool) -> Result<Vec<&'a str>> {
        if subtree {
            return self.manifest_units(k);
        }
        let Some(node) = self.nodes.get(k) else {
            return Ok(Vec::new());
        };
        let unit = match node.get("unit") {
            Some(Value::Null) => return Ok(Vec::new()),
            Some(Value::String(unit)) => unit.as_str(),
            _ => return Err(missing("所属单元标识无效")),
        };
        if !self.nodes.get(unit).is_some_and(|n| n["unit"] == unit)
            || !self.units.contains_key(unit)
        {
            return Err(missing(format!("缺少归档所属单元 {unit}")));
        }
        Ok(vec![unit])
    }
    fn manifest_units(&self, k: &str) -> Result<Vec<&'a str>> {
        let root = self
            .nodes
            .get(k)
            .and_then(|n| n["unit"].as_str())
            .unwrap_or(k);
        let list = self.walk(root, true)?;
        if list.is_empty() && self.nodes.contains_key(k) {
            return Err(missing("缺少所属单元"));
        }
        Ok(list
            .into_iter()
            .filter(|v| self.units.contains_key(v))
            .collect())
    }
}

fn manifest(
    f: &Frame<'_>,
    prior: Option<&Frame<'_>>,
    db: u32,
    at: u32,
    base: Option<u32>,
    k: &str,
    revision: &str,
    p: &Params,
    subtree: bool,
) -> Result<Value> {
    let ids = f.manifest_units_in_scope(k, subtree)?;
    let (begin, end, next) = page(p, ids.len(), 1000, 5000)?;
    let old = prior
        .map(|x| x.manifest_units_in_scope(k, subtree))
        .transpose()?
        .unwrap_or_default()
        .into_iter()
        .collect::<HashSet<_>>();
    let mut items = Vec::new();
    let mut reused = 0;
    for &u in &ids[begin..end] {
        let item = f.units[u];
        let key = string(&item["geometry"], "geometryKey")?;
        let reuse = old.contains(u)
            && !key.is_empty()
            && item["source_dbnum"].is_null()
            && prior.and_then(|v| v.units.get(u)).is_some_and(|v| {
                v["geometry"]["geometryKey"] == key
                    && v["owner"] == item["owner"]
                    && v["noun"] == item["noun"]
            });
        reused += usize::from(reuse);
        let mut out =
            json!({"unit_refno":u,"noun":item["noun"],"owner":item["owner"],"reuse_base":reuse});
        if let Some(src) = item.get("source_dbnum") {
            out["source_dbnum"] = src.clone()
        }
        items.push(out);
    }
    Ok(
        json!({"dbnum":db,"refno":k,"sesno":at,"scope":if subtree {"subtree"} else {"self"},"base_sesno":base,"revision":revision,"exists":f.nodes.contains_key(k),"complete":true,
        "sources":pins(&f.data["sources"],revision),"units":items,"total":ids.len(),"next_offset":next,
        "session_time":f.data["session_time"],"user":f.data["user"],"comment":f.data["comment"],
        "confirm_threshold":confirm_threshold_units(),"reuse_stats":{"reasons":{"reused":reused},"elapsed_ms":0,"candidates":{}}}),
    )
}

fn belongs(change: &Value, root: &str) -> (bool, bool) {
    let inside = |k: &str| {
        change[k]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == root))
    };
    (inside("before_path"), inside("after_path"))
}

fn scoped_kind(c: &Value, a: bool, b: bool) -> &str {
    match (a, b, c["kind"].as_str().unwrap_or("modified")) {
        (false, true, "added") => "added",
        (false, true, _) => "entered",
        (true, false, "deleted") => "deleted",
        (true, false, _) => "left",
        (_, _, kind) => kind,
    }
}
fn change_key(c: &Value, kind: &str) -> Value {
    json!({"kind":kind,"refno":c["refno"],"name":c["name"],"noun":c["noun"],"attributes":c["attributes"]})
}
fn tree(
    f: &Frame<'_>,
    db: u32,
    at: u32,
    k: &str,
    revision: &str,
    p: &Params,
    level: bool,
    subtree: bool,
) -> Result<Value> {
    let parent = p.get("parent_refno").map(|x| id(x).map(key)).transpose()?;
    let list = if subtree {
        f.walk(k, false)?
    } else if f.nodes.contains_key(k) {
        vec![k]
    } else {
        Vec::new()
    };
    let scoped = if let Some(parent) = parent.as_ref() {
        if !list.contains(&parent.as_str()) {
            return Err(bad_page());
        }
        if subtree {
            f.children.get(parent.as_str()).cloned().unwrap_or_default()
        } else {
            Vec::new()
        }
    } else {
        list
    };
    let mut out = json!({"dbnum":db,"refno":k,"sesno":at,"revision":revision,"previous":f.data["previous"],"sources":pins(&f.data["sources"],revision)});
    if level {
        if !p.contains_key("revision") && (parent.is_some() || index(p, "offset", 0)? > 0) {
            return Err(bad_page());
        }
        if !f.nodes.contains_key(k) {
            return Err(not_found(k));
        }
        let par = parent.as_deref().unwrap_or(k);
        let items = f.children.get(par).map(Vec::as_slice).unwrap_or(&[]);
        let (start, end, next) = page(p, items.len(), 256, 4096)?;
        out["root"] = f.node(k, k);
        out["parent_refno"] = json!(par);
        out["total_children"] = json!(items.len());
        out["offset"] = json!(start);
        out["next_offset"] = json!(next);
        out["children"] = Value::Array(items[start..end].iter().map(|id| f.node(id, k)).collect());
        return Ok(out);
    }
    out["scope"] = json!(if subtree { "subtree" } else { "self" });
    let mut changes = Vec::new();
    if parent.is_none() && !f.data["previous"].is_null() {
        for c in rows(f.data, "changes")? {
            if !subtree && c["refno"] != k {
                continue;
            }
            let (a, b) = belongs(c, k);
            if !a && !b {
                continue;
            }
            let mut row = change_key(c, scoped_kind(c, a, b));
            for name in ["before_owner", "after_owner", "source_dbnum"] {
                if let Some(v) = c.get(name) {
                    row[name] = v.clone();
                }
            }
            changes.push(row)
        }
    }
    let total = scoped.len().max(changes.len());
    let (start, end, next) =
        if parent.is_some() || p.contains_key("limit") || p.contains_key("offset") {
            page(p, total, 1000, 5000)?
        } else {
            (0, total, None)
        };
    out["previous_sources"] = pins(&f.data["previous_sources"], revision);
    out["parent_refno"] = json!(parent);
    out["total"] = json!(scoped.len());
    out["total_changes"] = json!(changes.len());
    out["offset"] = json!(start);
    out["next_offset"] = json!(next);
    out["nodes"] = Value::Array(
        scoped
            .iter()
            .skip(start)
            .take(end - start)
            .map(|n| {
                let mut node = f.node(n, k);
                if !subtree {
                    node["has_children"] = json!(false);
                }
                node
            })
            .collect(),
    );
    out["changes"] = Value::Array(changes.into_iter().skip(start).take(end - start).collect());
    Ok(out)
}

fn op(c: &Value) -> OperationImpact {
    match c["impact"].as_str() {
        Some("noop") => OperationImpact::Skip,
        Some("placement") => OperationImpact::TransformOnly,
        _ => OperationImpact::Regen,
    }
}
fn attribute_delta(c: &Value) -> Result<Value> {
    let fields = rows(c, "delta")?;
    let mut count = fields.len();
    let kind = match c["kind"].as_str() {
        Some("added") => "created",
        Some("deleted") => "deleted",
        _ => "modified",
    };
    let mut result = json!({"kind":kind,"changes":fields,"impact":c["impact"]});
    if c["before_owner"] != c["after_owner"]
        && !c["before_owner"].is_null()
        && !c["after_owner"].is_null()
    {
        result["owner"] = json!([slash(&c["before_owner"]), slash(&c["after_owner"])]);
        count += 1;
    }
    if let Some(members) = c.get("members") {
        result["members"] = members.clone();
        count += 1;
    }
    result["changed_count"] = json!(count);
    Ok(result)
}
fn self_impact(c: &Value) -> RootChange {
    match c["kind"].as_str() {
        Some("added") => RootChange::Inserted,
        Some("deleted") => RootChange::Deleted,
        _ => RootChange::Modified(op(c)),
    }
}
fn key_id(v: &Value) -> Result<Option<RefNo>> {
    v.as_str().map(id).transpose()
}

impl<F: FnMut(u32) -> anyhow::Result<Arc<Value>>> Archive<'_, F> {
    fn timeline(&mut self, route: &str, p: &Params, k: &str) -> Result<Value> {
        let subtree = scope(p)?;
        let include = parse_flag(p, "include_attributes")?;
        let start = match number(p, "since_sesno")? {
            None => 0,
            Some(n) => {
                self.sessions
                    .binary_search(&n)
                    .map_err(|_| Error::new("SESSION_NOT_FOUND", n))?
                    + 1
            }
        };
        let limit = index(p, "limit", 500)?.clamp(1, 5000);
        let mut versions = Vec::new();
        let mut noun = None;
        let mut root: Option<String> = None;
        let mut unit_noun = Value::Null;
        // Preserve the exact parent chain of the last live node. An ancestor-only
        // transform is a version even when this node has no diff record.
        let mut ancestors = Vec::new();
        let mut candidate_count = 0;
        for i in 0..self.sessions.len() {
            let row = self.get(i)?;
            if i == 0
                && let Some(row_nodes) = row.get("nodes").and_then(Value::as_array)
            {
                let mut by_id = HashMap::with_capacity(row_nodes.len());
                for n in row_nodes {
                    by_id.insert(string(n, "refno")?, n);
                }
                if let Some(n) = by_id.get(k) {
                    noun = n["noun"].as_str().map(String::from);
                    root = n["unit"].as_str().map(String::from);
                    if let Some(u) = root.as_deref().and_then(|v| by_id.get(v)) {
                        unit_noun = u["noun"].clone();
                    }
                    let mut parent = n["parent"].as_str();
                    while let Some(value) = parent {
                        if ancestors.len() >= 256 {
                            return Err(missing("归档上级关系过深"));
                        }
                        ancestors.push(value.to_owned());
                        parent = by_id.get(value).and_then(|item| item["parent"].as_str());
                    }
                }
            }
            let changes = rows(&row, "changes")?;
            candidate_count += changes.len();
            let own = changes.iter().find(|c| c["refno"] == k);
            if let Some(raw) = own {
                noun = raw["noun"].as_str().map(String::from);
                if raw["kind"] != "deleted" {
                    root = raw["after_unit"].as_str().map(String::from);
                    unit_noun = raw["unit_noun"].clone();
                    ancestors = tags(raw, "after_path").into_iter().skip(1).collect();
                }
            }
            if i < start || versions.len() > limit && route != "node/versions/resolve" {
                continue;
            }
            if self.db != self.dbnum && row["sources"][self.db.to_string()]["sesno"].is_null() {
                continue;
            }
            let at = if self.db == self.dbnum {
                self.sessions[i]
            } else {
                row["sources"][self.db.to_string()]["sesno"]
                    .as_u64()
                    .ok_or_else(|| missing("缺少外库会话"))? as u32
            };
            if self.db != self.dbnum && versions.last().is_some_and(|v: &Value| v["sesno"] == at) {
                continue;
            }
            let mut master = WindowChanges::new();
            let mut unit_changes = WindowChanges::new();
            let mut records = Vec::new();
            let mut metadata = 0;
            for c in changes {
                let cid = string(c, "refno")?;
                if let Some(ref unit) = root {
                    if cid == unit {
                        unit_changes.node = self_impact(c)
                    }
                    if c["before_unit"] == *unit || c["after_unit"] == *unit {
                        unit_changes.push(None, op(c));
                    }
                }
                let (a, b) = belongs(c, k);
                let direct = k == cid;
                if !(direct || subtree && (a || b)) {
                    if subtree && c["ancestor_moved"] == true && ancestors.iter().any(|n| n == cid)
                    {
                        master.push(
                            root.as_deref().map(id).transpose()?,
                            OperationImpact::TransformOnly,
                        );
                    }
                    continue;
                }
                let kind = if subtree {
                    scoped_kind(c, a, b)
                } else {
                    string(c, "kind")?
                };
                let old = key_id(&c["before_unit"])?;
                let new = key_id(&c["after_unit"])?;
                if include {
                    records.push(change_key(c, kind));
                    metadata += usize::from(kind == "metadata");
                    if c["attribute_only"] == true && kind == "metadata" {
                        continue;
                    }
                }
                if direct {
                    master.node = self_impact(c);
                }
                if subtree && a && (!b || old != new) {
                    master.push(old, OperationImpact::Regen)
                }
                if b || !subtree {
                    let impact = if matches!(kind, "entered" | "reparented") {
                        OperationImpact::Regen
                    } else {
                        op(c)
                    };
                    master.push(if b { new } else { old }, impact)
                }
            }
            let mut v = json!({"sesno":at,"session_time":row["session_time"]});
            match route {
                "element/attribute-history" => {
                    let Some(c) = own else { continue };
                    let details = attribute_delta(c)?;
                    if details["changed_count"] == 0 && details["kind"] == "modified" {
                        continue;
                    }
                    v.as_object_mut()
                        .unwrap()
                        .extend(details.as_object().unwrap().clone());
                    v["user"] = row["user"].clone();
                    v["comment"] = row["comment"].clone();
                }
                "element/versions" => {
                    let unit = fold_window(&unit_changes).map(|x| x.0);
                    if unit.is_none() && own.is_none() {
                        continue;
                    }
                    v["element_impact"] = own.map(|c| c["impact"].clone()).unwrap_or(Value::Null);
                    v["unit_impact"] = json!(unit);
                }
                "model/versions" => {
                    let Some((impact, ..)) = fold_window(&unit_changes) else {
                        continue;
                    };
                    v["impact_kind"] = json!(impact);
                }
                _ => {
                    let fold = fold_window(&master);
                    let attr = fold.is_none() && metadata > 0;
                    let Some((impact, own_impact, changed, touched)) =
                        fold.or_else(|| attr.then_some((UnitVersionImpact::Noop, None, 0, 0)))
                    else {
                        continue;
                    };
                    v["impact"] = json!(impact);
                    v["self_impact"] = json!(own_impact);
                    v["units_changed"] = json!(changed);
                    v["units_touched"] = json!(touched);
                    if include {
                        v["changed_nodes"] = json!(records.len());
                        v["metadata_nodes"] = json!(metadata);
                        v["attribute_only"] = json!(attr);
                        v["user"] = row["user"].clone();
                        v["comment"] = row["comment"].clone();
                        v["change_keys"] = Value::Array(records);
                    }
                }
            }
            versions.push(v);
        }
        let noun = noun.ok_or_else(|| not_found(k))?;
        if route == "node/versions/resolve" {
            let times = versions
                .iter()
                .map(|x| VersionInstant {
                    sesno: x["sesno"].as_u64().unwrap() as u32,
                    session_time: x["session_time"].as_str().map(String::from),
                })
                .collect::<Vec<_>>();
            let instant = p.get("at").ok_or_else(|| invalid("at"))?;
            let (sesno, time) = resolve_at_rows(&times, instant).map_err(|e| {
                Error::new(
                    crate::history::realtime::resolve_error_code(e),
                    "无法定位历史时间",
                )
            })?;
            return Ok(json!({"sesno":sesno,"session_time":time}));
        }
        let more = versions.len() > limit;
        versions.truncate(limit);
        let mut out = json!({"dbnum":self.db,"refno":k.replace('_',"/"),"noun":noun,"unit_root":root.as_deref().map(|r|r.replace('_',"/")),"unit_noun":unit_noun,
            "file_latest_sesno":self.head(),"truncated":more,"elapsed_ms":0,"cached":true,"stats":{"sessions":self.sessions.len(),"candidates":candidate_count}});
        match route {
            "model/versions" => {
                if root.as_deref() != Some(k) {
                    return Err(Error::new("NOT_A_DELIVERY_UNIT_ROOT", k));
                }
                out["unit_refno"] = json!(k.replace('_', "/"));
                out["unit_noun"] = json!(noun);
            }
            "node/versions" => out["scope"] = json!(if subtree { "subtree" } else { "self" }),
            _ => {}
        }
        out[if route == "element/attribute-history" {
            "entries"
        } else {
            "versions"
        }] = Value::Array(versions);
        Ok(out)
    }
}
fn props(row: &Value, k: &str) -> Result<Option<Value>> {
    let Some(field) = row["attributes"].get(k) else {
        return Ok(None);
    };
    let raw = field.get("rows").unwrap_or(field);
    let result = if let Some(s) = raw.as_str() {
        serde_json::from_str(s).map_err(missing)?
    } else {
        raw.clone()
    };
    if !result.is_array() {
        return Err(missing("归档属性行损坏"));
    }
    Ok(Some(result))
}
fn fields(v: &Value) -> Result<Vec<crate::e3d_direct::element_attributes::AttributeValue>> {
    v.as_array()
        .ok_or_else(|| missing("属性非数组"))?
        .iter()
        .map(|r| {
            Ok(crate::e3d_direct::element_attributes::AttributeValue {
                name: string(r, "name")?.to_owned(),
                value_type: string(r, "value_type")?.to_owned(),
                display: string(r, "display")?.to_owned(),
                is_unset: r["is_unset"]
                    .as_bool()
                    .ok_or_else(|| missing("缺少未设置标志"))?,
                value: r["value"].clone(),
                origin: "archive",
                is_uda: r["is_uda"] == true,
                editable: false,
            })
        })
        .collect()
}
fn delta(a: &Frame<'_>, b: &Frame<'_>, k: &str) -> Result<Value> {
    use crate::history::attribute_history::{diff_attribute_tables, diff_members};
    let before = a.nodes.get(k).copied();
    let after = b.nodes.get(k).copied();
    let current = after.or(before).ok_or_else(|| not_found(k))?;
    let read = |frame: &Frame<'_>, exists: bool| {
        if !exists {
            return Ok(Vec::new());
        }
        fields(&props(frame.data, k)?.ok_or_else(|| missing(format!("缺少 {k} 的归档属性")))?)
    };
    let previous = read(a, before.is_some())?;
    let now = read(b, after.is_some())?;
    let attrs = diff_attribute_tables(&previous, &now);
    let mut count = attrs.len();
    let mut out = json!({"changes":attrs,"noun":current["noun"],"unit_root":slash(&current["unit"]),"elapsed_ms":0,"stats":{}});
    out["unit_noun"] = current["unit"]
        .as_str()
        .and_then(|u| b.nodes.get(u).or_else(|| a.nodes.get(u)))
        .map(|n| n["noun"].clone())
        .unwrap_or(Value::Null);
    let (kind, impact) = match (before, after) {
        (None, Some(_)) => ("created", json!("delivery")),
        (Some(_), None) => ("deleted", json!("tombstone")),
        (Some(x), Some(y)) => {
            let members = |r: &Value| {
                tags(r, "members")
                    .into_iter()
                    .map(|x| id(&x))
                    .collect::<Result<Vec<_>>>()
            };
            let members = diff_members(&members(x)?, &members(y)?);
            if !members.is_empty() {
                out["members"] = json!(members);
                count += 1;
            }
            if x["parent"] != y["parent"] && !x["parent"].is_null() && !y["parent"].is_null() {
                out["owner"] = json!([slash(&x["parent"]), slash(&y["parent"])]);
                count += 1;
            }
            let adjacent = b.data["previous"] == a.data["sesno"];
            let event = if adjacent {
                rows(b.data, "changes")?.iter().find(|c| c["refno"] == k)
            } else {
                None
            };
            if count == 0 && event.is_none() {
                ("unchanged", Value::Null)
            } else {
                let impact = event.map(|c| c["impact"].clone()).unwrap_or_else(|| {
                    if x["parent"] != y["parent"] || x["members"] != y["members"] {
                        return json!("mesh");
                    }
                    let mut pose = false;
                    for attr in &attrs {
                        use crate::model_domain::model_impact::{
                            AttributeEffect, classify_attribute_effect,
                        };
                        if attr.stamp {
                            continue;
                        }
                        match classify_attribute_effect(&attr.name) {
                            AttributeEffect::DataOnly => {}
                            AttributeEffect::TransformOnly => pose = true,
                            _ => return json!("mesh"),
                        }
                    }
                    json!(if pose { "placement" } else { "noop" })
                });
                ("modified", impact)
            }
        }
        _ => return Err(not_found(k)),
    };
    out["kind"] = json!(kind);
    out["impact"] = impact;
    out["changed_count"] = json!(count);
    Ok(out)
}

fn summary(
    a: &Frame<'_>,
    b: &Frame<'_>,
    k: &str,
    subtree: bool,
    db: u32,
    start: u32,
    end: u32,
) -> Result<Value> {
    use crate::history::node_diff_summary::{DiffGroup, DiffRow, DiffStatus, StatusCounts};
    let current = b
        .nodes
        .get(k)
        .or_else(|| a.nodes.get(k))
        .ok_or_else(|| not_found(k))?;
    let keys = |frame: &Frame<'_>| -> Result<BTreeSet<String>> {
        if subtree {
            Ok(frame
                .walk(k, false)?
                .into_iter()
                .map(String::from)
                .collect())
        } else {
            Ok(frame
                .nodes
                .contains_key(k)
                .then(|| k.to_owned())
                .into_iter()
                .collect())
        }
    };
    let left = keys(a)?;
    let right = keys(b)?;
    let mut groups = BTreeMap::new();
    let mut totals = StatusCounts::default();
    for item in left.union(&right) {
        let x = a.nodes.get(item.as_str()).copied();
        let y = b.nodes.get(item.as_str()).copied();
        let (status, impact) = if !left.contains(item) {
            (DiffStatus::Added, UnitVersionImpact::Delivery)
        } else if !right.contains(item) {
            (DiffStatus::Deleted, UnitVersionImpact::Tombstone)
        } else {
            if x == y && a.data["attributes"][item] == b.data["attributes"][item] {
                continue;
            }
            let d = delta(a, b, item)?;
            if d["kind"] == "unchanged" {
                continue;
            }
            let impact: UnitVersionImpact =
                serde_json::from_value(d["impact"].clone()).map_err(missing)?;
            (
                if impact == UnitVersionImpact::Noop {
                    DiffStatus::Noop
                } else {
                    DiffStatus::Modified
                },
                impact,
            )
        };
        let present =
            if right.contains(item) { y } else { x }.ok_or_else(|| missing("差异节点缺失"))?;
        let root = present["unit"].as_str();
        let owner = root.and_then(|v| b.nodes.get(v).or_else(|| a.nodes.get(v)));
        let group = groups
            .entry(root.map(String::from))
            .or_insert_with(|| DiffGroup {
                unit_root: root.map(|r| r.replace('_', "/")),
                unit_noun: owner.and_then(|x| x["noun"].as_str().map(String::from)),
                unit_name: owner.and_then(|x| x["name"].as_str().map(String::from)),
                counts: Default::default(),
                geometry_changed: false,
                rows: vec![],
                rows_truncated: 0,
            });
        for count in [&mut totals, &mut group.counts] {
            match status {
                DiffStatus::Added => count.added += 1,
                DiffStatus::Deleted => count.deleted += 1,
                DiffStatus::Noop => count.noop += 1,
                DiffStatus::Modified => count.modified += 1,
            }
        }
        group.geometry_changed = group.counts.geometry_changed();
        if group.rows.len() >= 500 {
            group.rows_truncated += 1
        } else {
            group.rows.push(DiffRow {
                refno: item.replace('_', "/"),
                noun: present["noun"].as_str().map(String::from),
                impact,
                status,
                is_node: item == k,
            })
        }
    }
    let total = if subtree {
        b.manifest_units(k)?.len()
    } else {
        usize::from(!current["unit"].is_null())
    };
    let changed = groups
        .values()
        .filter(|v| v.geometry_changed && v.unit_root.is_some())
        .count();
    let threshold = confirm_threshold_units();
    let (confirm, estimated) = confirm_gate(changed, threshold);
    Ok(
        json!({"dbnum":db,"refno":k.replace('_',"/"),"noun":current["noun"],"scope":if subtree{"subtree"}else{"self"},
        "a":start,"b":end,"units":{"total":total,"changed":changed,"unchanged":total.saturating_sub(changed),"complete":true},
        "elements":totals,"groups":groups.into_values().collect::<Vec<_>>(),"needs_confirm":confirm,"estimated_projections":estimated,
        "confirm_threshold_units":threshold,"stats":{},"elapsed_ms":0}),
    )
}
