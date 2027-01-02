//! 源连接及比对结果只保存在目标站点内存中。浏览器不能指定目标、SQL 或建表定义。
mod acceptance;
mod attachments;
pub(crate) mod catalog;
mod copy;
mod ddl;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::AGENT_VERSION;
use crate::db_access::{self, Auth, DbError, DbTarget};
use crate::db_admin::err;
use crate::http::{Request, Response};
use crate::proto::{
    self, DbMigrationChoice, DbMigrationConnect, DbMigrationConnected, DbMigrationPlan,
    DbMigrationProgress, DbMigrationReport, DbMigrationSession, DbMigrationStart, JobAccepted,
    db_table_kind, error_code as code,
};
use crate::server::{Shared, Site};
use crate::surreal_cbor::{Cbor, RpcReply, angle as ident};
use crate::token::{Token, TokenHash};
use serde_json::json;

const IDLE: Duration = Duration::from_secs(15 * 60);
const SESSION_LIMIT: usize = 12;

#[derive(Default)]
pub(crate) struct Sessions {
    entries: Mutex<HashMap<String, Session>>,
    // 限制一个站点同时只能发起一次全库比对或提交，避免重复扫描大库。
    comparing: tokio::sync::Mutex<()>,
}

struct Session {
    owner: TokenHash,
    peer: IpAddr,
    touched: Instant,
    conn: Arc<Connection>,
    plan: Option<Plan>,
}
struct Plan {
    id: String,
    eligible: BTreeMap<String, catalog::Pair>,
    blocked: Vec<String>,
    checked: Option<(String, Vec<DbMigrationChoice>, attachments::Manifest)>,
}

enum Source {
    Sample,
    Viewer(DbTarget),
}

#[derive(PartialEq)]
struct Destination {
    addr: String,
    ns: String,
    db: String,
}

impl From<DbTarget> for Destination {
    fn from(t: DbTarget) -> Self {
        Self {
            addr: t.addr,
            ns: t.ns,
            db: t.db,
        }
    }
}

struct Connection {
    source: Source,
    destination: Destination,
}

impl Connection {
    async fn target(&self, site: &Site) -> Result<DbTarget, &'static str> {
        let dst = db_access::target(site.root()).map_err(|_| "当前站点数据库未配置")?;
        let d = &self.destination;
        if d.addr != dst.addr || d.ns != dst.ns || d.db != dst.db {
            return Err("目标库已改变，请重新连接");
        }
        if let Source::Viewer(src) = &self.source {
            check_distinct(src, &dst).await?;
            check_viewer(src).await?;
        }
        Ok(dst)
    }
}

fn label(t: &Destination) -> String {
    format!("{} · {} / {}", t.addr, t.ns, t.db)
}

pub(crate) fn validate_name(s: &str) -> bool {
    !s.trim().is_empty()
        && s.len() <= 256
        && !s.chars().any(char::is_control)
        && !s.contains(['⟨', '⟩', '\\'])
}

fn field<'a>(v: &'a Cbor, key: &str) -> Option<&'a Cbor> {
    let Cbor::Map(m) = v else { return None };
    m.iter()
        .find(|(k, _)| matches!(k, Cbor::Text(s) if s == key))
        .map(|(_, v)| v)
}

// 不把 HTTP 错误正文、库返回的 SQL 错误（可能含数据）写入响应、审计或任务。
fn failure(e: DbError) -> &'static str {
    match e {
        DbError::Auth(_) => "数据库认证失败，请核对库级账号、密码和命名空间",
        DbError::Down(_) => "连接不到数据库，请核对代理到数据库的网络及端口",
        DbError::Timeout => "数据库请求超时，请稍后重试",
        DbError::TooLarge => "数据库响应超过大小限制",
        _ => "数据库通信失败，请检查 SurrealDB 版本及连接设置",
    }
}

fn single_result(reply: RpcReply) -> Result<Cbor, &'static str> {
    match reply {
        RpcReply::Statements(mut s) if s.len() == 1 && s[0].ok => Ok(s.remove(0).result),
        _ => Err("无法读取数据库元信息，请确认账号权限及数据库版本"),
    }
}

