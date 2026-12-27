//! 站点新库只读，独立旧库的连接仅随一次性预览计划保存在代理内存中。

pub(crate) mod catalog;
mod evidence;
#[cfg(test)]
mod live;
pub(crate) mod project;
pub(crate) mod runner;
mod transfer;

use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, atomic::Ordering};
use std::time::{Duration, Instant};

use crate::AGENT_VERSION;
use crate::db_access::{self, DbTarget};
use crate::db_admin::err;
use crate::http::{Request, Response};
use crate::proto::{
    self, DbLegacyExportCancel, DbLegacyExportChoice, DbLegacyExportPlan, DbLegacyExportPreview,
    DbLegacyExportProgress as Report, DbLegacyExportState as State, JobKindName,
    MirrorCommit as Commit, MirrorPhase as Phase, MirrorReceipt, error_code as code,
};
use crate::server::{Shared, Site};
use crate::token::{Token, TokenHash};
use serde_json::json;

const TTL: Duration = Duration::from_secs(15 * 60);
const LIMIT: usize = 12;

struct Owner {
    token: TokenHash,
    peer: IpAddr,
}

impl Owner {
    fn from_request(req: &Request) -> Self {
        Self {
            token: TokenHash::of(req.header("authorization").unwrap_or_default()),
            peer: req.peer.ip(),
        }
    }

    fn matches(&self, req: &Request) -> bool {
        self.peer == req.peer.ip()
            && self.token == TokenHash::of(req.header("authorization").unwrap_or_default())
    }
}

struct Preview {
    owner: Owner,
    created: Instant,
    target: Option<DbTarget>,
    manifest: transfer::Manifest,
    plan: DbLegacyExportPlan,
}

#[derive(Default)]
struct Entries {
    plans: VecDeque<Preview>,
    reports: VecDeque<(Owner, Report)>,
}

#[derive(Default)]
pub(crate) struct Exports {
    entries: Mutex<Entries>,
    previewing: tokio::sync::Mutex<()>,
}

fn stale() -> Response {
    err(
        409,
        code::REJECTED,
        "导出计划已失效或目标已改变，请重新预览",
    )
}

impl Exports {
    fn lock(&self) -> MutexGuard<'_, Entries> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.plans.retain(|p| p.created.elapsed() < TTL);
        entries
    }

    pub(crate) fn consume(&self, req: &Request, plan: &str) -> Result<(), Response> {
        let mut entries = self.lock();
        let i = entries
            .plans
            .iter()
            .position(|p| p.plan.plan == plan && p.owner.matches(req))
            .ok_or_else(stale)?;
        entries.plans.remove(i);
        Ok(())
    }

    fn report(&self, req: &Request, id: Option<u64>) -> Option<Report> {
        self.lock()
            .reports
            .iter()
            .rev()
            .find(|(owner, r)| owner.matches(req) && id.is_none_or(|n| n == r.job_id))
            .map(|(_, r)| r.clone())
    }

    fn publish(&self, report: &Report) {
        if let Some((_, saved)) = self
            .lock()
            .reports
            .iter_mut()
            .find(|(_, saved)| saved.job_id == report.job_id)
        {
            saved.clone_from(report);
        }
    }
}

fn body<T: serde::de::DeserializeOwned>(req: &Request) -> Result<T, Response> {
    serde_json::from_slice(&req.body)
        .map_err(|_| err(400, code::BAD_REQUEST, "旧库导出请求格式错误"))
}

fn target(site: &Site) -> Result<Option<DbTarget>, Response> {
    if site.mock {
        return Ok(None);
    }
    db_access::target(site.root())
        .map(Some)
        .map_err(|_| err(409, code::REJECTED, "当前站点数据库未配置"))
}

fn label(t: &DbTarget) -> String {
    format!("{} · {} / {}", t.addr, t.ns, t.db)
}

fn rejected(message: &'static str) -> Response {
    err(409, code::REJECTED, message)
}

