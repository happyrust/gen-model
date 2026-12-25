//! 单件与批量人工归属。读写共用同一份自动归属快照，保存前按实际差异重新授权。
mod domain;
mod store;

use crate::{
    ApiError, AppState,
    room_membership_api::room_code_of,
    site_access::{self, parse_ref},
};
use aios_core::{RefU64, SUL_DB};
use aios_database::{
    model_domain::direct_tree::DirectTreeService,
    spatial::{query::ElementAttributes, rooms},
};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use domain::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use store::{Snapshot, failure};

pub fn enabled() -> bool {
    std::env::var("PLANT_ROOM_ASSIGNMENTS").as_deref() == Ok("1")
        && aios_database::options::store_mode().is_durable()
        && !aios_database::options::data_face().is_read_through()
}

fn require_enabled() -> Result<(), ApiError> {
    if enabled() {
        Ok(())
    } else {
        Err(ApiError::service_unavailable(
            "rooms.assignments.disabled",
            "当前服务未启用持久化房间纠正，仅可查看自动计算结果",
        ))
    }
}
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Location {
    pub refno: String,
    pub room_num: String,
    pub name: String,
    pub room_code: Option<String>,
    pub site: Option<String>,
    pub site_name: String,
}
#[derive(Deserialize)]
struct Raw {
    holder: String,
    panel: String,
    overlap_fraction: Option<f64>,
    inside_count: Option<u8>,
    center_dist: Option<f32>,
}
type Strength = aios_database::room::strength::RoomStrength;
struct Frame {
    scope: String,
    snapshot: Snapshot,
    epoch: (u64, String),
    definition: String,
    tree: Arc<DirectTreeService>,
    catalog: BTreeMap<String, Location>,
    valid: Rooms,
    automatic: BTreeMap<String, Rooms>,
    primary: BTreeMap<String, String>,
    version: String,
}
fn canonical(s: &str) -> Result<String, ApiError> {
    Ok(parse_ref(s)?.to_string())
}
fn ids(raw: &Rooms) -> Result<Rooms, ApiError> {
    raw.iter().map(|s| canonical(s)).collect()
}
fn version(seq: u64, epoch: &(u64, String), definition: &str, scope: &str, tree: u64) -> String {
    let mut h = DefaultHasher::new();
    (epoch, definition, scope, tree).hash(&mut h);
    format!("{seq}-{:016x}", h.finish())
}
async fn epoch() -> Result<(u64, String), ApiError> {
    aios_database::spatial::member_epoch::read_room_member_epoch_stamp()
        .await
        .map_err(failure)
}