async fn one(t: &DbTarget, auth: &Auth, sql: &str) -> Result<Cbor, &'static str> {
    single_result(
        db_access::rpc(t, auth, sql, vec![], Duration::from_secs(15))
            .await
            .map_err(failure)?,
    )
}

async fn check_viewer(t: &DbTarget) -> Result<(), &'static str> {
    let sql = format!("INFO FOR USER {} ON DB STRUCTURE;", ident(t.username()));
    let info = one(t, &Auth::ExternalViewer, &sql).await?;
    if matches!(field(&info, "roles"), Some(Cbor::Array(roles)) if matches!(roles.as_slice(), [Cbor::Text(r)] if r == "VIEWER"))
        && matches!(field(&info, "base"), Some(Cbor::Text(b)) if b == "DATABASE")
        && matches!(field(&info, "name"), Some(Cbor::Text(n)) if n == t.username())
    {
        Ok(())
    } else {
        Err("源库必须使用仅有 VIEWER 角色的库级账号")
    }
}

async fn resolve(addr: &str) -> Result<Vec<SocketAddr>, &'static str> {
    let addrs = tokio::time::timeout(Duration::from_secs(5), tokio::net::lookup_host(addr))
        .await
        .map_err(|_| "解析数据库主机超时")?
        .map_err(|_| "不能解析数据库主机")?;
    let mut result: Vec<_> = addrs
        .map(|a| SocketAddr::new(a.ip().to_canonical(), a.port()))
        .collect();
    result.sort_by_key(SocketAddr::is_ipv6);
    if result.is_empty() {
        return Err("找不到数据库主机");
    }
    Ok(result)
}

pub(crate) async fn check_distinct(src: &DbTarget, dst: &DbTarget) -> Result<(), &'static str> {
    if src.ns != dst.ns || src.db != dst.db {
        return Ok(());
    }
    let src: SocketAddr = src.addr.parse().map_err(|_| "无效的源地址")?;
    let local = |ip: IpAddr| ip.is_loopback() || std::net::UdpSocket::bind((ip, 0)).is_ok();
    for addr in resolve(&dst.addr).await? {
        if addr.port() == src.port() && (addr == src || (local(addr.ip()) && local(src.ip()))) {
            return Err("源库和目标库相同，请选择另一个数据库");
        }
    }
    Ok(())
}

async fn connect(site: &Site, req: &Request) -> Result<(Connection, String), &'static str> {
    if site.mock {
        let destination = Destination {
            addr: "模拟站点".into(),
            ns: "1516".into(),
            db: "AvevaMarineSample".into(),
        };
        return Ok((
            Connection {
                source: Source::Sample,
                destination,
            },
            "模拟源库".into(),
        ));
    }
    let input: DbMigrationConnect =
        serde_json::from_slice(&req.body).map_err(|_| "请填写完整的源库连接信息")?;
    let src = external_target(input).await?;
    let dst = db_access::target(site.root()).map_err(|_| "当前站点数据库未配置")?;
    check_distinct(&src, &dst).await?;
    check_viewer(&src).await?;
    let source = format!("{} · {} / {}", src.addr, src.ns, src.db);
    Ok((
        Connection {
            source: Source::Viewer(src),
            destination: dst.into(),
        },
        source,
    ))
}

pub(crate) async fn external_target(input: DbMigrationConnect) -> Result<DbTarget, &'static str> {
    let host = input
        .host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    if input.port == 0
        || !validate_name(host)
        || !(host.parse::<IpAddr>().is_ok()
            || host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)))
        || [&input.ns, &input.db, &input.user]
            .iter()
            .any(|s| !validate_name(s) || s.trim() != *s)
        || input.user.contains(':')
        || input.password.is_empty()
        || input.password.len() > 4096
    {
        return Err("请核对主机、端口、命名空间、库名和库级账号");
    }
    let addr = if host.contains(':') {
        format!("[{host}]:{}", input.port)
    } else {
        format!("{host}:{}", input.port)
    };
    let resolved = resolve(&addr).await?;
    let pinned = resolved[0];
    if pinned.ip().is_unspecified() || pinned.ip().is_multicast() {
        return Err("无效的数据库主机");
    }
    Ok(DbTarget::external(pinned.to_string(), input))
}

fn owner(req: &Request) -> TokenHash {
    TokenHash::of(req.header("authorization").unwrap_or_default())
}

