//! One paired data-service session per confirmed init. Nothing here is serialized into a job.
use crate::{
    http::{Request, Response},
    server::{Site, err, json, send_backend_json, send_local_json},
};
use deploy_dash_proto::{JobKindName, JobRequest, SvcName, SvcState};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(8);

#[derive(Clone, PartialEq, Eq)]
struct Target {
    model: (u16, u32),
    data: (u16, u32),
    project: String,
    mdb: String,
}

impl Target {
    fn current(site: &Site) -> Option<Self> {
        let stack = site.stack()?;
        let service = |name| {
            stack
                .services
                .iter()
                .find(|s| {
                    s.svc == name
                        && s.enabled
                        && s.ours
                        && s.state == SvcState::Ok
                        && s.port > 0
                        && s.pid > 0
                })
                .map(|s| (s.port, s.pid))
        };
        let model = service(SvcName::Backend)?;
        let data = service(SvcName::RsServer)?;
        let project = stack.project.as_ref()?;
        let name = if project.name.trim().is_empty() {
            project.dir.trim()
        } else {
            project.name.trim()
        };
        let mdb = project.mdb.trim().trim_start_matches('/');
        if model.0 == data.0 || name.is_empty() || mdb.is_empty() {
            return None;
        }
        Some(Self {
            model,
            data,
            project: name.to_owned(),
            mdb: mdb.to_owned(),
        })
    }

    fn matches(&self, site: &Site) -> bool {
        Self::current(site).as_ref() == Some(self)
    }
}

#[derive(Default)]
pub(crate) struct Pairings(Mutex<HashMap<String, Pending>>);

pub(crate) struct Pending {
    target: Target,
    code: String,
    secret: String,
    request: [u8; 32],
    deadline: Instant,
}

fn binding(req: &Request, job: &JobRequest) -> Option<[u8; 32]> {
    if job.kind != JobKindName::Init
        || !job.confirm
        || !job
            .args
            .dbnums
            .as_ref()
            .is_some_and(|ns| (1..=2000).contains(&ns.len()))
    {
        return None;
    }
    let mut h = Sha256::new();
    h.update(req.header("authorization")?.as_bytes());
    h.update([0]);
    h.update(req.peer.ip().to_string().as_bytes());
    h.update([0]);
    h.update(serde_json::to_vec(&job.args).ok()?);
    Some(h.finalize().into())
}

fn invalid() -> Response {
    err(
        409,
        "model_pair.invalid",
        "配对已失效，或站点、账号、选库已变化。请重新配对。",
    )
}

pub(crate) async fn begin(site: &Site, req: &Request) -> Response {
    if site.read_only || !site.supports_local_init || site.mock {
        return err(501, "model_pair.unsupported", "当前站点不支持模型写入配对");
    }
    let Some(request) = serde_json::from_slice::<JobRequest>(&req.body)
        .ok()
        .and_then(|job| binding(req, &job))
    else {
        return err(400, "model_pair.request", "请确认本次生成范围");
    };
    let Some(target) = Target::current(site) else {
        return err(
            409,
            "model_pair.state",
            "请先确认本站的模型服务和数据服务均由当前部署启动且运行正常",
        );
    };
    let now = Instant::now();
    let Ok((200, body)) =
        send_backend_json("POST", target.data.0, "/auth/pair/begin", "{}", WAIT).await
    else {
        return err(
            503,
            "model_pair.unavailable",
            "本站未启用普华写入授权或数据服务不可用。请核对受信代理和两端密钥配置。",
        );
    };
    let Ok(pair) = serde_json::from_str::<Value>(&body) else {
        return invalid();
    };
    let Some(code) = pair["code"]
        .as_str()
        .filter(|s| s.len() == 12 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
    else {
        return invalid();
    };
    let Some(secret) = pair["secret"].as_str().filter(|s| valid_bearer(s)) else {
        return invalid();
    };
    if !target.matches(site)
        || pair["project"].as_str() != Some(target.project.as_str())
        || !pair["mdb"]
            .as_str()
            .is_some_and(|v| v.trim_start_matches('/').eq_ignore_ascii_case(&target.mdb))
        || !pair["namespace"]
            .as_str()
            .is_some_and(|v| !v.trim().is_empty())
    {
        return invalid();
    }
    let mut bytes = [0; 32];
    if getrandom::getrandom(&mut bytes).is_err() {
        return invalid();
    }
    let handle = bytes.iter().map(|v| format!("{v:02x}")).collect::<String>();
    let Ok(mut pairs) = site.model_pairs.0.lock() else {
        return invalid();
    };
    pairs.retain(|_, p| p.deadline > Instant::now());
    if pairs.len() >= 64 {
        return err(429, "model_pair.busy", "未完成的配对过多，请稍后重试");
    }
    let reply = json!({"code":code, "approval":handle, "project":target.project, "mdb":target.mdb});
    pairs.insert(
        handle,
        Pending {
            target,
            code: code.to_owned(),
            secret: secret.to_owned(),
            request,
            deadline: now + Duration::from_secs(180),
        },
    );
    json(200, &reply).with_header("Cache-Control", "no-store")
}

pub(crate) fn take(
    site: &Site,
    req: &Request,
    job: &JobRequest,
    local_init: bool,
) -> Result<Option<Pending>, Response> {
    let mut headers = req
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("x-plant-pair"));
    let Some((_, key)) = headers.next() else {
        return Ok(None);
    };
    if headers.next().is_some() || !local_init || site.mock || key.len() != 64 {
        return Err(invalid());
    }
    let mut pairs = site.model_pairs.0.lock().map_err(|_| invalid())?;
    let pair = pairs.get(key).ok_or_else(invalid)?;
    if pair.deadline <= Instant::now()
        || Some(pair.request) != binding(req, job)
        || !pair.target.matches(site)
    {
        return Err(invalid());
    }
    Ok(pairs.remove(key))
}

