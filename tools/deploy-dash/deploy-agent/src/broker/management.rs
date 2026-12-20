//! 组账号只允许有条件的写入。所属工程、进程意图和账号版本在 broker 锁内复核。
use super::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Receipt {
    id: String,
    plan: String,
    revision: u64,
    created: bool,
    removed: bool,
    reloaded: bool,
    #[serde(default)]
    started: bool,
    #[serde(default)]
    pending: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    operation_id: String,
    group_id: String,
    project_code: String,
    kind: String,
    port: u16,
    expected: Value,
    phase: String,
    password: Option<String>,
    #[serde(default)]
    ensure_running: bool,
}

pub(super) fn required() -> Response {
    err(
        428,
        "collab.precondition_required",
        "请从新版协同组页面核对中继及账号归属",
    )
}

fn conflict(message: &str) -> Fail {
    Fail::new(409, "collab.broker_conflict", message)
}

fn hash(value: Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

pub(super) fn guard(root: &Path, state: &FileState) -> Value {
    json!({"protocol":1, "version":hash(json!([root,state.revision,state.port,state.bind,state.desired,
        state.accounts,state.started_ticks,state.pid,process_is_ours(state)]))})
}

fn verify(root: &Path, state: &FileState, req: &Change, legacy: bool) -> Result<(), Fail> {
    check_group_id(&req.group_id)?;
    check_port(req.port)?;
    if req.project_code.trim().is_empty()
        || req.project_code.len() > 128
        || !matches!(
            req.kind.as_str(),
            "create" | "edit" | "add" | "rotate" | "dissolve"
        )
    {
        return Err(conflict("无效的账号变更计划"));
    }
    if req.expected != guard(root, state) {
        return Err(conflict("中继状态已变化，请刷新核对"));
    }
    let account = state
        .accounts
        .iter()
        .find(|a| same_group(&a.group_id, &req.group_id));
    if req.kind == "create" {
        if account.is_some() {
            return Err(conflict("该组账号已存在，不能覆盖"));
        }
    } else {
        let account = account.ok_or_else(|| conflict("该账号未在当前中继托管，请核对独立中继"))?;
        if account.group_id != req.group_id
            || account.username != username_for(&req.group_id)
            || !(state.owners.get(&req.group_id) == Some(&req.project_code) || legacy)
        {
            return Err(conflict("账号所属工程无法确认，已保留原账号"));
        }
    }
    if !state.accounts.is_empty() && state.port != req.port {
        return Err(conflict("中继端口与组定义不一致"));
    }
    if req.kind != "dissolve" && !state.accounts.is_empty() && state.desired != "running" {
        return Err(conflict("中继已手动停止，请先确认并启动中继，再重试下发"));
    }
    require_installed(root)?;
    if !process_is_ours(state) && port_taken(req.port).is_some() {
        return Err(conflict("端口由其他进程占用，不能操作独立中继"));
    }
    Ok(())
}

fn persist(root: &Path, state: &FileState) -> Result<(), Fail> {
    save(root, state).map_err(|e| Fail::new(500, "internal", e))
}

fn change(
    root: &Path,
    req: Change,
    sites: &[std::sync::Arc<crate::server::Site>],
) -> Result<Value, Fail> {
    let _lock = lock();
    if is_quiesced(root) {
        return Err(Fail::new(
            409,
            proto::error_code::BUSY,
            "升级期间不能改动中继",
        ));
    }
    let mut state = load_for_mutate(root)?;
    if !matches!(req.phase.as_str(), "verify" | "apply") {
        return Err(conflict("无效的操作阶段"));
    }
    let plan = hash(json!([
        req.group_id,
        req.project_code,
        req.kind,
        req.port,
        req.expected,
        req.ensure_running
    ]));
    let receipt = |r: &Receipt, state: &FileState| {
        json!({
            "verified":true, "username":username_for(&req.group_id), "created":r.created, "removed":r.removed,
            "reloaded":r.reloaded, "started":r.started, "running":process_is_ours(state),"desired":state.desired,"port":state.port,
            "write_guard":guard(root,state)
        })
    };
    let mut r = if let Some(last) = &state.last_change
        && last.id == req.operation_id
    {
        if last.plan != plan || last.revision != state.revision || state.port != req.port {
            return Err(conflict("账号或中继已被另一项操作更改"));
        }
        if !last.pending || req.phase == "verify" {
            return Ok(receipt(last, &state));
        }
        last.clone()
    } else {
        let legacy = !state.owners.contains_key(&req.group_id)
            && state.accounts.iter().any(|a| a.group_id == req.group_id)
            && process_is_ours(&state)
            && sites
                .iter()
                .filter_map(|s| crate::collab::local_broker_owner(s, &req.group_id, req.port))
                .collect::<Vec<_>>()
                == [req.project_code.clone()];
        verify(root, &state, &req, legacy)?;
        if legacy {
            // 在成员组文件被解散前保存核实过的本机归属，不更改账号或口令。
            state
                .owners
                .insert(req.group_id.clone(), req.project_code.clone());
            persist(root, &state)?;
        }
        if req.phase == "verify" {
            return Ok(json!({"verified":true}));
        }
        let remove = req.kind == "dissolve";
        let username = username_for(&req.group_id);
        let revision = state
            .revision
            .checked_add(1)
            .ok_or_else(|| conflict("账号版本已到上限"))?;
        if remove {
            delete_passwd_user(root, &username).map_err(|e| Fail::new(500, "internal", e))?;
            state.accounts.retain(|a| a.group_id != req.group_id);
            state.owners.remove(&req.group_id);
            if state.accounts.is_empty() {
                state.desired = "stopped".into();
            }
        } else {
            let pw = req.password.as_deref().unwrap_or("");
            if pw.chars().count() < 16 || pw.chars().any(char::is_control) {
                return Err(Fail::new(
                    400,
                    "bad_request",
                    "口令至少 16 个字符且不可含控制字符",
                ));
            }
            write_passwd(root, &username, pw)
                .map_err(|e| Fail::new(500, "internal", scrub(e, pw)))?;
            if req.kind == "create" {
                state.accounts.push(proto::BrokerAccount {
                    username,
                    group_id: req.group_id.clone(),
                    created_at: timefmt::now_iso(),
                });
            }
            state
                .owners
                .insert(req.group_id.clone(), req.project_code.clone());
            state.port = req.port;
            if req.ensure_running {
                state.desired = "running".into();
            }
        }
        let r = Receipt {
            id: req.operation_id.clone(),
            plan,
            revision,
            created: req.kind == "create",
            removed: remove,
            reloaded: false,
            started: false,
            pending: true,
        };
        // 账号和归属同回执落盘。重试只补写 ACL、重新加载，不再改口令。
        state.revision = revision;
        state.last_change = Some(r.clone());
        persist(root, &state)?;
        r
    };
    let mut apply = || -> Result<(), String> {
        atomic_write(&acl_path(root), render_acl(&state.accounts).as_bytes())?;
        if state.accounts.is_empty() {
            if process_is_ours(&state) {
                let dying = state.pid;
                if !stop_process(&mut state) {
                    return Err("最后一个账号已删除，原进程未能停止".into());
                }
                wait_until_free(state.port, dying);
            }
            if port_taken(state.port).is_some() {
                return Err("账号已清理，但端口仍被占用".into());
            }
        } else if process_is_ours(&state) {
            r.reloaded = reload(root, &mut state)?;
        } else if state.desired == "running" && (req.ensure_running || r.removed) {
            start_process(root, &mut state)?;
            r.started = true;
        }
        if req.ensure_running && !r.removed && !process_is_ours(&state) {
            return Err("未确认中继正在运行".into());
        }
        Ok(())
    };
    if let Err(message) = apply() {
        state.last_error = Some(message);
        persist(root, &state)?;
        return Err(Fail::new(
            500,
            "internal",
            "账号已写入，中继加载未完成。请检查服务后重试原操作。",
        ));
    }
    state.last_error = None;
    r.pending = false;
    state.last_change = Some(r.clone());
    persist(root, &state)?;
    Ok(receipt(&r, &state))
}

#[cfg(test)]
pub(super) fn test_change(root: &Path, group: &str, password: Option<&str>) -> Result<(), Fail> {
    let state = load_for_status(root);
    let req = Change {
        operation_id: "1".repeat(32),
        group_id: group.into(),
        project_code: "qa".into(),
        kind: if password.is_some() {
            "create"
        } else {
            "dissolve"
        }
        .into(),
        port: state.port,
        expected: guard(root, &state),
        phase: "apply".into(),
        password: password.map(String::from),
        ensure_running: false,
    };
    change(root, req, &[]).map(|_| ())
}

pub(super) async fn handle(sh: &std::sync::Arc<Shared>, req: &Request, root: &Path) -> Response {
    let Ok(change_req) = serde_json::from_slice::<Change>(&req.body) else {
        return required();
    };
    if change_req.operation_id.len() != 32
        || !change_req
            .operation_id
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
        || change_req.expected["protocol"] != 1
    {
        return required();
    }
    let root = root.to_owned();
    let mut sites = sh.other_sites();
    sites.push(sh.default_site().clone());
    let result = tokio::task::spawn_blocking(move || change(&root, change_req, &sites)).await;
    let resp = match result {
        Ok(Ok(v)) => json_ok(&v),
        Ok(Err(f)) => err(f.status, f.code, f.message),
        Err(_) => err(500, "internal", "操作中继账号失败，请核对账号后重试"),
    };
    sh.audit(
        req,
        "broker.management",
        json!({}),
        None,
        None,
        if resp.status == 200 { "ok" } else { "rejected" },
    );
    resp
}
