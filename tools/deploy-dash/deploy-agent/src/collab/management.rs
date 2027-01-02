//! 站点写入协议。每次请求都在站点提交锁下重新读取组文件和 Relay 的条件。
//! 预留只记摘要和步骤。成员口令和共享密钥只随 config 步骤发送。
use super::*;
use serde::Deserialize;
use sha2::{Digest, Sha256};

const LEASE_SECONDS: u64 = 300;

pub(super) fn required() -> Response {
    err(
        428,
        "collab.precondition_required",
        "此操作需要新版代理和协同后端，请刷新后重试",
    )
}
fn conflict() -> Response {
    err(
        409,
        "collab.conflict",
        "站点、组版本、配置或操作已变化，请刷新核对已完成的步骤",
    )
}
fn persist_error() -> Response {
    err(
        500,
        "collab.receipt",
        "无法读写操作回执，请检查站点运行目录并刷新",
    )
}
fn digest(v: &Value) -> String {
    format!("{:x}", Sha256::digest(v.to_string().as_bytes()))
}
pub(super) fn new_id() -> Result<String, Response> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|_| persist_error())?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}
pub(super) fn mock_guard(site: &Site, state: &MockState) -> Value {
    json!({
        "protocol":1, "project_code":project_pair(site).0,
        "member":digest(&json!(site.root())),
        "config_id":digest(&json!(state.config)),
        "runtime_id":digest(&json!([state.running_generation, state.intent, state.intent_at])),
    })
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Plan {
    site: String,
    project_code: String,
    group_id: String,
    location: String,
    kind: String,
    actions: Vec<String>,
    expected: Value,
    target: Option<proto::CollabGroup>,
    confirm: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestBody {
    operation_id: String,
    phase: String,
    plan: Option<Plan>,
    action: Option<String>,
    input: Option<Value>,
}

#[derive(Serialize, Deserialize, Default)]
struct Receipt {
    operation_id: String,
    expires: u64,
    plan_id: String,
    current: String,
    completed: Vec<String>,
}

struct Snapshot {
    group: Option<proto::CollabGroup>,
    config: Value,
    guard: Value,
}
impl Snapshot {
    fn id(&self) -> String {
        digest(&json!({"group":self.group, "write_guard":self.guard}))
    }
}

fn group_at(path: &Path) -> Result<Option<proto::CollabGroup>, Response> {
    match read_group(path).map_err(|_| persist_error())? {
        ReadGroup::Missing => Ok(None),
        ReadGroup::Parsed(group) => {
            validate_group(&group).map_err(|_| conflict())?;
            Ok(Some(group))
        }
        ReadGroup::Broken(_) => Err(conflict()),
    }
}
fn read_receipt(path: &Path) -> Result<Receipt, Response> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| persist_error()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Receipt::default()),
        Err(_) => Err(persist_error()),
    }
}
fn save_receipt(path: &Path, receipt: &Receipt) -> Result<(), Response> {
    let bytes = serde_json::to_vec(receipt).map_err(|_| persist_error())?;
    write_atomic(path, &bytes).map_err(|_| persist_error())
}
fn group_matches(g: &proto::CollabGroup, plan: &Plan) -> bool {
    g.project_code == plan.project_code && g.group_id == plan.group_id
}
fn member<'a>(g: &'a proto::CollabGroup, plan: &Plan) -> Option<&'a proto::CollabGroupMember> {
    g.members
        .iter()
        .find(|m| m.site == plan.site && m.location == plan.location)
}
fn matches_config(group: &proto::CollabGroup, plan: &Plan, c: &Value) -> bool {
    let Some(m) = member(group, plan) else {
        return false;
    };
    let mut dbs = m.location_dbs.clone();
    dbs.sort_unstable();
    let Ok(mut actual) = serde_json::from_value::<Vec<u32>>(c["location_dbs"].clone()) else {
        return false;
    };
    actual.sort_unstable();
    c["group_id"] == plan.group_id
        && c["project_code"] == plan.project_code
        && c["location"] == plan.location
        && dbs == actual
        && c["broker"]["host"] == m.broker_host
        && c["broker"]["port"] == group.broker.port
        && c["broker"]["username"] == group.broker.username
        && c["advertise_base"] == m.advertise_base
}