pub(crate) fn valid_bearer(value: &str) -> bool {
    (32..=4096).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(crate) fn rejection(st: u16) -> String {
    let reason = match st {
        401 => "写入需要有效的普华登录授权。请登录后重新配对并确认未完成库。",
        403 => "当前账号无此范围的 SITE 写入权限，请核对团队和设计库。",
        409 => "授权工程或服务已变化，请重新核对站点和选库。",
        _ => "权限服务不可用，请检查数据服务和授权配置。",
    };
    format!("{reason}（HTTP {st}）")
}

pub(crate) struct Session {
    target: Target,
    access: String,
}

impl Session {
    pub(crate) async fn claim(site: &Site, pair: Option<Pending>) -> Result<Option<Self>, String> {
        let Some(pair) = pair else { return Ok(None) };
        if !pair.target.matches(site) || pair.deadline <= Instant::now() {
            return Err(rejection(409));
        }
        let input = json!({"code":pair.code,"secret":pair.secret});
        let (st, body) = send_backend_json(
            "POST",
            pair.target.data.0,
            "/auth/pair/claim",
            &input.to_string(),
            WAIT,
        )
        .await
        .map_err(|_| rejection(503))?;
        if st != 200 {
            return Err(rejection(st));
        }
        let response: Value = serde_json::from_str(&body).map_err(|_| rejection(503))?;
        if response["pending"] == true {
            return Err(
                "请先在本人普华网页确认配对，再重新发起本次生成。当前没有提交任何库。".into(),
            );
        }
        let access = response["access_token"]
            .as_str()
            .filter(|s| valid_bearer(s))
            .ok_or_else(|| rejection(401))?;
        Ok(Some(Self {
            target: pair.target,
            access: access.to_owned(),
        }))
    }

    async fn ticket(&self, site: &Site) -> Result<String, u16> {
        if !self.target.matches(site) {
            return Err(409);
        }
        let (st, body) = send_local_json(
            "POST",
            self.target.data.0,
            "/auth/model-ticket",
            "{}",
            WAIT,
            Some(&self.access),
        )
        .await
        .map_err(|_| 503u16)?;
        if st != 200 {
            return Err(match st {
                401 | 403 | 409 => st,
                _ => 503,
            });
        }
        let value: Value = serde_json::from_str(&body).map_err(|_| 503u16)?;
        value["ticket"]
            .as_str()
            .filter(|s| valid_bearer(s) && s.split('.').count() == 3)
            .map(str::to_owned)
            .ok_or(503)
    }

    pub(crate) async fn preflight(&self, site: &Site, pending: &[u32]) -> Result<(), String> {
        let body = json!({"action":"update/execute","scope":"database","dbnums":pending});
        let (st, reply) = write(
            Some(self),
            site,
            self.target.model.0,
            "/api/v1/site-access/check",
            &body.to_string(),
            Duration::from_secs(30),
        )
        .await
        .map_err(|_| rejection(503))?;
        if st != 200 {
            return Err(rejection(st));
        }
        if serde_json::from_str::<Value>(&reply)
            .ok()
            .is_none_or(|v| v["allowed"] != true)
        {
            return Err(rejection(403));
        }
        Ok(())
    }

    pub(crate) async fn logout(self, site: &Site) {
        if self.target.matches(site) {
            let _ = send_local_json(
                "POST",
                self.target.data.0,
                "/auth/logout",
                "{}",
                WAIT,
                Some(&self.access),
            )
            .await;
        }
    }
}

pub(crate) async fn enqueue(
    session: Option<&Session>,
    site: &Site,
    port: u16,
    body: &str,
    cancelled: impl Fn() -> bool,
) -> Option<Result<(u16, String), String>> {
    let ticket = match session {
        Some(s) => match s.ticket(site).await {
            Ok(t) => Some(t),
            Err(status) => return Some(Ok((status, rejection(status)))),
        },
        None => None,
    };
    if cancelled() {
        return None;
    }
    Some(
        submit(
            session.zip(ticket.as_deref()),
            site,
            port,
            "/api/v1/update/execute",
            body,
            Duration::from_secs(120),
        )
        .await,
    )
}

pub(crate) async fn write(
    session: Option<&Session>,
    site: &Site,
    port: u16,
    path: &str,
    body: &str,
    timeout: Duration,
) -> Result<(u16, String), String> {
    let credentials = match session {
        Some(s) => match s.ticket(site).await {
            Ok(t) => Some((s, t)),
            Err(status) => return Ok((status, rejection(status))),
        },
        None => None,
    };
    submit(
        credentials.as_ref().map(|(s, t)| (*s, t.as_str())),
        site,
        port,
        path,
        body,
        timeout,
    )
    .await
}

async fn submit(
    credentials: Option<(&Session, &str)>,
    site: &Site,
    port: u16,
    path: &str,
    body: &str,
    timeout: Duration,
) -> Result<(u16, String), String> {
    let Some((session, ticket)) = credentials else {
        return send_backend_json("POST", port, path, body, timeout).await;
    };
    if port != session.target.model.0 || !session.target.matches(site) {
        return Ok((409, rejection(409)));
    }
    let (status, response) = send_local_json("POST", port, path, body, timeout, Some(ticket))
        .await
        .map_err(|_| "模型服务请求失败，提交状态未确认。请先核对任务记录。".to_owned())?;
    if response.contains(ticket) || response.contains(&session.access) {
        return Ok((503, rejection(503)));
    }
    if !(200..300).contains(&status) {
        return Ok((status, rejection(status)));
    }
    Ok((status, response))
}