async fn preview(sh: &Shared, site: &Arc<Site>, req: &Request) -> Result<Response, Response> {
    let input: DbLegacyExportPreview = body(req)?;
    let _guard = site
        .legacy_exports
        .previewing
        .try_lock()
        .map_err(|_| err(409, code::REJECTED, "站点正在预览，请稍后重试"))?;
    let (source, destination, manifest) = if let Some(source) = target(site)? {
        let input_target = input
            .target
            .ok_or_else(|| err(400, code::BAD_REQUEST, "请填写独立旧库连接信息"))?;
        let dest = crate::db_migration::external_target(input_target)
            .await
            .map_err(rejected)?;
        if site.unresolved_mirror(&target_key(&dest)) {
            return Err(rejected("旧库有待核实的镜像任务，请先重新授权核实"));
        }
        let conn = transfer::Connection {
            backend_port: site.backend_port(),
            source,
            target: dest,
        };
        let manifest = conn.manifest(site.root(), None).await.map_err(rejected)?;
        (label(&conn.source), Some(conn.target), manifest)
    } else {
        ("模拟站点新库".to_owned(), None, transfer::sample())
    };
    let plan = DbLegacyExportPlan {
        schema: proto::SCHEMA,
        agent_version: AGENT_VERSION.into(),
        plan: Token::generate()
            .map_err(|_| err(500, code::INTERNAL, "无法生成导出计划"))?
            .expose()
            .to_owned(),
        writable: sh.cfg.db_write && !site.read_only,
        trial: !manifest.evidence.gaps.is_empty(),
        warnings: manifest.evidence.gaps.clone(),
        digest: manifest.digest.clone(),
        source,
        target: destination
            .as_ref()
            .map(label)
            .unwrap_or_else(|| "模拟独立旧库".into()),
        tables: manifest.tables.clone(),
        excluded: manifest.excluded.clone(),
    };
    let mut entries = site.legacy_exports.lock();
    entries.plans.retain(|p| !p.owner.matches(req));
    if entries.plans.len() >= LIMIT {
        return Err(err(409, code::REJECTED, "预览会话已满，请稍后重试"));
    }
    let response = Response::json(200, proto::encode(&plan));
    entries.plans.push_back(Preview {
        owner: Owner::from_request(req),
        created: Instant::now(),
        target: destination,
        manifest,
        plan,
    });
    drop(entries);
    let weak = Arc::downgrade(site);
    tokio::spawn(async move {
        tokio::time::sleep(TTL).await;
        if let Some(site) = weak.upgrade() {
            drop(site.legacy_exports.lock());
        }
    });
    Ok(response)
}

fn authorize(sh: &Shared, site: &Site, confirm: bool) -> Result<(), Response> {
    if !sh.cfg.db_write {
        return Err(err(
            403,
            code::DB_WRITE_DISABLED,
            "代理已关闭数据管理写模式",
        ));
    }
    if site.read_only {
        return Err(err(403, code::NOT_SUPPORTED, "只看站点不能执行旧库导出"));
    }
    if !confirm {
        return Err(err(409, code::CONFIRM_REQUIRED, "请先确认旧库导出操作"));
    }
    Ok(())
}