fn nonce() -> Result<String, Response> {
    Token::generate()
        .map(|t| t.expose().to_owned())
        .map_err(|_| err(500, code::INTERNAL, "无法生成迁移会话"))
}

fn rejected(msg: impl Into<String>) -> Response {
    err(409, code::REJECTED, msg)
}

fn expired() -> Response {
    err(
        409,
        code::MIGRATION_SESSION_EXPIRED,
        "连接已失效，请重新连接源库并比对",
    )
}

impl Sessions {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Session>> {
        let mut sessions = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        sessions.retain(|_, s| s.touched.elapsed() < IDLE);
        sessions
    }

    fn access<T>(
        &self,
        req: &Request,
        id: &str,
        f: impl FnOnce(&mut Session) -> T,
    ) -> Result<T, Response> {
        let mut sessions = self.lock();
        let s = sessions
            .get_mut(id)
            .filter(|s| s.peer == req.peer.ip() && s.owner == owner(req))
            .ok_or_else(expired)?;
        s.touched = Instant::now();
        Ok(f(s))
    }

    // 在站点提交锁内调用。排队期间断开或失效的会话不能启动任务，忙碌拒绝不消耗计划。
    pub(crate) fn consume(&self, req: &Request, id: &str, plan: &str) -> Result<(), Response> {
        self.access(req, id, |s| {
            if s.plan.as_ref().is_some_and(|p| p.id == plan) {
                s.plan = None;
                Ok(())
            } else {
                Err(rejected("计划已失效，请重新比对"))
            }
        })?
    }
}

fn expire_idle(site: &Arc<Site>, id: String) {
    let site = Arc::downgrade(site);
    tokio::spawn(async move {
        let mut delay = IDLE;
        loop {
            tokio::time::sleep(delay).await;
            let Some(site) = site.upgrade() else { break };
            let sessions = site.migrations.lock();
            let Some(session) = sessions.get(&id) else {
                break;
            };
            delay = IDLE.saturating_sub(session.touched.elapsed());
        }
    });
}

async fn preview(site: &Arc<Site>, req: &Request, action: &str) -> Result<Response, Response> {
    let sessions = &site.migrations;
    if action == "connect" {
        let (conn, source) = connect(site, req).await.map_err(rejected)?;
        let id = nonce()?;
        let target = label(&conn.destination);
        {
            let mut all = sessions.lock();
            if all.len() >= SESSION_LIMIT {
                return Err(rejected("站点连接数已满，请断开不用的迁移连接后重试"));
            }
            all.insert(
                id.clone(),
                Session {
                    owner: owner(req),
                    peer: req.peer.ip(),
                    conn: Arc::new(conn),
                    touched: Instant::now(),
                    plan: None,
                },
            );
        }
        expire_idle(site, id.clone());
        let reply = DbMigrationConnected {
            schema: proto::SCHEMA,
            agent_version: AGENT_VERSION.into(),
            source,
            target,
            writable: !site.read_only,
            session: id,
            idle_seconds: IDLE.as_secs(),
        };
        return Ok(
            Response::json(200, proto::encode(&reply)).with_header("Cache-Control", "no-store")
        );
    }
    if action == "preflight" {
        let body: proto::DbMigrationCheck =
            serde_json::from_slice(&req.body).map_err(|_| rejected("预检请求无效"))?;
        let _lock = sessions
            .comparing
            .try_lock()
            .map_err(|_| rejected("站点正在比对"))?;
        if let Some(id) = site.active_job_id() {
            return Err(crate::server::busy(id));
        }
        sessions.access(req, &body.session, |s| {
            if let Some(p) = s.plan.as_mut() {
                p.checked = None;
            }
        })?;
        let (conn, work, _) = selection(site, req, &body.session, &body.plan, &body.tables)?;
        let manifest = validate(site, &conn, &work).await?;
        let response = proto::DbMigrationChecked {
            preflight: nonce()?,
            files: manifest.items.len(),
            reuse: manifest.items.iter().filter(|i| i.reuse).count(),
            bytes: manifest
                .items
                .iter()
                .filter(|i| !i.reuse)
                .map(|i| i.size)
                .sum(),
            blocked: manifest.blocked.clone(),
        };
        if response.blocked.is_empty() {
            sessions.access(req, &body.session, |s| {
                if let Some(p) = s.plan.as_mut().filter(|p| p.id == body.plan) {
                    p.checked = Some((response.preflight.clone(), body.tables, manifest));
                }
            })?;
        }
        return Ok(
            Response::json(200, proto::encode(&response)).with_header("Cache-Control", "no-store")
        );
    }
    let body: DbMigrationSession = serde_json::from_slice(&req.body).map_err(|_| expired())?;
    if action == "disconnect" {
        sessions.access(req, &body.session, |_| ())?;
        sessions.lock().remove(&body.session);
        return Ok(Response::json(
            200,
            proto::encode(&proto::OkResponse {
                schema: proto::SCHEMA,
                agent_version: AGENT_VERSION.into(),
                ok: true,
            }),
        ));
    }
    let _guard = sessions
        .comparing
        .try_lock()
        .map_err(|_| rejected("站点正在比对，请稍后重试"))?;
    let conn = sessions.access(req, &body.session, |s| {
        s.plan = None;
        s.conn.clone()
    })?;
    let result = catalog::snapshot(site, &conn, None)
        .await
        .map_err(rejected)?;
    let plan = nonce()?;
    sessions.access(req, &body.session, |s| {
        s.plan = Some(Plan {
            id: plan.clone(),
            eligible: result.eligible,
            checked: None,
            blocked: result
                .rows
                .iter()
                .filter(|r| {
                    r.category == "blocked"
                        && !matches!(r.name.as_str(), "geom_error" | "parse_error")
                })
                .map(|r| r.name.clone())
                .collect(),
        })
    })?;
    let reply = DbMigrationPlan {
        schema: proto::SCHEMA,
        agent_version: AGENT_VERSION.into(),
        plan,
        tables: result.rows,
    };
    Ok(Response::json(200, proto::encode(&reply)).with_header("Cache-Control", "no-store"))
}

