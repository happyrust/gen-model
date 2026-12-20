//! 代理通过独立路由提交条件写。旧后端不会把未知的条件字段忽略后继续写。
use super::{GetConfigSnapshot, PutConfigInput, Relay, RelayError, config};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagementGuard {
    pub protocol: u8,
    pub project_code: String,
    pub member: String,
    pub config_id: String,
    pub runtime_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagementRequest {
    pub guard: ManagementGuard,
    pub action: String,
    pub operation_id: Option<String>,
    pub input: Option<PutConfigInput>,
}

fn digest(value: Value) -> String {
    hex::encode(Sha256::digest(value.to_string().as_bytes()))
}

impl Relay {
    // 只散列公开配置、代次和文件元数据，避免将口令或其校验值带到客户端。
    async fn guard_locked(&self, snap: &GetConfigSnapshot) -> Option<ManagementGuard> {
        if snap.parse_error.is_some() || self.backend_project_code().is_empty() {
            return None;
        }
        let cfg = snap.config.as_ref();
        let path = &self.paths().config;
        let stamp = if cfg.is_some() {
            let metadata = std::fs::metadata(path).ok()?;
            Some((metadata.len(), metadata.modified().ok()?))
        } else {
            None
        };
        let intent = config::load_state(&self.paths().state);
        let running = self.core.runtime.lock().await;
        let active = running
            .as_ref()
            .map(|r| super::RelayConfigView::from(r.config.as_ref()));
        if let Some(c) = &active
            && !cfg.is_some_and(|s| s.group_id == c.group_id && s.project_code == c.project_code)
        {
            return None;
        }
        Some(ManagementGuard {
            protocol: 1,
            project_code: self.backend_project_code().to_owned(),
            member: digest(json!([self.backend_project_code(), self.paths().root])),
            config_id: digest(json!([cfg, stamp])),
            runtime_id: digest(json!([
                intent,
                active,
                running.as_ref().map(|r| r.activated_at)
            ])),
        })
    }

    pub async fn management_snapshot(&self) -> (GetConfigSnapshot, Option<ManagementGuard>) {
        let _guard = self.lock_lifecycle().await;
        let snap = self.get_config().await;
        let guard = self.guard_locked(&snap).await;
        (snap, guard)
    }

    pub async fn manage(&self, request: ManagementRequest) -> Result<Value, RelayError> {
        let _guard = self.lock_lifecycle().await;
        let snap = self.get_config().await;
        if self.guard_locked(&snap).await.as_ref() != Some(&request.guard) {
            return Err(RelayError::StaleManagement);
        }
        let mut lease = self.core.management_lease.lock().await;
        let now = std::time::Instant::now();
        if lease.as_ref().is_some_and(|(_, until)| now >= *until) {
            *lease = None;
        }
        let op = request.operation_id.as_deref();
        if op.is_some_and(|id| id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Err(RelayError::PreconditionRequired);
        }
        if lease
            .as_ref()
            .is_some_and(|(owner, _)| Some(owner.as_str()) != op)
        {
            return Err(RelayError::StaleManagement);
        }
        if request.action == "reserve" || request.action == "release" {
            let id = op.ok_or(RelayError::PreconditionRequired)?;
            *lease = (request.action == "reserve")
                .then(|| (id.to_owned(), now + std::time::Duration::from_secs(300)));
            return Ok(json!({"reserved":lease.is_some(), "write_guard": request.guard}));
        }
        if op.is_some() && lease.is_none() {
            return Err(RelayError::StaleManagement);
        }
        let mut receipt = match (request.action.as_str(), request.input) {
            ("config", Some(input)) if !input.check_only => {
                if snap.config.as_ref().is_some_and(|c| {
                    c.group_id != input.group_id || c.project_code != input.project_code
                }) {
                    return Err(RelayError::StaleManagement);
                }
                json!(self.save_checked(input).await?)
            }
            ("activate", None) => json!(self.activate_checked().await?),
            ("stop", None) => json!(self.stop_checked().await?),
            ("delete-config", None) => json!(self.delete_checked().await?),
            ("check", None) => json!({"verified": true}),
            _ => return Err(RelayError::PreconditionRequired),
        };
        if let Some((_, until)) = &mut *lease {
            *until = std::time::Instant::now() + std::time::Duration::from_secs(300);
        }
        receipt["write_guard"] = json!(self.guard_locked(&self.get_config().await).await);
        Ok(receipt)
    }
}