async fn start(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Result<Response, Response> {
    let choice: DbLegacyExportChoice = body(req)?;
    authorize(sh, site, choice.confirm)?;
    if !choice.confirm_cleanup || !choice.backup_confirmed || !choice.writes_paused {
        return Err(err(
            409,
            code::CONFIRM_REQUIRED,
            "必须确认已备份、两库停写和全量替换",
        ));
    }
    let source = target(site)?;
    let (connection, plan, manifest) = {
        let entries = site.legacy_exports.lock();
        let p = entries
            .plans
            .iter()
            .find(|p| p.plan.plan == choice.plan && p.owner.matches(req))
            .ok_or_else(stale)?;
        if p.plan.trial != choice.confirm_trial {
            return Err(err(409, code::CONFIRM_REQUIRED, "试导必须单独确认"));
        }
        let connection = match (source, p.target.clone()) {
            (Some(source), Some(target)) if p.plan.source == label(&source) => {
                Some(transfer::Connection {
                    backend_port: site.backend_port(),
                    source,
                    target,
                })
            }
            (None, None) if site.mock => None,
            _ => return Err(stale()),
        };
        (connection, p.plan.clone(), p.manifest.clone())
    };
    let _guard = site
        .legacy_exports
        .previewing
        .try_lock()
        .map_err(|_| rejected("正在预览或核实镜像"))?;
    if connection
        .as_ref()
        .is_some_and(|c| site.unresolved_mirror(&target_key(&c.target)))
    {
        return Err(rejected("旧库有待核实的镜像任务"));
    }
    let mut nonce = [0u8; 16];
    getrandom::getrandom(&mut nonce).map_err(|_| rejected("无法生成暂存标识"))?;
    let stage = format!("legacy_stage_{:032x}", u128::from_le_bytes(nonce));
    let job = site
        .accept_legacy_export(req, &choice.plan, plan.tables.len())
        .await?;
    let id = job.id;
    let report = Report {
        schema: proto::SCHEMA,
        agent_version: AGENT_VERSION.into(),
        job_id: id,
        trial: plan.trial,
        digest: plan.digest,
        source: plan.source,
        target: plan.target,
        phase: Phase::Checking,
        commit: Commit::NotStarted,
        cleanup_pending: false,
        verified: false,
        state: State::Running,
        tables: plan.tables,
        message: "正在复核镜像清单".into(),
    };
    {
        let mut entries = site.legacy_exports.lock();
        if entries.reports.len() >= LIMIT {
            entries.reports.pop_front();
        }
        entries
            .reports
            .push_back((Owner::from_request(req), report.clone()));
    }
    sh.audit(req,"db.legacy_export.start",json!({"trial":report.trial,"digest":report.digest,"tables":report.tables.iter().map(|t|&t.name).collect::<Vec<_>>(),
        "target_rows":report.tables.iter().map(|t|t.target_count).sum::<u64>()}),Some(id),Some(true),"accepted");
    sh.publish(site);
    let task = tokio::spawn(execute(
        sh.clone(),
        site.clone(),
        connection,
        manifest,
        report.clone(),
        stage,
    ));
    let (sh, site) = (sh.clone(), site.clone());
    tokio::spawn(async move {
        if task.await.is_err() {
            let mut failed = site
                .legacy_exports
                .lock()
                .reports
                .iter()
                .find(|(_, r)| r.job_id == id)
                .map(|(_, r)| r.clone())
                .unwrap_or(report);
            failed.state = State::Failed;
            failed.message = "导出中断，请先核对旧库提交状态和暂存表".into();
            failed.phase = Phase::Finished;
            for row in &mut failed.tables {
                if row.state == State::Running {
                    row.state = State::Failed;
                }
            }
            site.legacy_exports.publish(&failed);
            sh.finish_db_job(
                &site,
                id,
                JobKindName::DbLegacyExport,
                Some(1),
                failed.message,
            );
        }
    });
    Ok(Response::json(
        202,
        proto::encode(&proto::JobAccepted {
            schema: proto::SCHEMA,
            agent_version: AGENT_VERSION.into(),
            job_id: id,
            job,
        }),
    ))
}

async fn execute(
    sh: Arc<Shared>,
    site: Arc<Site>,
    connection: Option<transfer::Connection>,
    manifest: transfer::Manifest,
    mut report: Report,
    stage: String,
) {
    let id = report.job_id;
    let Some(cancel) = site.job_cancel_flag(id) else {
        report.state = State::Failed;
        report.message = "无法取得导出任务状态".into();
        site.legacy_exports.publish(&report);
        sh.finish_db_job(
            &site,
            id,
            JobKindName::DbLegacyExport,
            Some(1),
            report.message,
        );
        return;
    };
    let key = connection
        .as_ref()
        .map(|c| target_key(&c.target))
        .unwrap_or_default();
    let publish = |r: &Report, persist: bool| {
        let entering = r.phase == Phase::Committing;
        if entering
            && !site.mock
            && db_access::target(site.root())
                .as_ref()
                .map(label)
                .ok()
                .as_ref()
                != Some(&r.source)
        {
            return Err("当前站点连接已改变，请重新预览");
        }
        {
            let mut entries = site.legacy_exports.lock();
            let (_, saved) = entries
                .reports
                .back_mut()
                .filter(|(_, v)| v.job_id == id)
                .ok_or("任务已失效")?;
            if matches!(
                r.phase,
                Phase::Checking | Phase::Staging | Phase::Committing
            ) && cancel.load(Ordering::Acquire)
            {
                return Err(transfer::CANCELLED);
            }
            saved.clone_from(r);
            saved.message = phase_message(r.phase).into();
        }
        if persist && !site.mock {
            let mut snapshot = r.clone();
            snapshot.message = phase_message(r.phase).into();
            save(&site, &snapshot, &key, &stage)?;
        }
        Ok(())
    };
    fn phase_message(phase: Phase) -> &'static str {
        match phase {
            Phase::Checking => "正在复核两库数据及完成证据",
            Phase::Staging => "正在读取、转换并核对暂存数据",
            Phase::Committing => "正在事务中替换镜像，不可取消",
            Phase::Verifying => "已提交，正在独立回读对账",
            Phase::Cleanup => "正在清理本次暂存",
            Phase::Finished => "已结束",
        }
    }
    let result = if let Some(c) = connection {
        c.run(
            site.root(),
            &stage,
            &manifest,
            &mut report,
            &cancel,
            publish,
        )
        .await
    } else {
        async {
            report.phase = Phase::Staging;
            for i in 0..report.tables.len() {
                report.tables[i].state = State::Running;
                publish(&report, false)?;
                tokio::time::sleep(Duration::from_millis(350)).await;
                report.tables[i].staged = report.tables[i].total.unwrap_or_default();
            }
            report.phase = Phase::Committing;
            publish(&report, false)?;
            tokio::time::sleep(Duration::from_millis(400)).await;
            for row in &mut report.tables {
                row.state = State::Succeeded;
                row.cleared = row.target_count;
                row.inserted = row.staged;
                row.verified = row.inserted
            }
            Ok(())
        }
        .await
    };
    finish(&mut report, result, site.mock);
    site.set_job_cancellable(id, false);
    if !site.mock && save(&site, &report, &key, &stage).is_err() {
        report.state = State::Failed;
        report.message.push_str("；回执落盘失败，请核实现场")
    }
    let exit = match report.state {
        State::Cancelled => None,
        State::Succeeded => Some(0),
        _ => Some(1),
    };
    site.legacy_exports.publish(&report);
    sh.finish_db_job(&site, id, JobKindName::DbLegacyExport, exit, report.message);
}