fn validate_plan(plan: &Plan, snap: &Snapshot) -> Result<(), Response> {
    let current = snap.group.as_ref();
    if !proto::is_ident(&plan.group_id)
        || !proto::is_ident(&plan.location)
        || current.is_some_and(|g| !group_matches(g, plan))
        || (!snap.config.is_null()
            && (snap.config["group_id"] != plan.group_id
                || snap.config["project_code"] != plan.project_code))
    {
        return Err(conflict());
    }
    if let Some(g) = &plan.target {
        validate_group(g).map_err(|msg| err(400, "bad_request", msg))?;
        if !group_matches(g, plan) {
            return Err(conflict());
        }
    }
    let actions = plan.actions.iter().map(String::as_str).collect::<Vec<_>>();
    let delete = actions == ["stop", "delete-config", "delete-group"];
    let prior = current.and_then(|g| {
        g.members.iter().find(|m| {
            m.location == snap.config["location"].as_str().unwrap_or("") && m.site == plan.site
        })
    });
    if current.is_some() && prior.is_none() {
        return Err(conflict());
    }
    if let Some(m) = prior
        && m.location != plan.location
        && plan.kind != "edit"
    {
        return Err(conflict());
    }
    let ok = match plan.kind.as_str() {
        "dissolve" => {
            current.is_some()
                && delete
                && plan.target.is_none()
                && plan.confirm.as_deref() == Some(plan.group_id.as_str())
        }
        "remove" => {
            let old = current.ok_or_else(conflict)?;
            let next = plan.target.as_ref().ok_or_else(conflict)?;
            if old.members.len() < 2 {
                return Err(err(
                    409,
                    "collab.last_member",
                    "最后一名成员须输入组标识后解散",
                ));
            }
            next.members.len() + 1 == old.members.len()
                && next.rev > old.rev
                && next.broker == old.broker
                && next.members.iter().all(|m| old.members.contains(m))
                && if delete {
                    member(next, plan).is_none()
                } else {
                    actions == ["group"] && member(next, plan).is_some()
                }
        }
        "rotate" | "start" | "stop" => {
            let g = current.ok_or_else(conflict)?;
            plan.target.as_ref() == Some(g)
                && matches_config(g, plan, &snap.config)
                && match plan.kind.as_str() {
                    "rotate" => actions == ["config", "activate"],
                    "start" => actions == ["activate"] || actions.is_empty(),
                    _ => actions == ["stop"] || actions.is_empty(),
                }
        }
        "cover" => {
            let g = plan.target.as_ref().ok_or_else(conflict)?;
            current.is_some_and(|old| old.rev <= g.rev)
                && matches_config(g, plan, &snap.config)
                && (actions == ["group"] || actions.is_empty())
        }
        "create" | "add" | "edit" => {
            let g = plan.target.as_ref().ok_or_else(conflict)?;
            let creating = current.is_none() && snap.config.is_null();
            let valid_members = current.is_none_or(|old| {
                old.members.iter().all(|m| {
                    g.members
                        .iter()
                        .any(|n| m.server == n.server && m.site == n.site)
                })
            });
            let valid_kind = match plan.kind.as_str() {
                "create" => creating,
                "add" => creating || current.is_some(),
                _ => current.is_some(),
            };
            valid_kind
                && valid_members
                && member(g, plan).is_some()
                && g.rev > current.map_or(0, |c| c.rev)
                && (actions == ["config", "group", "activate"]
                    || (actions == ["group"] && matches_config(g, plan, &snap.config)))
        }
        _ => false,
    };
    if ok { Ok(()) } else { Err(conflict()) }
}