impl Frame {
    async fn load(state: &AppState, requested: &Rooms) -> Result<Self, ApiError> {
        require_enabled()?;
        let scope = store::key(&state.identity);
        let snapshot = store::snapshot(&SUL_DB, &scope).await?;
        let epoch = epoch().await?;
        let av = rooms::rooms_availability();
        let model = av
            .model
            .ok_or_else(|| ApiError::conflict("当前没有可用的在册房间，请等待模型就绪"))?;
        let definition = model.input_version();
        let tree = state
            .direct_tree
            .get()
            .await
            .map_err(ApiError::from_domain)?;
        let version = version(
            snapshot.revision,
            &epoch,
            &definition,
            &scope,
            tree.lineage_epoch(),
        );
        let mut catalog = BTreeMap::new();
        let mut panels: BTreeMap<String, Rooms> = BTreeMap::new();
        for row in &model.map.rooms {
            let room = row.room.refno();
            let name = tree.name_of(room).unwrap_or_default();
            let site = site_access::site_of(&tree, room).ok().flatten();
            let loc = Location {
                refno: room.to_string(),
                room_num: row.room_num.clone(),
                room_code: room_code_of(&name, &row.room_num),
                name,
                site: site.map(|id| id.to_string()),
                site_name: site.and_then(|id| tree.name_of(id)).unwrap_or_default(),
            };
            if !row.panels.is_empty() {
                catalog.insert(loc.refno.clone(), loc);
                for p in &row.panels {
                    panels
                        .entry(p.refno().to_string())
                        .or_default()
                        .insert(room.to_string());
                }
            }
        }
        let valid = catalog.keys().cloned().collect();
        let all: Rooms = requested
            .iter()
            .chain(snapshot.values.keys())
            .cloned()
            .collect();
        let mut automatic: BTreeMap<String, Rooms> = BTreeMap::new();
        let mut strongest: BTreeMap<String, (String, Strength)> = BTreeMap::new();
        let keys = all
            .iter()
            .map(|s| parse_ref(s).map(|id| id.to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        for block in keys.chunks(512) {
            let records = block
                .iter()
                .map(|k| format!("pe:{k}"))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT <string>record::id(out) AS holder, <string>record::id(in) AS panel, overlap_fraction,inside_count,center_dist FROM array::flatten(([{records}])<-room_relate) WHERE out.deleted != true;"
            );
            let mut r = SUL_DB
                .query(sql)
                .await
                .map_err(failure)?
                .check()
                .map_err(failure)?;
            let hits: Vec<Raw> = r.take(0).map_err(failure)?;
            for hit in hits {
                let Some(dest) = panels.get(&hit.panel) else {
                    continue;
                };
                for target in dest {
                    if target == &hit.holder
                        || panels
                            .get(&hit.holder)
                            .is_some_and(|own| own.contains(target))
                    {
                        continue;
                    }
                    automatic
                        .entry(hit.holder.clone())
                        .or_default()
                        .insert(target.clone());
                    let score = Strength {
                        overlap_fraction: hit.overlap_fraction,
                        inside_count: hit.inside_count,
                        center_dist: hit.center_dist,
                    };
                    if strongest.get(&hit.holder).is_none_or(|(key, v)| {
                        score
                            .strongest_first(*v)
                            .then_with(|| target.cmp(key))
                            .is_lt()
                    }) {
                        strongest.insert(hit.holder.clone(), (target.clone(), score));
                    }
                }
            }
        }
        let primary = strongest.into_iter().map(|(k, (v, _))| (k, v)).collect();
        Ok(Self {
            scope,
            snapshot,
            epoch,
            definition,
            tree,
            catalog,
            valid,
            automatic,
            primary,
            version,
        })
    }
    fn resolve(&self, id: &str) -> Assignment {
        Assignment::resolve(
            id.into(),
            self.automatic.get(id).cloned().unwrap_or_default(),
            self.primary.get(id).cloned(),
            self.snapshot.values.get(id).cloned(),
            &self.valid,
        )
    }
    fn detail(&self, id: &str) -> Value {
        let a = self.resolve(id);
        let room_code = a
            .primary
            .as_ref()
            .and_then(|r| self.catalog.get(r))
            .and_then(|l| l.room_code.clone());
        let r = parse_ref(id).ok();
        let site = r.and_then(|v| site_access::site_of(&self.tree, v).ok().flatten());
        let mut out = json!(a);
        out["room_code"] = json!(room_code);
        out["site"] = json!(site.map(|s| s.to_string()));
        out["spec"] = json!(r.map(|v| self.tree.spec_value_of(v)));
        out["noun"] = json!(r.and_then(|v| self.tree.noun_of(v).ok()));
        out["name"] = json!(r.and_then(|v| self.tree.name_of(v)));
        out
    }
    async fn check(&self) -> Result<(), ApiError> {
        let new = store::snapshot(&SUL_DB, &self.scope).await?;
        let model = rooms::rooms_availability()
            .model
            .ok_or_else(|| ApiError::conflict("房间模型正在更新"))?;
        if version(
            new.revision,
            &epoch().await?,
            &model.input_version(),
            &self.scope,
            self.tree.lineage_epoch(),
        ) != self.version
        {
            return Err(ApiError::conflict("模型或人工归属发生变化，请刷新重试"));
        }
        Ok(())
    }
}

#[derive(Default, Deserialize)]
pub struct Read {
    #[serde(default)]
    refnos: Rooms,
    #[serde(default)]
    all_corrections: bool,
    #[serde(default)]
    descendants: bool,
    project: Option<String>,
    mdb: Option<String>,
    namespace: Option<String>,
    revision: Option<String>,
}
pub async fn resolve(
    State(state): State<AppState>,
    Json(input): Json<Read>,
) -> Result<Json<Value>, ApiError> {
    state.identity.validate(
        input.project.as_deref(),
        input.mdb.as_deref(),
        input.namespace.as_deref(),
    )?;
    let mut refs = ids(&input.refnos)?;
    let frame = Frame::load(&state, &refs).await?;
    if input.revision.as_ref().is_some_and(|v| v != &frame.version) {
        return Err(ApiError::conflict("房间归属版本已变化"));
    }
    if input.all_corrections {
        refs.extend(frame.snapshot.values.keys().cloned());
    }
    if input.descendants {
        let roots = refs.clone();
        for id in frame.snapshot.values.keys() {
            let owner = frame.tree.ancestors(parse_ref(id)?).map_err(failure)?;
            if owner.iter().any(|a| roots.contains(&a.refno().to_string())) {
                refs.insert(id.clone());
            }
        }
    }
    let rows = refs.iter().map(|id| frame.detail(id)).collect::<Vec<_>>();
    frame.check().await?;
    Ok(Json(
        json!({"revision":frame.version,"definition_version":frame.definition,"rooms":frame.catalog,"rows":rows}),
    ))
}

#[derive(Deserialize)]
pub struct Request {
    edit: Edit,
    batch: String,
    reason: String,
    revision: Option<String>,
    project: Option<String>,
    mdb: Option<String>,
    namespace: Option<String>,
}
#[derive(Clone, Copy, PartialEq)]
enum Step {
    Preview,
    Apply,
    Revert,
    Review,
}
async fn execute(
    state: AppState,
    headers: HeaderMap,
    mut input: Request,
    step: Step,
) -> Result<Json<Value>, ApiError> {
    require_enabled()?;
    let actor = site_access::verify(&headers, &state.identity)?;
    state.identity.validate(
        input.project.as_deref(),
        input.mdb.as_deref(),
        input.namespace.as_deref(),
    )?;
    input.reason = input.reason.trim().into();
    if input.reason.is_empty() || input.reason.chars().count() > 500 {
        return Err(ApiError::bad_request("请填写 1 至 500 字的修改原因"));
    }
    let edit = &mut input.edit;
    let need = match edit.action {
        Action::Reset | Action::Undo => Step::Revert,
        Action::Confirm => Step::Review,
        _ => Step::Apply,
    };
    if step != Step::Preview && need != step {
        return Err(ApiError::bad_request("操作与提交入口不匹配"));
    }
    edit.refnos = ids(&edit.refnos)?;
    for item in [&mut edit.from, &mut edit.to, &mut edit.primary] {
        if let Some(s) = item.as_mut() {
            *s = canonical(s)?;
        }
    }
    let scope = store::key(&state.identity);
    let original = if edit.action == Action::Undo {
        let b = edit
            .undo_batch
            .as_deref()
            .ok_or_else(|| ApiError::bad_request("未选择撤销批次"))?;
        let old = store::event(&SUL_DB, &scope, b)
            .await?
            .ok_or_else(|| ApiError::not_found("原批次不存在"))?;
        edit.refnos = old.edit.refnos.clone();
        Some(old)
    } else {
        None
    };
    if edit.refnos.len() > 20000 || edit.refnos.is_empty() {
        return Err(ApiError::bad_request("每批请选择 1 至 20000 个构件"));
    }
    if let Some(old) = store::event(&SUL_DB, &scope, &input.batch).await? {
        if step != Step::Preview
            && old.actor == actor
            && old.edit == *edit
            && old.reason == input.reason
            && input.revision.as_ref() == Some(&old.previous_revision)
        {
            return Ok(Json(
                json!({"committed":true,"replayed":true,"batch":old.batch,"revision":old.revision}),
            ));
        }
        return Err(ApiError::conflict("该批次号已经使用，请重新预览"));
    }
    let frame = Frame::load(&state, &edit.refnos).await?;
    if step != Step::Preview && input.revision.as_ref() != Some(&frame.version) {
        return Err(ApiError::conflict("预览已过期，请重新预览"));
    }
    let mut current = BTreeMap::new();
    for id in &edit.refnos {
        if let Some(b) = &original
            && frame.snapshot.latest.get(id) != Some(&b.batch)
        {
            return Err(ApiError::conflict(format!(
                "构件 {id} 已有后续变更，不能整批撤销"
            )));
        }
        let r = parse_ref(id)?;
        let noun = frame
            .tree
            .noun_of(r)
            .map_err(|_| ApiError::precondition(format!("构件 {id} 无法解析")))?;
        if aios_database::model_domain::generation_root::is_coarse_hierarchy_noun(&noun)
            || aios_database::spatial::query::is_negative_noun(&noun)
            || matches!(noun.as_str(), "BRAN" | "PIPE" | "GPWL" | "GPSET")
            || frame.valid.contains(id)
        {
            return Err(ApiError::precondition(format!(
                "{id} 为容器或非有效构件，请选择实际成员"
            )));
        }
        current.insert(id.clone(), frame.resolve(id));
    }
    let changes = plan(
        edit,
        &current,
        &frame.valid,
        &frame.primary,
        original.as_ref(),
        &input.batch,
    )
    .map_err(ApiError::precondition)?;
    let affected: Rooms = changes.iter().flat_map(Change::affected).collect();
    site_access::check_batch(
        &state,
        &headers,
        "room_assignment",
        affected.iter().cloned().collect(),
        vec![],
    )
    .await?;
    let mut sites = BTreeMap::new();
    for id in affected {
        let site = site_access::site_of(&frame.tree, parse_ref(&id)?)
            .map_err(failure)?
            .ok_or_else(|| ApiError::precondition("无法确认 SITE"))?;
        sites.insert(
            site.to_string(),
            frame.tree.name_of(site).unwrap_or_default(),
        );
    }
    frame.check().await?;
    if step == Step::Preview {
        return Ok(Json(
            json!({"batch":input.batch,"revision":frame.version,"changes":changes,"sites":sites,"rooms":frame.catalog}),
        ));
    }
    let new_version = version(
        frame.snapshot.revision + 1,
        &frame.epoch,
        &frame.definition,
        &scope,
        frame.tree.lineage_epoch(),
    );
    let log = History {
        edit: input.edit,
        reason: input.reason,
        actor,
        time: chrono::Utc::now().to_rfc3339(),
        batch: input.batch,
        changes,
        previous_revision: frame.version,
        revision: new_version,
    };
    store::commit(&SUL_DB, &scope, frame.snapshot, &log, frame.epoch.0).await?;
    Ok(Json(
        json!({"batch":log.batch,"revision":log.revision,"committed":true,"count":log.changes.len()}),
    ))
}
macro_rules! handler {
    ($name:ident,$step:ident) => {
        pub async fn $name(
            State(state): State<AppState>,
            headers: HeaderMap,
            Json(input): Json<Request>,
        ) -> Result<Json<Value>, ApiError> {
            execute(state, headers, input, Step::$step).await
        }
    };
}
handler!(preview, Preview);
handler!(apply, Apply);
handler!(revert, Revert);
handler!(review, Review);

#[derive(Deserialize)]
pub struct Page {
    start: Option<usize>,
    limit: Option<usize>,
    project: Option<String>,
    mdb: Option<String>,
    namespace: Option<String>,
}
pub async fn history(
    State(state): State<AppState>,
    Query(p): Query<Page>,
) -> Result<Json<Value>, ApiError> {
    require_enabled()?;
    state.identity.validate(
        p.project.as_deref(),
        p.mdb.as_deref(),
        p.namespace.as_deref(),
    )?;
    let start = p.start.unwrap_or(0);
    let limit = p.limit.unwrap_or(25).clamp(1, 100);
    let mut rows = store::history(&SUL_DB, &store::key(&state.identity), start, limit + 1).await?;
    let more = rows.len() > limit;
    rows.truncate(limit);
    Ok(Json(json!({"rows":rows,"more":more,"start":start})))
}

pub async fn revision(state: &AppState) -> Result<String, ApiError> {
    let scope = store::key(&state.identity);
    let snapshot = store::snapshot(&SUL_DB, &scope).await?;
    let model = rooms::rooms_availability()
        .model
        .ok_or_else(|| ApiError::conflict("房间模型正在更新"))?;
    let tree = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    Ok(version(
        snapshot.revision,
        &epoch().await?,
        &model.input_version(),
        &scope,
        tree.lineage_epoch(),
    ))
}

pub(crate) struct Overlay {
    frame: Option<Frame>,
    pub targets: BTreeMap<RefU64, Rooms>,
}
pub(crate) async fn overlay(state: &AppState) -> Result<Overlay, ApiError> {
    if !enabled() {
        return Ok(Overlay {
            frame: None,
            targets: Default::default(),
        });
    }
    let frame = Frame::load(state, &Rooms::new()).await?;
    let mut targets = BTreeMap::new();
    for id in frame.snapshot.values.keys() {
        targets.insert(parse_ref(id)?, frame.resolve(id).effective);
    }
    Ok(Overlay {
        frame: Some(frame),
        targets,
    })
}
impl Overlay {
    pub fn holders(&self) -> Rooms {
        self.targets.keys().map(|id| id.to_string()).collect()
    }
    pub async fn finish_tree(
        &self,
        tree: &mut aios_database::spatial::tree_view::TreeResponse,
    ) -> Result<(), ApiError> {
        let Some(f) = &self.frame else { return Ok(()) };
        f.check().await?;
        tree.tree_revision.push_str(&format!("@{}", f.version));
        Ok(())
    }
    pub async fn finish_counts(&self, reply: &mut rooms::RoomsResponse) -> Result<(), ApiError> {
        let Some(f) = &self.frame else { return Ok(()) };
        f.check().await?;
        if reply.definition_version.as_ref() != Some(&f.definition) {
            return Err(ApiError::conflict("统计期间房间清单已变化"));
        }
        for item in &mut reply.rooms {
            let Some(Some(count)) = &mut item.member_count else {
                continue;
            };
            for (id, targets) in &self.targets {
                let before = f
                    .automatic
                    .get(&id.to_string())
                    .is_some_and(|a| a.contains(&item.refno));
                let after = targets.contains(&item.refno);
                if before == after {
                    continue;
                }
                let adjust = |v: u64| if after { Some(v + 1) } else { v.checked_sub(1) };
                *count = adjust(*count)
                    .ok_or_else(|| ApiError::conflict("成员统计不一致，请复核归属"))?;
                if let (Some(by_db), Some(db)) = (
                    &mut item.member_counts_by_dbnum,
                    aios_e3d_record::refno_route::refno_dbnum(*id),
                ) {
                    let n = by_db.entry(db).or_default();
                    *n = adjust(*n).ok_or_else(|| ApiError::conflict("分库计数不一致"))?;
                    if *n == 0 {
                        by_db.remove(&db);
                    }
                }
            }
        }
        Ok(())
    }
    pub async fn finish_element(
        &self,
        id: RefU64,
        reply: &mut crate::room_membership_api::ElementRoomsReply,
    ) -> Result<(), ApiError> {
        let Some(f) = &self.frame else { return Ok(()) };
        let mut additions = Vec::new();
        let mut sources = Vec::new();
        for holder in self.targets.keys() {
            if *holder != id
                && !f
                    .tree
                    .ancestors(*holder)
                    .map_err(failure)?
                    .iter()
                    .any(|x| x.refno() == id)
            {
                continue;
            }
            let a = f.resolve(&holder.to_string());
            sources.push(f.detail(&holder.to_string()));
            for r in &a.effective {
                let loc = &f.catalog[r];
                additions.push((
                    (*holder != id, Some(r) != a.primary.as_ref(), r.clone()),
                    crate::room_membership_api::RoomMembership {
                        room: Some(r.clone()),
                        room_num: loc.room_num.clone(),
                        room_code: loc.room_code.clone(),
                        panel: String::new(),
                        inside_count: None,
                        center_dist: None,
                        relation: None,
                        overlap_fraction: None,
                        via_member: *holder != id,
                        holder: Some(holder.to_string()),
                        assignment_status: Some(
                            serde_json::to_value(a.status)
                                .unwrap()
                                .as_str()
                                .unwrap()
                                .to_owned(),
                        ),
                    },
                ));
            }
        }
        additions.sort_by_key(|(key, _)| key.clone());
        let mut seen = Rooms::new();
        reply.memberships = additions
            .into_iter()
            .map(|(_, v)| v)
            .chain(std::mem::take(&mut reply.memberships))
            .filter(|v| v.room.as_ref().is_none_or(|r| seen.insert(r.clone())))
            .collect();
        reply.assignment = Some(json!({"revision":f.version,"corrections":sources}));
        f.check().await
    }
}