fn save(site: &Site, r: &Report, key: &str, stage: &str) -> Result<(), &'static str> {
    site.record_mirror(MirrorReceipt {
        target_digest: key.into(),
        stage: stage.into(),
        progress: r.clone(),
    })
}

fn finish(report: &mut Report, result: Result<(), &'static str>, mock: bool) {
    report.phase = Phase::Finished;
    let (state, message) = match result {
        Err(transfer::CANCELLED) => (State::Cancelled, "已取消，未提交业务数据"),
        Err(e) => (State::Failed, e),
        Ok(()) if mock => (State::Succeeded, "模拟镜像已完成，未写入数据库"),
        Ok(()) if !report.verified => (State::Failed, "未提交镜像，已核实暂存清理"),
        Ok(()) if report.trial => (State::Succeeded, "空白隔离库试导完成，不作为正式镜像验收"),
        Ok(()) => (State::Succeeded, "镜像验收通过"),
    };
    report.state = state;
    report.message = message.into();
    if report.cleanup_pending {
        report
            .message
            .push_str("；保留暂存，重新授权核实，不要重复清库")
    }
    for t in &mut report.tables {
        if t.state == State::Running {
            t.state = state
        }
    }
}

fn target_key(t: &DbTarget) -> String {
    project::value_hash(&crate::surreal_cbor::Cbor::Text(
        serde_json::json!([t.addr, t.ns, t.db]).to_string(),
    ))
}