async fn backend(
    site: &Site,
    label: &str,
    req: &Request,
    id: &str,
    action: &str,
    guard: &Value,
    input: &Value,
) -> Result<Value, Response> {
    if site.mock {
        let mut st = site.collab_mock.lock().unwrap_or_else(|e| e.into_inner());
        if action == "get" {
            return Ok(mock_config(site, &st));
        }
        if &mock_guard(site, &st) != guard {
            return Err(conflict());
        }
        let mut v = match action {
            "config" => mock_put_config(site, &mut st, Some(input))?,
            "activate" => mock_activate(&mut st)?,
            "stop" => mock_stop(&mut st),
            "delete-config" => mock_delete_config(&mut st)?,
            "reserve" | "release" => json!({"reserved":action=="reserve"}),
            "check" => json!({"verified":true}),
            _ => return Err(required()),
        };
        v["write_guard"] = mock_guard(site, &st);
        return Ok(v);
    }
    let get = action == "get";
    let fwd = Fwd {
        method: if get { "GET" } else { "POST" },
        path: if get {
            "/api/v1/collab/config".into()
        } else {
            "/api/v1/collab/management".into()
        },
        timeout: Duration::from_secs(if action == "activate" { 120 } else { 30 }),
        audit: None,
        busy: true,
        pass_query: false,
    };
    let body = if get {
        String::new()
    } else {
        json!({"action":action, "operation_id":id, "guard":guard, "input":input}).to_string()
    };
    let resp = real_call(site, label, &fwd, req, &body).await;
    if resp.status != 200 {
        return Err(resp);
    }
    let val: Value = serde_json::from_slice(&resp.body).map_err(|_| required())?;
    let data = val["data"].clone();
    if data["write_guard"]["protocol"] != 1 {
        return Err(required());
    }
    Ok(data)
}

pub(super) async fn handle(
    sh: &Arc<Shared>,
    site: &Arc<Site>,
    req: &Request,
    label: &str,
) -> Response {
    let result = run(site, req, label).await.unwrap_or_else(|r| r);
    sh.audit(
        req,
        "collab.management",
        json!({}),
        None,
        None,
        &result_code(&result),
    );
    result
}