struct Work {
    choice: DbMigrationChoice,
    pair: catalog::Pair,
}

use proto::DbMigrationAction as Action;

fn selection(
    site: &Site,
    req: &Request,
    session: &str,
    id: &str,
    tables: &[DbMigrationChoice],
) -> Result<(Arc<Connection>, Vec<Work>, Vec<String>), Response> {
    let names: HashSet<_> = tables.iter().map(|t| &t.name).collect();
    if tables.is_empty() || names.len() != tables.len() {
        return Err(err(400, code::BAD_REQUEST, "请选择表且不能重复"));
    }
    site.migrations.access(req, session, |s| {
        let plan = s
            .plan
            .as_ref()
            .filter(|p| p.id == id)
            .ok_or_else(|| rejected("计划已失效，请重新比对"))?;
        let mut work = vec![];
        let mut outstanding = plan.blocked.clone();
        for choice in tables {
            let pair = plan
                .eligible
                .get(&choice.name)
                .ok_or_else(|| rejected("不可迁移的表"))?;
            match (choice.action, pair.target.is_some()) {
                (Action::CreateImport, false) | (Action::ClearImport, true) => {
                    if pair.count.is_none()
                        || (pair.target.is_some() && pair.target_count.is_none())
                    {
                        return Err(rejected(format!("{} 行数未知，请重新比对", choice.name)));
                    }
                    work.push(Work {
                        choice: choice.clone(),
                        pair: pair.clone(),
                    });
                }
                (Action::Skip, _) => {
                    if !matches!(choice.name.as_str(), "parse_error" | "geom_error") {
                        outstanding.push(choice.name.clone());
                    }
                }
                _ => return Err(rejected("表状态与操作不匹配，请重新比对")),
            }
        }
        if tables.len() != plan.eligible.len() || work.is_empty() {
            return Err(rejected("请明确选择每张候选表的操作，至少导入一张表"));
        }
        work.sort_by_key(|w| w.pair.source.kind == db_table_kind::RELATION);
        Ok((s.conn.clone(), work, outstanding))
    })?
}
async fn validate(
    site: &Site,
    conn: &Connection,
    work: &[Work],
) -> Result<attachments::Manifest, Response> {
    let names = work.iter().map(|w| w.choice.name.clone()).collect();
    let current = catalog::snapshot(site, conn, Some(&names))
        .await
        .map_err(rejected)?;
    for w in work {
        if !current
            .eligible
            .get(&w.choice.name)
            .is_some_and(|p| p.matches(&w.pair))
        {
            return Err(rejected(format!(
                "{} 结构、保护范围或行数已变化，请重新比对",
                w.choice.name
            )));
        }
    }
    copy::preflight(site, conn, work).await.map_err(rejected)
}