async fn recover(sh: &Shared, site: &Site, req: &Request) -> Result<Response, Response> {
    let input: proto::DbLegacyExportRecover = body(req)?;
    authorize(sh, site, input.confirm)?;
    let _guard = site
        .legacy_exports
        .previewing
        .try_lock()
        .map_err(|_| rejected("正在预览或核实镜像"))?;
    if site.active_job_id().is_some() {
        return Err(rejected("站点任务尚未结束"));
    }
    let mut receipt = site
        .mirror_receipt(input.job_id)
        .ok_or_else(|| rejected("未找到待核实回执"))?;
    let dst = crate::db_migration::external_target(input.target)
        .await
        .map_err(rejected)?;
    if target_key(&dst) != receipt.target_digest || receipt.progress.job_id != input.job_id {
        return Err(rejected("目标与原镜像回执不符"));
    }
    let conn = transfer::Connection {
        source: target(site)?.ok_or_else(stale)?,
        target: dst,
        backend_port: site.backend_port(),
    };
    let stage = &receipt.stage;
    let key = &receipt.target_digest;
    let r = &mut receipt.progress;
    if !r.cleanup_pending {
        return Err(rejected("此任务没有待核实的暂存"));
    }
    let result = conn
        .recover(site.root(), stage, r, |r, _| save(site, r, key, stage))
        .await;
    finish(r, result, false);
    save(site, r, key, stage).map_err(rejected)?;
    site.legacy_exports.publish(r);
    sh.audit(
        req,
        "db.legacy_export.recover",
        json!({"commit":r.commit,"cleanup_pending":r.cleanup_pending}),
        Some(input.job_id),
        Some(true),
        if result.is_ok() { "ok" } else { "unresolved" },
    );
    Ok(Response::json(200, proto::encode(r)))
}

fn progress(site: &Site, req: &Request) -> Result<Response, Response> {
    let id = req
        .query("job_id")
        .map(str::parse::<u64>)
        .transpose()
        .map_err(|_| err(400, code::BAD_REQUEST, "任务号无效"))?;
    let report = site.legacy_exports.report(req, id);
    if id.is_some() && report.is_none() {
        return Err(err(404, code::NOT_FOUND, "没有可查看的导出任务"));
    }
    Ok(Response::json(
        200,
        proto::encode(&json!({
            "schema":proto::SCHEMA, "agent_version":AGENT_VERSION, "progress":report,
        })),
    ))
}

fn cancel(sh: &Shared, site: &Site, req: &Request) -> Result<Response, Response> {
    let input: DbLegacyExportCancel = body(req)?;
    authorize(sh, site, input.confirm)?;
    let id = input.job_id;
    let flag = site.job_cancel_flag(id);
    {
        let entries = site.legacy_exports.lock();
        let (_, report) = entries
            .reports
            .iter()
            .find(|(o, r)| o.matches(req) && r.job_id == id)
            .ok_or_else(|| err(404, code::NOT_FOUND, "没有可取消的导出任务"))?;
        if !matches!(report.phase, Phase::Checking | Phase::Staging) {
            return Err(rejected("旧库事务已开始，不能取消"));
        }
        let flag = flag
            .filter(|_| report.state == State::Running)
            .ok_or_else(|| rejected("任务已经结束"))?;
        flag.store(true, Ordering::Release);
    }
    sh.audit(
        req,
        "db.legacy_export.cancel",
        json!({}),
        Some(id),
        Some(true),
        "requested",
    );
    Ok(Response::json(
        200,
        proto::encode(&proto::OkResponse {
            schema: proto::SCHEMA,
            agent_version: AGENT_VERSION.into(),
            ok: true,
        }),
    ))
}

pub(crate) async fn handle(
    sh: &Arc<Shared>,
    site: &Arc<Site>,
    req: &Request,
    action: &str,
) -> Response {
    let result = match action {
        "preview" => preview(sh, site, req).await,
        "start" => start(sh, site, req).await,
        "recover" => recover(sh, site, req).await,
        "progress" => progress(site, req),
        "cancel" => cancel(sh, site, req),
        _ => Err(err(404, code::NOT_FOUND, "没有这个端点")),
    };
    if action == "preview" || (result.is_err() && action != "progress") {
        sh.audit(
            req,
            &format!("db.legacy_export.{action}"),
            json!({}),
            None,
            None,
            if result.is_ok() { "ok" } else { "rejected" },
        );
    }
    result
        .unwrap_or_else(|r| r)
        .with_header("Cache-Control", "no-store")
}