async fn run(site: &Arc<Site>, req: &Request, label: &str) -> Result<Response, Response> {
    let raw: Value = serde_json::from_str(&body_text(req)?).map_err(|_| required())?;
    if has_secret_key(&raw["plan"]) {
        return Err(err(400, "bad_request", "计划和组定义不能包含密钥"));
    }
    let body: RequestBody = serde_json::from_value(raw).map_err(|_| required())?;
    let id = &body.operation_id;
    if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(required());
    }
    let _submit = site.submit.lock().await;
    let path = site_paths::collab_json(site.root());
    let journal = path.with_file_name("collab-operation.json");
    let mut receipt = read_receipt(&journal)?;
    let now = unix_now();
    let same = &receipt.operation_id == id;
    if matches!(body.phase.as_str(), "release" | "receipt") {
        if !same {
            return Err(conflict());
        }
        if body.phase == "release" {
            if receipt.expires > 0 {
                let cfg = backend(site, label, req, id, "get", &Value::Null, &Value::Null).await?;
                let data = backend(
                    site,
                    label,
                    req,
                    id,
                    "release",
                    &cfg["write_guard"],
                    &Value::Null,
                )
                .await?;
                if data["reserved"] != false {
                    return Err(conflict());
                }
            }
            receipt.expires = 0;
            save_receipt(&journal, &receipt)?;
        }
        return Ok(envelope(
            label,
            &json!({"completed":receipt.completed,"reserved":receipt.expires > now}),
        ));
    }
    if site.read_only {
        return Err(err(409, "read_only", "站点为只读，不能更改协同组"));
    }
    if let Some(job) = site.active_job_id() {
        return Err(busy(job));
    }
    let plan = body.plan.ok_or_else(required)?;
    let plan_id = digest(&json!(plan));
    if site_and_project_mismatch(site, label, &plan)
        || (same && receipt.plan_id != plan_id)
        || (!same && receipt.expires > now)
    {
        return Err(conflict());
    }
    let cfg = backend(site, label, req, id, "get", &Value::Null, &Value::Null).await?;
    if cfg["backend_project_code"] != plan.project_code
        || cfg["write_guard"]["project_code"] != plan.project_code
        || cfg.get("parse_error").is_some_and(|v| !v.is_null())
    {
        return Err(conflict());
    }
    let mut snap = Snapshot {
        group: group_at(&path)?,
        config: cfg["config"].clone(),
        guard: cfg["write_guard"].clone(),
    };
    let current = snap.id();
    if same && receipt.current != current {
        return Err(conflict());
    }
    if body.phase == "prepare" {
        if !same {
            if digest(&plan.expected) != current {
                return Err(conflict());
            }
            validate_plan(&plan, &snap)?;
            receipt = Receipt {
                operation_id: id.clone(),
                plan_id,
                current,
                ..Default::default()
            };
        }
        let data = backend(site, label, req, id, "reserve", &snap.guard, &Value::Null).await?;
        if data["reserved"] != true {
            return Err(required());
        }
        receipt.expires = unix_now() + LEASE_SECONDS;
        if let Err(e) = save_receipt(&journal, &receipt) {
            let _ = backend(site, label, req, id, "release", &snap.guard, &Value::Null).await;
            return Err(e);
        }
        return Ok(envelope(
            label,
            &json!({"prepared":true, "completed":receipt.completed, "generation":snap.config["generation"]}),
        ));
    }
    if !same || now >= receipt.expires {
        return Err(conflict());
    }
    if body.phase == "verify" {
        backend(site, label, req, id, "check", &snap.guard, &Value::Null).await?;
        return Ok(envelope(label, &json!({"verified":true})));
    }
    if body.phase != "apply" {
        return Err(required());
    }
    let action = body.action.as_deref().ok_or_else(required)?;
    let input = body.input.unwrap_or(Value::Null);
    if receipt.completed.iter().any(|a| a == action) {
        return Ok(envelope(
            label,
            &json!({"replayed":true,"completed":receipt.completed,"config":snap.config}),
        ));
    }
    if plan
        .actions
        .get(receipt.completed.len())
        .map(String::as_str)
        != Some(action)
    {
        return Err(conflict());
    }
    let mut result = match action {
        "group" | "delete-group" => {
            backend(site, label, req, id, "check", &snap.guard, &Value::Null).await?;
            if group_at(&path)? != snap.group {
                return Err(conflict());
            }
            if action == "group" {
                let next = plan.target.as_ref().ok_or_else(conflict)?;
                if !matches_config(next, &plan, &snap.config) {
                    return Err(conflict());
                }
                write_group(&path, next, snap.group.as_ref().map(|g| g.rev)).map_err(
                    |e| match e {
                        WriteErr::Conflict { message, .. } => err(409, "collab.conflict", message),
                        WriteErr::ErrWrite(msg) => err(500, "internal", msg),
                    },
                )?;
                snap.group = Some(next.clone());
                json!({"group":next})
            } else {
                if !snap.config.is_null()
                    || !snap.group.as_ref().is_some_and(|g| group_matches(g, &plan))
                {
                    return Err(conflict());
                }
                let _g = group_lock();
                if group_at(&path)? != snap.group {
                    return Err(conflict());
                }
                std::fs::remove_file(&path).map_err(|_| persist_error())?;
                snap.group = None;
                json!({"removed":true})
            }
        }
        "config" | "activate" | "stop" | "delete-config" => {
            if action == "config" {
                let g = plan.target.as_ref().ok_or_else(conflict)?;
                if !matches_config(g, &plan, &input) || input["check_only"] == true {
                    return Err(conflict());
                }
            } else if !input.is_null() {
                return Err(conflict());
            }
            let data = backend(site, label, req, id, action, &snap.guard, &input).await?;
            snap.guard = data["write_guard"].clone();
            data
        }
        _ => return Err(required()),
    };
    receipt.current = snap.id();
    receipt.completed.push(action.to_owned());
    receipt.expires = unix_now() + LEASE_SECONDS;
    save_receipt(&journal, &receipt)?;
    result["completed"] = json!(receipt.completed);
    Ok(envelope(label, &result))
}

fn site_and_project_mismatch(site: &Site, label: &str, plan: &Plan) -> bool {
    label.is_empty() || plan.site != label || project_pair(site).0 != plan.project_code
}