async fn start(
    sh: &Arc<Shared>,
    site: &Arc<Site>,
    req: &Request,
    body: DbMigrationStart,
) -> Result<JobAccepted, Response> {
    if !sh.cfg.db_write {
        return Err(err(
            403,
            code::DB_WRITE_DISABLED,
            "代理已关闭数据管理写模式",
        ));
    }
    if site.read_only {
        return Err(err(403, code::NOT_SUPPORTED, "只看站点不能迁移数据"));
    }
    if !body.confirm {
        return Err(err(409, code::CONFIRM_REQUIRED, "请确认本次迁移后再执行"));
    }
    if !body.backup_and_paused {
        return Err(err(
            409,
            code::CONFIRM_REQUIRED,
            "须确认已备份目标并暂停两端写入和结构变更",
        ));
    }
    let sessions = &site.migrations;
    let _guard = sessions
        .comparing
        .try_lock()
        .map_err(|_| rejected("站点正在比对"))?;
    if let Some(id) = site.active_job_id() {
        return Err(crate::server::busy(id));
    }
    let (conn, work, outstanding) = selection(site, req, &body.session, &body.plan, &body.tables)?;
    let previous = sessions
        .access(req, &body.session, |s| {
            s.plan
                .as_mut()?
                .checked
                .take()
                .filter(|(key, tables, _)| key == &body.preflight && tables == &body.tables)
        })?
        .ok_or_else(|| rejected("请按本次选择重新预检"))?;
    let manifest = validate(site, &conn, &work).await?;
    if manifest != previous.2 {
        return Err(rejected("附件清单、内容或目录变化，请重新预检"));
    }
    let report = DbMigrationReport {
        target_digest: acceptance::digest(&conn.destination),
        outstanding,
        tables: work
            .iter()
            .map(|w| DbMigrationProgress {
                name: w.choice.name.clone(),
                action: Some(w.choice.action),
                batches: Some(0),
                total: w.pair.count,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let job = site
        .accept_migration(req, &body.session, &body.plan, report.clone())
        .await?;
    let id = job.id;
    let tables = &body.tables;
    sh.audit(
        req,
        "db.migration.start",
        json!({"tables": tables}),
        Some(id),
        Some(true),
        "accepted",
    );
    sh.publish(site);
    copy::spawn(sh.clone(), site.clone(), id, conn, work, report, manifest);
    Ok(JobAccepted {
        schema: proto::SCHEMA,
        agent_version: AGENT_VERSION.into(),
        job_id: id,
        job,
    })
}

pub(crate) async fn handle(
    sh: &Arc<Shared>,
    site: &Arc<Site>,
    req: &Request,
    action: &str,
) -> Response {
    if action == "verify" {
        return acceptance::handle(sh, site, req).await;
    }
    let action_name = format!("db.migration.{action}");
    if action == "preflight" && (!sh.cfg.db_write || site.read_only) {
        return err(403, code::DB_WRITE_DISABLED, "当前站点仅允许比对");
    }
    if action != "start" {
        let response = preview(site, req, action).await.unwrap_or_else(|r| r);
        sh.audit(
            req,
            &action_name,
            json!({}),
            None,
            None,
            if response.status == 200 {
                "ok"
            } else {
                "rejected"
            },
        );
        return response;
    }
    let parsed = serde_json::from_slice::<DbMigrationStart>(&req.body);
    let confirm = parsed.as_ref().ok().map(|p| p.confirm);
    let result = match parsed {
        Err(_) => Err(err(400, code::BAD_REQUEST, "迁移请求格式错误")),
        Ok(body) => start(sh, site, req, body).await,
    };
    match result {
        Ok(accepted) => Response::json(202, proto::encode(&accepted)),
        Err(r) => {
            sh.audit(
                req,
                &action_name,
                json!({"status": r.status}),
                None,
                confirm,
                "rejected",
            );
            r
        }
    }
}
