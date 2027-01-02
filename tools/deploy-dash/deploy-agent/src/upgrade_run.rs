//! 应用升级（设计 5.4）：等后端空下来 → 停 → 换文件 → 起 → 检查 → commit；任何一步没过就换回。
//!
//! 这个模块把 `upgrade_apply`（文件怎么挪）和 `stack_cli`（怎么停起）串起来，写日志、写报告。
//! 它**同步阻塞**，调用方在专门的后台线程里跑（和 `stack_cli` 一样）。
//!
//! 三条不变量在这里体现：
//! 3. 先写日志再动手（`upgrade_apply::Applied::append` 里 fsync）；
//! 4. 没过就换回，并把服务恢复成升级前的样子；
//! 6. 同一时刻只有一件会改程序的事在做（由任务表保证，这里不再判）。

use std::path::Path;
use std::time::{Duration, Instant};

use deploy_dash_proto as proto;

use crate::backend::StackState;
use crate::stack_cli;
use crate::upgrade_apply::{self as apply, Applied, JournalLine};
use crate::upgrade_store as store;
use crate::upgrade_archive::{self, Checkpoint};

/// 一次应用的输入。
#[derive(Clone, Debug)]
pub struct Plan {
    pub root: std::path::PathBuf,
    /// 会话号（报告、目录名用）。
    pub session: String,
    /// 这次是 `upgrade` 还是 `rollback`。
    pub kind: proto::JobKindName,
    /// 要换的文件（`upgrade` 用；`rollback` 从日志推）。
    pub manifest: Option<proto::UpgradeManifest>,
    /// 等后端空下来最多多久。
    pub wait_idle_secs: u32,
    /// 库版本对不上也留下新版。
    pub allow_storage_rebuild: bool,
    /// 升级前就有服务不正常也照样升。
    pub ignore_unhealthy: bool,
    /// 点名要覆盖的「本机改过」的路径。
    pub overwrite_modified: Vec<String>,
    /// 检查最多等多久。
    pub check_secs: u32,
    /// 保留几次备份。
    pub keep_backups: u32,
    /// 谁发起的（报告里）。
    pub by: String,
    pub from_ip: String,
    pub key_id: String,
    /// 正在跑的代理自身相对路径（如 `"deploy-dash-agent.exe"`）：普通换文件步骤不碰它，交由后续代理自更新接管。
    pub skip_self_rel: Option<String>,
}

/// 应用结果（调用方拿去写任务结果、发通知）。
#[derive(Clone, Debug)]
pub struct Outcome {
    pub report: proto::UpgradeReport,
    /// 给任务输出用的行（已经按顺序）。
    pub lines: Vec<String>,
    /// 是否在 `wait_idle` 安全阶段被取消。
    pub cancelled: bool,
}

/// 运行时的外部依赖：快照、停起、增量同步开关、日志。
///
/// 抽成 trait 是为了让单测能不真起服务（真起要走 `stack.ps1`，单测里太慢）。
pub trait Env {
    /// 最新快照（判断服务在不在跑、后端忙不忙、库版本对不对）。
    fn snapshot(&self) -> Option<StackState>;
    /// 跑一次 `stack.ps1`（`down` / `up -NoInit`），每行输出交给回调。
    fn stack(&self, args: &[&str], on_line: &mut dyn FnMut(&str)) -> anyhow::Result<stack_cli::StackRun>;
    /// 后端手上有没有活：和 `stack down` 停后端之前问的是同一句。问不了（没有 `stack.ps1`、脚本出错）是 `None`，只看快照。
    fn backend_busy(&self) -> Option<stack_cli::BusyCheck> {
        None
    }
    fn archive(&self, idle: bool) -> Result<Checkpoint, String> {
        let state = self.snapshot().ok_or("无法取得站点状态")?;
        let backend = state.services.iter().find(|s| s.svc == proto::SvcName::Backend && s.enabled
            && s.state == proto::SvcState::Ok && s.ours && s.port != 0).ok_or("归档后端未就绪")?;
        Checkpoint::read(backend.port, idle)
    }
    /// 关 / 开增量同步。返回有没有成功（拿不到后端时 `None`）。
    fn set_increments(&self, on: bool) -> Option<bool>;
    /// 写一行任务输出（进「任务」日志来源）。
    fn line(&self, text: &str);
    /// 睡觉（单测可以缩到 0）。
    fn sleep(&self, d: Duration);
    /// 是否收到取消请求（仅 `wait_idle` 可安全中断）。
    fn is_cancelled(&self) -> bool {
        false
    }
    /// 标记当前是否处于可安全取消的等待空闲阶段。
    fn set_cancellable(&self, _cancellable: bool) {}
    /// mock 模式测试注入的故障点（如 `"swap"`）。
    fn mock_fail_step(&self) -> Option<&str> {
        None
    }
    /// 换文件前停掉本机的协同 broker，不改它「想不想跑」。没在跑就什么都不做。
    fn quiesce_broker(&self) {}
    /// 文件落定之后：上次是要跑着的，就再拉起。
    fn resume_broker(&self) {}
}

/// 检查的结论。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Check {
    Ok,
    /// 服务没全起来。
    Unhealthy(String),
    /// 库版本对不上。
    Storage(String),
}

/// 仅当所有启用的服务明确已停时才返回 Some(false)；缺失或不可判定不是停机证据。
fn observed_running(s: &StackState) -> Option<bool> {
    let running = s.services.iter().any(|sv| sv.state == proto::SvcState::Ok || sv.pid != 0);
    (s.services.iter().any(|sv| sv.enabled) && !s.services.iter().any(|sv| {
        sv.enabled && (matches!(sv.state, proto::SvcState::Unknown | proto::SvcState::Disabled) || (!running && sv.state != proto::SvcState::Stopped))
    })).then_some(running)
}

/// 跑一次应用。返回报告；不会 panic，失败都在 `report.outcome` / `failed_step` 里。
pub fn run(p: &Plan, env: &dyn Env) -> Outcome {
    run_with_commit(p, env, |a| a.append(JournalLine { op: apply::op::COMMIT.into(), ..Default::default() }))
}

fn run_with_commit(p: &Plan, env: &dyn Env, commit: impl FnOnce(&Applied) -> std::io::Result<()>) -> Outcome {
    let mut lines = Vec::new();
    let say = |env: &dyn Env, lines: &mut Vec<String>, text: String| {
        env.line(&text);
        lines.push(text);
    };
    let started_at = crate::timefmt::now_iso();
    let t0 = Instant::now();

    // ── 1. 看一眼（preflight） ──
    let pre_seq = apply::next_seq(&p.root);
    let pre_id = format!("{pre_seq:04}-{}", p.session);
    let refuse = |msg: &str| {
        env.line(msg);
        Outcome { report: report_of(p, &pre_id, started_at.clone(), proto::UpgradeOutcome::Failed, proto::failed_step::PREFLIGHT, msg.into(), false, None, 0, 0, 0, vec![], vec![]), lines: vec![msg.into()], cancelled: false }
    };
    let Some(snap0) = env.snapshot() else { return refuse("没有最新的成功采集，无法确认服务是否在运行；未停服、未改文件，请稍后重试") };
    let Some(services_running) = observed_running(&snap0) else { return refuse("服务状态不完整，无法确认停机状态；未停服、未改文件") };
    let queue_paused = snap0.backend.as_ref().map(|b| b.queue_paused);
    let unhealthy: Vec<String> = snap0.services.iter().filter(|sv| sv.enabled && sv.state != proto::SvcState::Ok)
        .map(|sv| format!("{}（{}）", sv.svc.title(), if sv.reason.is_empty() { "不正常" } else { &sv.reason })).collect();
    if services_running && !unhealthy.is_empty() && !p.ignore_unhealthy {
        let msg = format!("升级前就有服务不正常：{}。没动手（确认要升就带 ignore_unhealthy）", unhealthy.join("、"));
        say(env, &mut lines, msg.clone());
        return Outcome { report: report_of(p, &pre_id, started_at, proto::UpgradeOutcome::Failed, proto::failed_step::PREFLIGHT, msg, false, None, 0, 0, 0, vec![], vec![]), lines, cancelled: false };
    }

    // 判一遍（文件可能又被谁动过，以现在为准；正在跑的代理自身排除在普通文件替换之外）
    let installed = store::installed_manifest(&p.root);
    let not_self = |path: &str| p.skip_self_rel.as_deref().is_none_or(|s| !path.eq_ignore_ascii_case(s));
    let decision = match (&p.manifest, &installed) {
        (Some(m), _) => {
            let inst_files: Vec<proto::UpgradeFile> = installed
                .as_ref()
                .map(|i| i.files.iter().filter(|f| not_self(&f.path)).cloned().collect())
                .unwrap_or_default();
            let new_files: Vec<proto::UpgradeFile> = m.files.iter().filter(|f| not_self(&f.path)).cloned().collect();
            let disk = store::disk_hashes(&p.root, &inst_files);
            store::decide(&inst_files, &new_files, &disk, &p.overwrite_modified)
        }
        (None, _) => {
            // 换回：文件清单从日志推（`last_committed_upgrade`），不需要再判
            store::Decision::default()
        }
    };
    let needs_stop = p.kind == proto::JobKindName::Rollback || store::needs_stop(&decision);
    if needs_stop && services_running && snap0.services.iter().any(|s| s.enabled && s.state == proto::SvcState::Stopped && s.pid == 0) {
        return refuse("启用的服务只有部分在运行；整包操作无法原样恢复这组服务。请先明确全部启动或全部停止，未改文件");
    }
    if let Some(manifest) = p.manifest.as_ref()
        && let Err(why) = upgrade_archive::check_files(&p.root, manifest, &decision)
    {
        return refuse(&why);
    }
    if p.kind == proto::JobKindName::Upgrade && decision.nothing_to_do() {
        let msg = "没有要换的文件：这一版和装的一样".to_string();
        say(env, &mut lines, msg.clone());
        return Outcome { report: report_of(p, &pre_id, started_at, proto::UpgradeOutcome::NothingToDo, proto::failed_step::NONE, msg, false, None, 0, 0, 0, vec![], vec![]), lines, cancelled: false };
    }

    // 要换上去的内容得都在内容库里。交清单时盘上已经有的内容不收（设计 4.4），之后文件又被人动过的话，
    // 这里判出来要换的就可能多出几个：不齐就停在这儿，什么都没动——比停了服务、换到一半才发现好。
    if p.kind == proto::JobKindName::Upgrade
        && let Some(m) = &p.manifest
    {
        let lacking = lacking_content(&p.root, m, &decision);
        if !lacking.is_empty() {
            let shown: Vec<&str> = lacking.iter().take(3).map(String::as_str).collect();
            let more = if lacking.len() > shown.len() { format!(" 等 {} 份", lacking.len()) } else { String::new() };
            let msg = format!(
                "要换上去的内容不齐：内容库里缺 {}{more}。多半是交清单之后这台的文件又变了；什么都没动，重新升级一次就行",
                shown.join("、")
            );
            say(env, &mut lines, msg.clone());
            return Outcome { report: report_of(p, &pre_id, started_at, proto::UpgradeOutcome::Failed, proto::failed_step::PREFLIGHT, msg, false, None, 0, 0, 0, vec![], vec![]), lines, cancelled: false };
        }
    }

    // 在第一次有副作用之前选定唯一的备份；中断恢复只允许继续同一份。
    let rollback_target = if p.kind == proto::JobKindName::Rollback {
        let Some(target) = apply::last_committed_upgrade(&p.root) else { return refuse("没有能换回去的备份；未停服、未改文件") };
        Some(target)
    } else { None };

    if apply::list_applied(&p.root).iter().any(|a| !a.finished() && !a.read().is_empty()) {
        return refuse("仍有未收尾的升降级日志；请先恢复或核对，不覆盖备份");
    }

    let archive = match upgrade_archive::configured(&p.root) {
        Err(why) => return refuse(&why),
        Ok(true) if needs_stop => {
            if !services_running {
                return refuse("请先启动站点以核对归档，或先明确关闭归档再离线操作");
            }
            if let Some(target) = &rollback_target {
                let backup = target.backup_dir();
                if backup.join("release.json").exists()
                    && !store::installed_manifest(&backup).is_some_and(|m|
                        m.files.iter().any(|f| f.path == "bin/duckdb/duckdb.dll")
                        && m.files.iter().any(|f| f.path == "bin/duckdb/ducklake.duckdb_extension"))
                {
                    return refuse("旧包没有可核实的归档运行库，请先停用历史归档再回退");
                }
            }
            match env.archive(true) {
                Ok(before) => Some(before),
                Err(why) => return refuse(&why),
            }
        }
        Ok(_) => None,
    };

    // 应用目录
    let seq = apply::next_seq(&p.root);
    let applied_id = format!("{seq:04}-{}", p.session);
    let applied = match Applied::create(&p.root, seq, &p.session) {
        Ok(a) => a,
        Err(e) => {
            let msg = format!("建应用目录失败：{e}");
            say(env, &mut lines, msg.clone());
            return Outcome { report: report_of(p, &applied_id, started_at, proto::UpgradeOutcome::Failed, proto::failed_step::PREFLIGHT, msg, false, None, 0, 0, 0, vec![], vec![]), lines, cancelled: false };
        }
    };
    let mut journal_begin = JournalLine {
        op: apply::op::BEGIN.into(),
        kind: p.kind.as_str().into(),
        session: p.session.clone(),
        rollback_target: rollback_target.as_ref().and_then(|a| a.dir.file_name()).and_then(|n| n.to_str()).unwrap_or_default().into(),
        services_running,
        queue_paused: queue_paused.unwrap_or(false),
        queue_state_known: Some(queue_paused.is_some()),
        needs_stop: Some(needs_stop),
        archive: archive.clone(),
        ..Default::default()
    };
    journal_begin.at = started_at.clone();
    if let Err(e) = applied.append(journal_begin) {
        let msg = format!("写换文件日志失败：{e}。什么都没动");
        say(env, &mut lines, msg.clone());
        return Outcome { report: report_of(p, &applied_id, started_at, proto::UpgradeOutcome::Failed, proto::failed_step::PREFLIGHT, msg, false, None, 0, 0, 0, vec![], vec![]), lines, cancelled: false };
    }

    let mut downtime: Option<Instant> = None;

    // ── 2. 要停服务时：先关增量同步，再等后端空下来 ──
    if needs_stop && services_running {
        env.set_cancellable(true);
        if queue_paused == Some(false) {
            match env.set_increments(false) {
                Some(true) => say(env, &mut lines, "先把增量同步关上（升级完会恢复成原来的样子）".into()),
                _ => say(env, &mut lines, "增量同步没关成：继续（后端可能还有活）".into()),
            }
        }
        if env.is_cancelled() {
            env.set_cancellable(false);
            restore_increments(env, queue_paused);
            let text = "已取消升级（等待后端空闲阶段取消，尚未停止服务，已恢复增量同步）".to_string();
            let _ = applied.append(JournalLine { op: apply::op::ABORTED.into(), why: text.clone(), ..Default::default() });
            say(env, &mut lines, text.clone());
            let report = report_of(p, &applied_id, started_at, proto::UpgradeOutcome::Failed, proto::failed_step::WAIT_IDLE, text, false, None, 0, 0, 0, vec![], vec![]);
            return Outcome { report, lines, cancelled: true };
        }
        let stop = match wait_idle(env, p.wait_idle_secs, p.ignore_unhealthy) {
            WaitIdle::Ready(stop) => stop,
            WaitIdle::Cancelled => {
                restore_increments(env, queue_paused);
                let text = "已取消升级（等待后端空闲阶段取消，尚未停止服务，已恢复增量同步）".to_string();
                let _ = applied.append(JournalLine { op: apply::op::ABORTED.into(), why: text.clone(), ..Default::default() });
                say(env, &mut lines, text.clone());
                let report = report_of(p, &applied_id, started_at, proto::UpgradeOutcome::Failed, proto::failed_step::WAIT_IDLE, text, false, None, 0, 0, 0, vec![], vec![]);
                return Outcome { report, lines, cancelled: true };
            }
            WaitIdle::Busy(msg) => {
                // 等不到：把增量同步恢复成原样，什么都没动
                restore_increments(env, queue_paused);
                let text = format!("后端一直在忙（{msg}），没动手");
                let _ = applied.append(JournalLine { op: apply::op::ABORTED.into(), why: text.clone(), ..Default::default() });
                say(env, &mut lines, text.clone());
                return Outcome { report: report_of(p, &applied_id, started_at, proto::UpgradeOutcome::Failed, proto::failed_step::WAIT_IDLE, text, false, None, 0, 0, 0, vec![], vec![]), lines, cancelled: false };
            }
        };
        let down_args: &[&str] = match &stop {
            Stop::Plain => {
                say(env, &mut lines, "后端空下来了".into());
                &["down"]
            }
            Stop::ForceQueued(queued) => {
                say(
                    env,
                    &mut lines,
                    format!("后端空下来了，只剩暂停着的队列里排着、还没开始跑的行（{queued}）：stack down 把它们算作忙、会拒停，所以带 -Force 停。这些行不会丢，后端起来以后照库里的记录重新排上"),
                );
                &["down", "-Force"]
            }
        };

        if let Some(before) = &archive
            && let Err(why) = env.archive(true).and_then(|now| before.verify(&now))
        {
            restore_increments(env, queue_paused);
            let _ = applied.append(JournalLine { op: apply::op::ABORTED.into(), why: why.clone(), ..Default::default() });
            return refuse(&why);
        }

        // ── 3. 停 ──
        let stop_began = Instant::now();
        let down = env.stack(down_args, &mut |l| {
            env.line(l);
            lines.push(l.to_string());
        });
        let down_failed = match &down {
            Ok(r) if r.ok() => None,
            Ok(r) => Some(format!("stack down 退出码 {}（{}）", r.code, r.reason())),
            Err(e) => Some(format!("{e:#}")),
        };
        if let Some(why) = down_failed {
            if matches!(&down, Ok(r) if r.code == stack_cli::DOWN_REFUSED_BUSY) {
                // 拒停在动任何一个服务之前：什么都没停，也就不用拉起来
                restore_increments(env, queue_paused);
                let text = format!("没停服务：{why}。什么都没换，服务一直在跑");
                let _ = applied.append(JournalLine { op: apply::op::ABORTED.into(), why: text.clone(), ..Default::default() });
                say(env, &mut lines, text.clone());
                let mut report = report_of(p, &applied_id, started_at, proto::UpgradeOutcome::Failed, proto::failed_step::DOWN, text, false, None, 0, 0, 0, vec![], vec![]);
                report.from = installed.as_ref().and_then(|i| i.release.clone());
                if let Err(e) = apply::append_history(&p.root, &report) {
                    say(env, &mut lines, format!("写升级历史失败：{e}"));
                }
                return Outcome { report, lines, cancelled: false };
            }
            // 文件一个都没换。但 `stack down` 是一个一个停的，报错之前可能已经停掉了几个：
            // 升级前服务在跑，就先把它们拉回来再报失败，不能把机器留在停了一半的样子（不变量 4）。
            say(env, &mut lines, format!("停不下来：{why}。什么都没换，把可能已经停掉的服务重新拉起来"));
            let restored = start_and_check(p, env, &mut lines, false);
            // 停服时长是「从开始停到检查通过」：服务确实回来了才有
            let downtime_ms = restored.is_ok().then(|| stop_began.elapsed().as_millis() as u64);
            restore_increments(env, queue_paused);
            let text = match &restored {
                Ok(()) => format!("停不下来：{why}。什么都没换，服务已经恢复运行、检查通过"),
                Err(e) => format!("停不下来：{why}。什么都没换；服务没能恢复运行（{e}），可能有停着的，要人处理"),
            };
            // 服务拉完才写收尾：在这之前代理被结束的话，下次启动的崩溃恢复会接着把服务拉起来
            let _ = applied.append(JournalLine { op: apply::op::ABORTED.into(), why: text.clone(), ..Default::default() });
            say(env, &mut lines, text.clone());
            let mut report = report_of(p, &applied_id, started_at, proto::UpgradeOutcome::Failed, proto::failed_step::DOWN, text, true, downtime_ms, 0, 0, 0, vec![], vec![]);
            report.from = installed.as_ref().and_then(|i| i.release.clone());
            // 动过服务了，这次失败要落历史：面板的「上一次结果」靠它
            if let Err(e) = apply::append_history(&p.root, &report) {
                say(env, &mut lines, format!("写升级历史失败：{e}"));
            }
            return Outcome { report, lines, cancelled: false };
        }
        downtime = Some(stop_began);
        say(env, &mut lines, "服务停了".into());
        if let Err(e) = applied.append(JournalLine { op: apply::op::STOPPED.into(), ..Default::default() }) {
            say(env, &mut lines, format!("写日志失败（stopped）：{e}"));
        }
    }

    // ── 4. 换文件 ──
    // broker 跟服务不是一路，但换文件会换到 bin\mosquitto：先停进程，换完再按 desired 拉起。
    env.quiesce_broker();
    let swap: Result<u32, String> = if let Some(target) = &rollback_target {
        applied.append(JournalLine { op: apply::op::ROLLBACK_BEGIN.into(), ..Default::default() })
            .map_err(|e| format!("无法记录开始换回的阶段：{e}"))
            .and_then(|_| do_rollback(&p.root, target, &mut lines))
    } else {
        do_upgrade(p, env, &mut lines, &applied, &decision).map(|()| 0)
    };
    let restored_on_rollback = match swap {
        Ok(n) => n,
        Err(msg) => {
            if p.kind == proto::JobKindName::Rollback {
                env.resume_broker();
                // 有可能只恢复了部分文件：不要启动混合版本，也不要写终态或改选另一个备份。
                let text = format!("回滚换文件没成功：{msg}。保留日志与指定备份，待恢复；未宣告服务已恢复");
                say(env, &mut lines, text.clone());
                let downtime_ms = downtime.map(|t| t.elapsed().as_millis() as u64);
                let mut report = report_of(p, &applied_id, started_at, proto::UpgradeOutcome::Failed, proto::failed_step::SWAP, text, downtime.is_some(), downtime_ms, 0, 0, 0, vec![], vec![]);
                report.from = installed.as_ref().and_then(|i| i.release.clone());
                if let Err(e) = apply::append_history(&p.root, &report) {
                    say(env, &mut lines, format!("写升级历史失败：{e}"));
                }
                return Outcome { report, lines, cancelled: false };
            }
            // 换文件中途失败：先换回
            let (restored, errs) = apply::rollback(&p.root, &applied);
            env.resume_broker();
            if let Err(e) = applied.append(JournalLine { op: apply::op::ROLLBACK_BEGIN.into(), why: msg.clone(), ..Default::default() }) {
                say(env, &mut lines, format!("写日志失败（rollback_begin）：{e}"));
            }
            let mut recover_ok = errs.is_empty();
            if recover_ok && services_running {
                recover_ok = restart_and_check(p, env, &mut lines)
                    && verify_recovery(&applied, env, &mut lines) && restore_increments(env, queue_paused);
            }
            if let Err(e) = applied.append(JournalLine { op: apply::op::ROLLED_BACK.into(), ok: recover_ok, ..Default::default() }) {
                recover_ok = false;
                say(env, &mut lines, format!("无法确认恢复日志落盘：{e}"));
            }
            let outcome = if recover_ok { proto::UpgradeOutcome::RolledBack } else { proto::UpgradeOutcome::Failed };
            let text = if recover_ok {
                format!("已换回：{msg}（恢复 {restored} 个文件）")
            } else {
                format!("没能恢复成升级前的样子：{msg}；换回时出错：{}", errs.join("；"))
            };
            say(env, &mut lines, text.clone());
            let downtime_ms = downtime.map(|t| t.elapsed().as_millis() as u64);
            let mut report = report_of(p, &applied_id, started_at, outcome, proto::failed_step::SWAP, text, downtime.is_some(), downtime_ms, 0, 0, 0, vec![], vec![]);
            report.from = installed.as_ref().and_then(|i| i.release.clone());
            report.to = p.manifest.as_ref().and_then(|m| m.release.clone());
            report.rollback = Some(proto::UpgradeRollbackResult {
                ok: recover_ok,
                message: if recover_ok { format!("已换回旧文件（恢复 {restored} 个）") } else { format!("换回没成：{}", errs.join("；")) },
            });
            // 换文件失败也要落历史：面板的「上一次结果」靠它，不然这条失败在界面上不存在
            if let Err(e) = apply::append_history(&p.root, &report) {
                say(env, &mut lines, format!("写升级历史失败：{e}"));
            }
            return Outcome { report, lines, cancelled: false };
        }
    };

    // 换了几个
    let (added, replaced, deleted) = if p.kind == proto::JobKindName::Rollback {
        (0, restored_on_rollback, 0)
    } else {
        (decision.add.len() as u32, decision.replace.len() as u32, decision.delete.len() as u32)
    };
    if let Err(e) = applied.append(JournalLine { op: apply::op::SWAPPED.into(), ..Default::default() }) {
        say(env, &mut lines, format!("写日志失败（swapped）：{e}"));
    }
    say(env, &mut lines, format!("文件换完：新增 {added}、替换 {replaced}、删除 {deleted}"));
    env.resume_broker();

    // ── 5. 起 ──
    if needs_stop && services_running {
        match env.stack(&["up", "-NoInit"], &mut |l| {
            env.line(l);
            lines.push(l.to_string());
        }) {
            Ok(r) if r.ok() => say(env, &mut lines, "服务起来了".into()),
            Ok(r) => {
                let why = format!("起不来：stack up 退出码 {}（{}）", r.code, r.reason());
                if p.kind == proto::JobKindName::Rollback {
                    return rollback_failed_after_swap(p, env, &mut lines, &applied, &applied_id, queue_paused, downtime, proto::failed_step::UP, why);
                }
                return rollback_and_report(p, env, &mut lines, applied, &applied_id, services_running, queue_paused, downtime, proto::failed_step::UP, why);
            }
            Err(e) => {
                let why = format!("起不来：{e:#}");
                if p.kind == proto::JobKindName::Rollback {
                    return rollback_failed_after_swap(p, env, &mut lines, &applied, &applied_id, queue_paused, downtime, proto::failed_step::UP, why);
                }
                return rollback_and_report(p, env, &mut lines, applied, &applied_id, services_running, queue_paused, downtime, proto::failed_step::UP, why);
            }
        }
        if let Err(e) = applied.append(JournalLine { op: apply::op::STARTED.into(), ..Default::default() }) {
            say(env, &mut lines, format!("写日志失败（started）：{e}"));
        }
    }

    // ── 6. 检查 ──
    let mut check = check_services(p, env, needs_stop && services_running);
    if let Some(before) = &archive
        && !matches!(check, Check::Unhealthy(_))
        && let Err(why) = env.archive(false).and_then(|now| before.verify(&now))
    {
        check = Check::Unhealthy(why);
    }
    match check {
        Check::Ok => {}
        Check::Unhealthy(why) => {
            let msg = format!("检查没过：{why}");
            if p.kind == proto::JobKindName::Rollback {
                return rollback_failed_after_swap(p, env, &mut lines, &applied, &applied_id, queue_paused, downtime, proto::failed_step::CHECK, msg);
            }
            return rollback_and_report(p, env, &mut lines, applied, &applied_id, services_running, queue_paused, downtime, proto::failed_step::CHECK, msg);
        }
        Check::Storage(why) => {
            if !p.allow_storage_rebuild {
                let msg = format!("这一版要重建库（{why}），没装；要装请勾上「新版要重建库也照装」");
                if p.kind == proto::JobKindName::Rollback {
                    return rollback_failed_after_swap(p, env, &mut lines, &applied, &applied_id, queue_paused, downtime, proto::failed_step::STORAGE, msg);
                }
                return rollback_and_report(
                    p,
                    env,
                    &mut lines,
                    applied,
                    &applied_id,
                    services_running,
                    queue_paused,
                    downtime,
                    proto::failed_step::STORAGE,
                    msg,
                );
            }
            say(env, &mut lines, format!("库版本对不上（{why}），按 allow_storage_rebuild 留下新版；之后照「升级数据库」走"));
        }
    }

    // ── 7. commit ──
    if needs_stop && services_running && !restore_increments(env, queue_paused) {
        let text = "文件已处理，但未确认增量同步恢复；保留日志与备份，不标记成功".to_string();
        say(env, &mut lines, text.clone());
        return Outcome { report: report_of(p, &applied_id, started_at, proto::UpgradeOutcome::Failed, proto::failed_step::CHECK, text, true, downtime.map(|t| t.elapsed().as_millis() as u64), added, replaced, deleted, vec![], vec![]), lines, cancelled: false };
    }
    if let Err(e) = commit(&applied) {
        let text = format!("无法确认最终提交日志已落盘（{e}）；不标记成功、不清理备份，需核对恢复结果");
        say(env, &mut lines, text.clone());
        let report = report_of(p, &applied_id, started_at, proto::UpgradeOutcome::Failed, "commit", text, downtime.is_some(), downtime.map(|t| t.elapsed().as_millis() as u64), added, replaced, deleted, vec![], vec![]);
        if let Err(e) = apply::append_history(&p.root, &report) { env.line(&format!("写失败报告失败：{e}")); }
        return Outcome { report, lines, cancelled: false };
    }
    let downtime_ms = downtime.map(|t| t.elapsed().as_millis() as u64);
    let kept = decision.kept_modified.clone();
    let conflicts = decision.conflicts.clone();
    let text = format!(
        "{}完成：换了 {} 个文件{}",
        if p.kind == proto::JobKindName::Rollback { "回到上一版" } else { "升级" },
        added + replaced + deleted,
        match downtime_ms {
            Some(ms) => format!("，服务停了 {:.0} 秒", ms as f64 / 1000.0),
            // 换的是要停服务才能换的文件，赶上服务本来就停着：没停、没起，也就没检查。照实写（设计 5.3），
            // 不能写成「没停服务」——那是说这次不用停、服务一直在跑。
            None if needs_stop => "；服务原来就停着，没有起，也没有检查，换上去的程序要等服务启动以后才知道正不正常".into(),
            None => "，没停服务".into(),
        }
    );
    say(env, &mut lines, text.clone());
    let mut report = report_of(p, &applied_id, started_at, proto::UpgradeOutcome::Ok, proto::failed_step::NONE, text, downtime.is_some(), downtime_ms, added, replaced, deleted, kept, conflicts);
    report.from = installed.as_ref().and_then(|i| i.release.clone());
    report.to = p.manifest.as_ref().and_then(|m| m.release.clone());
    if let Err(e) = apply::append_history(&p.root, &report) {
        say(env, &mut lines, format!("写升级历史失败：{e}"));
    }
    let removed = apply::prune_backups(&p.root, p.keep_backups);
    if !removed.is_empty() {
        say(env, &mut lines, format!("清掉 {} 份更早的备份", removed.len()));
    }
    let _ = t0;
    Outcome { report, lines, cancelled: false }
}

/// 换文件要用的内容（[`store::swap_blobs`]）里，内容库还缺哪些：返回它们对应的路径（`release.json` 就写文件名）。
fn lacking_content(root: &Path, m: &proto::UpgradeManifest, decision: &store::Decision) -> Vec<String> {
    let on_disk = store::release_json_sha256(root);
    let mut out = Vec::new();
    for (sha, bytes) in store::swap_blobs(m, decision, on_disk.as_deref()) {
        if store::blob_len(root, &sha) == Some(bytes) {
            continue;
        }
        out.push(m.files.iter().find(|f| f.sha256 == sha).map(|f| f.path.clone()).unwrap_or_else(|| "release.json".to_string()));
    }
    out.sort();
    out
}

/// 换文件（`upgrade`）：add / replace / delete / conflict。
fn do_upgrade(p: &Plan, env: &dyn Env, lines: &mut Vec<String>, applied: &Applied, decision: &store::Decision) -> Result<(), String> {
    let Some(m) = &p.manifest else { return Err("没有清单".into()) };
    let by_path: std::collections::HashMap<&str, &proto::UpgradeFile> = m.files.iter().map(|f| (f.path.as_str(), f)).collect();
    // 每份内容要被用几次：最后一次用挪，前面复制。冲突另存的那一份也算一次（它排在最后、用的是复制），
    // 免得同一份内容先被挪走、轮到另存时找不到。
    let mut uses: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for path in decision.add.iter().chain(decision.replace.iter()).chain(decision.conflicts.iter()) {
        if let Some(f) = by_path.get(path.as_str()) {
            *uses.entry(f.sha256.as_str()).or_insert(0) += 1;
        }
    }
    // 代理 exe 自更新时还要从内容库取它那一份（`upgrade_http::perform_agent_self_update`）：包里要是也带着同一份内容，这里不能挪走
    if let Some(a) = &m.agent
        && let Some(n) = uses.get_mut(a.sha256.as_str())
    {
        *n += 1;
    }

    for path in &decision.delete {
        apply::delete_file(&p.root, applied, path)?;
        lines.push(format!("删掉 {path}（挪进备份）"));
    }
    for path in &decision.replace {
        let f = by_path.get(path.as_str()).ok_or_else(|| format!("{path} 不在清单里"))?;
        let last = {
            let n = uses.get_mut(f.sha256.as_str()).ok_or("计数丢了")?;
            *n -= 1;
            *n == 0
        };
        apply::replace_file(&p.root, applied, path, &f.sha256, last)?;
        lines.push(format!("换掉 {path}"));
    }
    if env.mock_fail_step() == Some("swap") {
        return Err("模拟换文件中途失败（mock_upgrade_fail = swap）".into());
    }
    for path in &decision.add {
        let f = by_path.get(path.as_str()).ok_or_else(|| format!("{path} 不在清单里"))?;
        let last = {
            let n = uses.get_mut(f.sha256.as_str()).ok_or("计数丢了")?;
            *n -= 1;
            *n == 0
        };
        apply::replace_file(&p.root, applied, path, &f.sha256, last)?;
        lines.push(format!("放上 {path}"));
    }
    for path in &decision.conflicts {
        let f = by_path.get(path.as_str()).ok_or_else(|| format!("{path} 不在清单里"))?;
        apply::save_conflict(&p.root, applied, path, &f.sha256)?;
        lines.push(format!("{path} 本机改过，留着本机的；新版另存一份"));
    }
    // release.json 最后放；盘上已经是这一份就不用换（交清单时也没收它的内容，见设计 4.4）
    if let Some(rj) = &m.release_json {
        if store::release_json_sha256(&p.root).as_deref() == Some(rj.sha256.as_str()) {
            lines.push("release.json 已经是这一版，不用换".into());
        } else {
            let rj_last = m.agent.as_ref().is_none_or(|a| a.sha256 != rj.sha256);
            apply::replace_release_json(&p.root, applied, &rj.sha256, rj_last)?;
            lines.push("换了 release.json".into());
        }
    }
    Ok(())
}

/// 换回（`rollback` 任务）：照最近一次成功的升级的日志倒着做，并在旧升级目录写入 `ROLLED_BACK` 标记。
fn do_rollback(root: &Path, prev: &Applied, lines: &mut Vec<String>) -> Result<u32, String> {
    // 文件已恢复、运行态尚未收尾：不要再次操作文件或消费其他备份。
    if prev.is_rolled_back() { return Ok(0) }
    let (restored, errs) = apply::rollback(root, prev);
    lines.push(format!("照 {} 的日志换回：恢复 {restored} 个文件", prev.dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()));
    if !errs.is_empty() {
        return Err(format!("换回时有 {} 个文件没成：{}", errs.len(), errs.join("；")));
    }
    if let Err(e) = prev.mark_rolled_back() {
        return Err(format!("写回滚标记失败：{e}"));
    }
    Ok(restored)
}

/// `Rollback` 换回文件后在 `up` / `check` / `storage` 失败：停在旧版、恢复增量同步、不伪造「恢复 0 个文件」或 `RolledBack`。
#[allow(clippy::too_many_arguments)]
fn rollback_failed_after_swap(
    p: &Plan,
    env: &dyn Env,
    lines: &mut Vec<String>,
    applied: &Applied,
    applied_id: &str,
    queue_paused: Option<bool>,
    downtime: Option<Instant>,
    step: &str,
    why: String,
) -> Outcome {
    restore_increments(env, queue_paused);
    let text = format!("回到上一版已还原旧文件，但{why}；按策略停在旧版不反复切换，请人工排查");
    env.line(&text);
    lines.push(text.clone());
    let _ = applied.append(JournalLine { op: apply::op::ABORTED.into(), why: text.clone(), ..Default::default() });
    let downtime_ms = downtime.map(|t| t.elapsed().as_millis() as u64);
    let mut report = report_of(p, applied_id, applied.started_at(), proto::UpgradeOutcome::Failed, step, text, downtime.is_some(), downtime_ms, 0, 0, 0, vec![], vec![]);
    report.rollback = None;
    if let Err(e) = apply::append_history(&p.root, &report) {
        env.line(&format!("写升级历史失败：{e}"));
    }
    Outcome { report, lines: lines.clone(), cancelled: false }
}

/// 换回 + 起服务 + 再检查 + 写报告（`up` / 检查没过时走这里）。
#[allow(clippy::too_many_arguments)]
fn rollback_and_report(
    p: &Plan,
    env: &dyn Env,
    lines: &mut Vec<String>,
    applied: Applied,
    applied_id: &str,
    services_running: bool,
    queue_paused: Option<bool>,
    downtime: Option<Instant>,
    step: &str,
    why: String,
) -> Outcome {
    env.line(&why);
    lines.push(why.clone());
    let _ = applied.append(JournalLine { op: apply::op::ROLLBACK_BEGIN.into(), why: why.clone(), ..Default::default() });
    // Windows keeps the loaded backend and DLL open. Never swap underneath the new writer.
    let archive = applied.read().first().is_some_and(|j| j.archive.is_some());
    let safe = !archive || !services_running || env.stack(&["down"], &mut |l| env.line(l)).is_ok_and(|r| r.ok());
    let (restored, errs) = if safe {
        env.quiesce_broker();
        let result = apply::rollback(&p.root, &applied);
        env.resume_broker();
        result
    } else {
        (0, vec!["无法安全停止归档站点，保留日志与备份，未替换运行中的程序".into()])
    };
    let mut recover_ok = errs.is_empty();
    if recover_ok && services_running {
        recover_ok = restart_and_check(p, env, lines)
            && verify_recovery(&applied, env, lines) && restore_increments(env, queue_paused);
    }
    if let Err(e) = applied.append(JournalLine { op: apply::op::ROLLED_BACK.into(), ok: recover_ok, ..Default::default() }) {
        recover_ok = false;
        lines.push(format!("无法确认恢复日志落盘：{e}"));
    }
    let text = if recover_ok {
        format!("已换回：{why}（恢复 {restored} 个文件，服务已恢复）")
    } else {
        format!("没能恢复成升级前的样子：{why}；换回时出错：{}", errs.join("；"))
    };
    env.line(&text);
    lines.push(text.clone());
    let outcome = if recover_ok { proto::UpgradeOutcome::RolledBack } else { proto::UpgradeOutcome::Failed };
    let downtime_ms = downtime.map(|t| t.elapsed().as_millis() as u64);
    let mut report = report_of(p, applied_id, String::new(), outcome, step, text, downtime.is_some(), downtime_ms, 0, 0, 0, vec![], vec![]);
    report.started_at = applied.started_at();
    report.rollback = Some(proto::UpgradeRollbackResult { ok: recover_ok, message: if recover_ok { "已换回旧文件并恢复服务".into() } else { "换回没成".into() } });
    if let Err(e) = apply::append_history(&p.root, &report) {
        env.line(&format!("写升级历史失败：{e}"));
    }
    Outcome { report, lines: lines.clone(), cancelled: false }
}

fn verify_recovery(applied: &Applied, env: &dyn Env, lines: &mut Vec<String>) -> bool {
    let Some(first) = applied.read().into_iter().next() else { return false };
    let Some(before) = first.archive else { return true };
    match env.archive(false).and_then(|now| before.verify(&now)) {
        Ok(()) => true,
        Err(error) => {
            lines.push(format!("回退后归档未恢复：{error}"));
            false
        }
    }
}

/// 把服务拉起来再检查一遍（换回之后用）。返回成没成。
fn restart_and_check(p: &Plan, env: &dyn Env, lines: &mut Vec<String>) -> bool {
    match env.stack(&["up", "-NoInit"], &mut |l| {
        env.line(l);
        lines.push(l.to_string());
    }) {
        Ok(r) if r.ok() => {}
        Ok(r) => {
            lines.push(format!("换回后服务没起来：stack up 退出码 {}（{}）", r.code, r.reason()));
            return false;
        }
        Err(e) => {
            lines.push(format!("换回后起不了服务：{e:#}"));
            return false;
        }
    }
    matches!(check_services(p, env, true), Check::Ok | Check::Storage(_))
}

/// 把服务拉起来再检查一遍（`down` 没成之后用）。没成时说出卡在哪。
///
/// 和 `restart_and_check` 一个标准：库版本对不上不算没起来（升级前就是这样）。
fn start_and_check(p: &Plan, env: &dyn Env, lines: &mut Vec<String>, strict: bool) -> Result<(), String> {
    match env.stack(&["up", "-NoInit"], &mut |l| {
        env.line(l);
        lines.push(l.to_string());
    }) {
        Ok(r) if r.ok() => {}
        Ok(r) => return Err(format!("stack up 退出码 {}（{}）", r.code, r.reason())),
        Err(e) => return Err(format!("{e:#}")),
    }
    match check_services(p, env, true) {
        Check::Ok => Ok(()),
        Check::Storage(why) if strict => Err(format!("服务起来但存储状态不匹配：{why}")),
        Check::Storage(_) => Ok(()),
        Check::Unhealthy(why) => Err(format!("起来以后检查没过：{why}")),
    }
}

/// 停服务时怎么叫 `stack down`。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Stop {
    Plain,
    /// 后端手上只剩暂停着的队列里排着、还没开始跑的行（`stack down` 会列出来的原话）：`down` 把它们算作忙，
    /// 不带 `-Force` 就拒停；可队列停着，它们等多久也不会跑完。这时停后端打断不了任何正在做的事。
    ForceQueued(String),
}

enum WaitIdle {
    Ready(Stop),
    Busy(String),
    Cancelled,
}

struct CancelGuard<'a>(&'a dyn Env);
impl Drop for CancelGuard<'_> {
    fn drop(&mut self) {
        self.0.set_cancellable(false);
    }
}

/// 快照说后端闲下来以后，每隔这么多轮（一轮 250 毫秒）才再问一次 [`Env::backend_busy`]：问一次要起一个 PowerShell。
const ASK_BUSY_EVERY_ROUNDS: u32 = 20;

/// 等后端空下来。支持 `ignore_unhealthy` 与安全取消。
///
/// 快照（后端健康、工作线程闲了一会儿）看不到队列里排着的行，`stack down` 却把它们算作忙：快照说闲了以后，
/// 再问和 `down` 一样的那一句（[`Env::backend_busy`]），问不了就只看快照。
fn wait_idle(env: &dyn Env, secs: u32, ignore_unhealthy: bool) -> WaitIdle {
    env.set_cancellable(true);
    let _guard = CancelGuard(env);
    let deadline = Instant::now() + Duration::from_secs(secs.max(1) as u64);
    let mut ask_in = 0u32;
    let mut busy_why: Option<String> = None;
    loop {
        if env.is_cancelled() {
            return WaitIdle::Cancelled;
        }
        let Some(s) = env.snapshot() else {
            return WaitIdle::Busy("等待期间失去最新服务状态，未确认空闲".into());
        };
        let backend = s.backend.as_ref();
        let backend_ok = backend.is_some_and(|b| b.status == "ok");
        if !backend_ok && ignore_unhealthy {
            return WaitIdle::Ready(Stop::Plain);
        }
        let idle = backend.is_none_or(|b| b.worker_idle_secs > 0);
        if backend_ok && idle {
            if ask_in == 0 {
                ask_in = ASK_BUSY_EVERY_ROUNDS;
                let Some(busy) = env.backend_busy() else { return WaitIdle::Ready(Stop::Plain) };
                if busy.known && busy.reasons.is_empty() {
                    return WaitIdle::Ready(Stop::Plain);
                }
                if busy.only_queued() && backend.is_some_and(|b| b.queue_paused) {
                    return WaitIdle::Ready(Stop::ForceQueued(busy.reasons.join("；")));
                }
                busy_why = Some(busy_reason(&busy));
            }
            ask_in -= 1;
        }
        if Instant::now() >= deadline {
            let why = busy_why
                .or_else(|| env.snapshot().and_then(|s| s.backend.map(|b| format!("后端 {} 秒没闲下来", b.worker_idle_secs))))
                .unwrap_or_else(|| "后端一直不闲".into());
            return WaitIdle::Busy(why);
        }
        env.sleep(Duration::from_millis(250));
    }
}

/// 等不到时怎么说后端在忙什么：`stack down` 拒停时会列的那几句；库里的版本记录还没写上的话也说出来（那时不带 `-Force`）。
fn busy_reason(busy: &stack_cli::BusyCheck) -> String {
    if !busy.known {
        return "后端的接口没有应答，判断不了它是不是正在写东西".into();
    }
    let mut why = busy.reasons.join("；");
    if busy.no_record {
        why.push_str("；库里的版本记录还没有写上（这时候停后端，之后它不会补写，rs-server 会起不来）");
    }
    why
}

/// 检查：每个启用的服务都在跑且 `ok`，后端自报健康 `ok`，库版本对得上。
///
/// 「连续两份」用 `check_secs` 里的两次采样实现（间隔 3 秒），不依赖面板的节奏。
///
/// 必备数据（SYST 等，ADR-110）：后端每次启动都要先把它们入到文件的最新会话。后端报了这一格、结论还是「在入库」时
/// 不判——健康状态说的还不是最后的样子，接着等；结论是「没有全部入库」时不算通过，原因用后端给的那一句。老后端
/// 不报这一格，照原来的判。
fn check_services(p: &Plan, env: &dyn Env, expect_running: bool) -> Check {
    if !expect_running {
        return Check::Ok;
    }
    let deadline = Instant::now() + Duration::from_secs(p.check_secs.max(1) as u64);
    let mut last_why = String::new();
    let mut stable = 0;
    let mut logged_essential_skip = false;
    loop {
        if let Some(s) = env.snapshot() {
            let bad: Vec<String> = s.services.iter().filter(|sv| sv.enabled && sv.state != proto::SvcState::Ok).map(|sv| format!("{}（{:?}）", sv.svc.title(), sv.state)).collect();
            let backend = s.backend.as_ref();
            let essential_loading = backend.is_some_and(|b| b.essential_loading());
            let essential_failed = backend.is_some_and(|b| b.essential_failed());
            let only_essential_degraded = essential_failed
                && backend.is_some_and(|b| {
                    b.status == "degraded"
                        && b.degraded_sections.is_empty()
                        && (b.mdb_closure_status.is_empty() || b.mdb_closure_status == "ok")
                });
            let backend_ok = backend.is_some_and(|b| b.status == "ok" || only_essential_degraded);
            let storage_ok = backend.map(|b| b.storage_caught_up).unwrap_or(true);
            if essential_failed && !logged_essential_skip {
                let reason = backend.map(|b| b.essential_reason.as_str()).filter(|r| !r.is_empty()).unwrap_or("后端没有给出原因");
                env.line(&format!("⚠ 必备数据部分入库失败（已跳过并记录日志，不阻断部署）：{reason}"));
                logged_essential_skip = true;
            }
            if bad.is_empty() && backend_ok && storage_ok && !essential_loading {
                stable += 1;
                if stable >= 2 {
                    return Check::Ok;
                }
            } else {
                stable = 0;
                last_why = if !bad.is_empty() {
                    format!("{} 没起来", bad.join("、"))
                } else if essential_loading {
                    "必备数据（SYST 等）还在入库，没等到结论".into()
                } else if !backend_ok {
                    format!("后端自报健康是 {}", backend.map(|b| b.status.as_str()).unwrap_or("（没有）"))
                } else {
                    "库版本对不上".into()
                };
            }
            if !storage_ok && !p.allow_storage_rebuild {
                // 库版本对不上不是「等一会儿就好」，直接回
                return Check::Storage(last_why);
            }
        }
        if Instant::now() >= deadline {
            return Check::Unhealthy(if last_why.is_empty() { format!("{} 秒内没等到检查通过", p.check_secs) } else { last_why });
        }
        env.sleep(Duration::from_millis(1500));
    }
}

fn restore_increments(env: &dyn Env, was_paused: Option<bool>) -> bool {
    // 只恢复有据可查的状态；未能读取的队列不替操作者切换。
    was_paused.is_none_or(|paused| env.set_increments(!paused) == Some(true))
}

#[allow(clippy::too_many_arguments)]
fn report_of(
    p: &Plan,
    applied_id: &str,
    started_at: String,
    outcome: proto::UpgradeOutcome,
    failed_step: &str,
    message: String,
    stopped_services: bool,
    downtime_ms: Option<u64>,
    added: u32,
    replaced: u32,
    deleted: u32,
    kept_modified: Vec<String>,
    conflicts: Vec<String>,
) -> proto::UpgradeReport {
    proto::UpgradeReport {
        id: applied_id.to_string(),
        kind: p.kind,
        session: p.session.clone(),
        outcome,
        from: None,
        to: p.manifest.as_ref().and_then(|m| m.release.clone()),
        started_at: if started_at.is_empty() { crate::timefmt::now_iso() } else { started_at },
        finished_at: crate::timefmt::now_iso(),
        stopped_services,
        downtime_ms,
        files: proto::UpgradeFileCounts { added, replaced, deleted },
        kept_modified,
        conflicts,
        failed_step: failed_step.to_string(),
        message,
        rollback: None,
        by: p.by.clone(),
        from_ip: p.from_ip.clone(),
        key_id: p.key_id.clone(),
    }
}

/// 崩溃恢复（设计 5.6）：扫一遍 `applied\*\journal.jsonl`，没有结果的照日志换回。
///
/// 返回报告列表——调用方拿去写代理日志、通知。
pub fn recover(root: &Path, env: &dyn Env) -> Vec<proto::UpgradeReport> {
    // 恢复发生在代理刚启动时。读不到状态不等于可离线换程序；只等有限次数，并且绝不强停忙服务。
    fn prepare_files(first: &JournalLine, env: &dyn Env) -> Result<(), String> {
        if first.needs_stop == Some(false) { return Ok(()) }
        let running = (0..24).find_map(|_| {
            let seen = env.snapshot().as_ref().and_then(observed_running);
            if seen.is_none() { env.sleep(Duration::from_millis(500)); }
            seen
        }).ok_or_else(|| "未能核实当前服务状态，未改文件".to_string())?;
        if running {
            if !first.services_running { return Err("原来停着的服务现在在运行；不替操作者停服或换文件".into()) }
            let r = env.stack(&["down"], &mut |l| env.line(l)).map_err(|e| format!("恢复前无法安全停服：{e}"))?;
            if !r.ok() { return Err(format!("恢复前安全停服未通过（{}）；未改文件", r.reason())) }
        }
        Ok(())
    }
    fn restore_runtime(first: &JournalLine, plan: &Plan, env: &dyn Env) -> Result<(), String> {
        if !first.services_running || first.needs_stop == Some(false) { return Ok(()) }
        let mut lines = Vec::new();
        start_and_check(plan, env, &mut lines, true)?;
        if let Some(before) = &first.archive {
            before.verify(&env.archive(false)?)?;
        }
        let paused = (first.queue_state_known != Some(false)).then_some(first.queue_paused);
        if !restore_increments(env, paused) { return Err("不能确认恢复原有增量队列状态".into()) }
        Ok(())
    }
    let mut out = Vec::new();
    for applied in apply::list_applied(root) {
        if applied.finished() {
            continue;
        }
        let lines = applied.read();
        if lines.is_empty() {
            continue;
        }
        let kind = applied.kind();
        let first = lines.first().cloned().unwrap_or_default();
        let plan = Plan {
            root: root.to_path_buf(),
            session: applied.session(),
            kind: proto::JobKindName::Upgrade,
            manifest: None,
            wait_idle_secs: 0,
            allow_storage_rebuild: false,
            ignore_unhealthy: true,
            overwrite_modified: Vec::new(),
            check_secs: 60,
            keep_backups: 2,
            by: "agent".into(),
            from_ip: String::new(),
            key_id: String::new(),
            skip_self_rel: None,
        };
        if kind == proto::JobKindName::Rollback.as_str() {
            let result = (|| -> Result<String, String> {
                let target = apply::pinned_upgrade(root, &first.rollback_target)
                    .ok_or_else(|| "缺少可验证的原始备份 ID；未选择其他备份、未改文件，请人工核对".to_string())?;
                if !lines.iter().any(|l| l.op == apply::op::ROLLBACK_BEGIN) {
                    // 开始换文件前中断。原目标尚未使用，绝不在状态未知时补做换文件。
                    restore_runtime(&first, &plan, env)?;
                    applied.append(JournalLine { op: apply::op::ABORTED.into(), why: "换文件前中断，原有运行态已恢复".into(), ..Default::default() }).map_err(|e| e.to_string())?;
                    return Err("回滚在换文件前中断，已恢复原运行态；备份未消费，请重新发起".into());
                }
                let mut messages = Vec::new();
                let restored = if target.is_rolled_back() { 0 } else {
                    prepare_files(&first, env)?;
                    env.quiesce_broker();
                    let files = do_rollback(root, &target, &mut messages);
                    env.resume_broker();
                    files?
                };
                restore_runtime(&first, &plan, env)?;
                applied.append(JournalLine { op: apply::op::COMMIT.into(), ..Default::default() }).map_err(|e| format!("最终日志未确认落盘：{e}"))?;
                Ok(format!("已接续指定备份 {} 的回滚，这次恢复 {restored} 个文件；{}", first.rollback_target,
                    if first.services_running { "原运行服务已通过健康检查" } else { "原服务已停止，未主动启动" }))
            })();
            let (outcome, message) = match result { Ok(msg) => (proto::UpgradeOutcome::Ok, msg), Err(e) => (proto::UpgradeOutcome::Failed, format!("中断回滚未成功：{e}")) };
            env.line(&message);
            let report = proto::UpgradeReport { id: applied.dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), kind: proto::JobKindName::Rollback, session: applied.session(), outcome, started_at: applied.started_at(), finished_at: crate::timefmt::now_iso(), stopped_services: first.services_running, message, ..Default::default() };
            let _ = apply::append_history(root, &report);
            out.push(report);
            continue;
        }
        // 升级做到一半：换回、恢复服务。broker 同样先停再按 desired 拉起。
        let (restored, mut errors) = match prepare_files(&first, env) {
            Ok(()) => {
                env.quiesce_broker();
                let result = apply::rollback(root, &applied);
                env.resume_broker();
                result
            }
            Err(e) => (0, vec![e]),
        };
        let _ = applied.append(JournalLine { op: apply::op::ROLLBACK_BEGIN.into(), why: "代理中途退出".into(), ..Default::default() });
        if errors.is_empty() && let Err(e) = restore_runtime(&first, &plan, env) { errors.push(e); }
        let mut recover_ok = errors.is_empty();
        if let Err(e) = applied.append(JournalLine { op: apply::op::ROLLED_BACK.into(), ok: recover_ok, ..Default::default() }) {
            recover_ok = false;
            errors.push(format!("恢复日志未确认落盘：{e}"));
        }
        let text = if recover_ok {
            format!("代理中途退出，已换回（恢复 {restored} 个文件）")
        } else {
            format!("代理中途退出，换回没完全成功：{}", errors.join("；"))
        };
        env.line(&text);
        let report = proto::UpgradeReport {
            id: applied.dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            kind: proto::JobKindName::Upgrade,
            session: applied.session(),
            outcome: if recover_ok { proto::UpgradeOutcome::RolledBack } else { proto::UpgradeOutcome::Failed },
            started_at: applied.started_at(),
            finished_at: crate::timefmt::now_iso(),
            stopped_services: first.services_running,
            message: text,
            rollback: Some(proto::UpgradeRollbackResult { ok: recover_ok, message: "代理中途退出，起来时照日志换回".into() }),
            ..Default::default()
        };
        let _ = apply::append_history(root, &report);
        out.push(report);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{ServiceState, StackState};
    use crate::proto::{BackendHealth, Urls};
    use std::cell::RefCell;
    use std::path::PathBuf;

    fn temp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("upgrade-run-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn svc(name: proto::SvcName, state: proto::SvcState) -> ServiceState {
        ServiceState {
            svc: name,
            enabled: true,
            state,
            reason_code: proto::ReasonCode::None,
            reason: String::new(),
            checked: String::new(),
            next: String::new(),
            port: 8000,
            pid: if state == proto::SvcState::Ok { 1234 } else { 0 },
            ours: true,
            started_at: None,
            version: String::new(),
            log: String::new(),
        }
    }

    fn snap(services: Vec<ServiceState>, backend_status: &str, storage_caught_up: bool, idle: u64) -> StackState {
        StackState {
            generated_at: std::time::SystemTime::now(),
            elapsed_ms: 1,
            stack_version: "0.4.0".into(),
            first_run: false,
            name: "t".into(),
            root: "C:\\t".into(),
            project: None,
            urls: Urls::default(),
            lock: Default::default(),
            backend: Some(BackendHealth {
                status: backend_status.into(),
                degraded_sections: vec![],
                mdb_closure_status: "ok".into(),
                worker_alive: true,
                worker_idle_secs: idle,
                requests_total: None,
                queue_paused: false,
                storage_caught_up,
                ..Default::default()
            }),
            backend_config_generated: true,
            drift: vec![],
            guard: Default::default(),
            backend_exe_note: String::new(),
            services,
        }
    }

    /// 假环境：快照按「已经起了几次服务」取（0 = 升级前，1 = 换完起来之后，2 = 换回之后）。
    /// 这样测试能表达「换完起不来、换回又好了」。
    struct FakeEnv {
        /// `states[i]`：第 i 次 `up` 之后的快照；超出就用最后一个。
        states: Vec<StackState>,
        up_calls: RefCell<usize>,
        stack_codes: RefCell<Vec<i32>>,
        lines: RefCell<Vec<String>>,
        increments: RefCell<Vec<bool>>,
        stack_calls: RefCell<Vec<String>>,
        cancelled: RefCell<bool>,
        /// `backend_busy` 依次的回答，最后一个一直重复；空 = 问不了（`None`）。
        busy: RefCell<Vec<Option<stack_cli::BusyCheck>>>,
        /// `down` 的输出行；空就是一行 `fake stack down`。
        archive_results: RefCell<Vec<Result<Checkpoint, String>>>,
        down_lines: Vec<String>,
    }

    impl FakeEnv {
        fn new(_root: &Path, states: Vec<StackState>, stack_codes: Vec<i32>) -> FakeEnv {
            FakeEnv {
                states,
                up_calls: RefCell::new(0),
                stack_codes: RefCell::new(stack_codes),
                lines: RefCell::new(Vec::new()),
                increments: RefCell::new(Vec::new()),
                stack_calls: RefCell::new(Vec::new()),
                cancelled: RefCell::new(false),
                busy: RefCell::new(Vec::new()),
                archive_results: RefCell::new(Vec::new()),
                down_lines: Vec::new(),
            }
        }
    }

    impl Env for FakeEnv {
        fn archive(&self, _idle: bool) -> Result<Checkpoint, String> {
            let mut answers = self.archive_results.borrow_mut();
            if answers.is_empty() { return Err("unexpected archive call".into()); }
            answers.remove(0)
        }
        fn snapshot(&self) -> Option<StackState> {
            if self.states.is_empty() {
                return None; // 「没有快照」：恢复测试用
            }
            let i = (*self.up_calls.borrow()).min(self.states.len() - 1);
            Some(self.states[i].clone())
        }
        fn stack(&self, args: &[&str], on_line: &mut dyn FnMut(&str)) -> anyhow::Result<stack_cli::StackRun> {
            self.stack_calls.borrow_mut().push(args.join(" "));
            if args.first() == Some(&"up") {
                *self.up_calls.borrow_mut() += 1;
            }
            let code = {
                let mut c = self.stack_codes.borrow_mut();
                if c.is_empty() { 0 } else { c.remove(0) }
            };
            if args.first() == Some(&"down") && !self.down_lines.is_empty() {
                for l in &self.down_lines {
                    on_line(l);
                }
                return Ok(stack_cli::StackRun { code, lines: self.down_lines.clone() });
            }
            on_line(&format!("fake stack {} -> {code}", args.join(" ")));
            Ok(stack_cli::StackRun { code, lines: vec![format!("fake stack {}", args.join(" "))] })
        }
        fn backend_busy(&self) -> Option<stack_cli::BusyCheck> {
            let mut answers = self.busy.borrow_mut();
            if answers.len() > 1 { answers.remove(0) } else { answers.first().cloned().flatten() }
        }
        fn set_increments(&self, on: bool) -> Option<bool> {
            self.increments.borrow_mut().push(on);
            Some(true)
        }
        fn line(&self, text: &str) {
            self.lines.borrow_mut().push(text.to_string());
        }
        fn sleep(&self, _d: Duration) {}
        fn is_cancelled(&self) -> bool {
            *self.cancelled.borrow()
        }
    }

    fn plan(root: &Path, files: &[(&str, &[u8])], kind: proto::JobKindName) -> Plan {
        // 内容库 + 清单
        let mut list = Vec::new();
        for (path, bytes) in files {
            let sha = apply::sha256_hex(bytes);
            let dir = store::blobs_dir(root);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(&sha), bytes).unwrap();
            list.push(proto::UpgradeFile { path: path.to_string(), bytes: bytes.len() as u64, sha256: sha });
        }
        Plan {
            root: root.to_path_buf(),
            session: "u-test".into(),
            kind,
            manifest: Some(proto::UpgradeManifest {
                release: Some(proto::UpgradeReleaseId { name: "pkg".into(), version: "v2".into(), channel: "rc".into(), created_at: "x".into() }),
                files: list,
                ..Default::default()
            }),
            wait_idle_secs: 1,
            allow_storage_rebuild: false,
            ignore_unhealthy: false,
            overwrite_modified: Vec::new(),
            check_secs: 2,
            keep_backups: 2,
            by: "test".into(),
            from_ip: "127.0.0.1".into(),
            key_id: "abcd1234".into(),
            skip_self_rel: None,
        }
    }

    fn healthy() -> Vec<ServiceState> {
        vec![svc(proto::SvcName::Database, proto::SvcState::Ok), svc(proto::SvcName::Backend, proto::SvcState::Ok)]
    }

    /// 同一份快照，队列暂停着。
    fn paused(mut s: StackState) -> StackState {
        s.backend.as_mut().unwrap().queue_paused = true;
        s
    }

    /// 后端应答了、手上有这些活（`stack.ps1` 的原话）。
    fn busy(reasons: &[&str]) -> stack_cli::BusyCheck {
        stack_cli::BusyCheck { known: true, reasons: reasons.iter().map(|r| r.to_string()).collect(), no_record: false }
    }

    /// 2026-11-21 腾讯云那台暂停着的队列里排着的一行。
    const QUEUED_7352: &str = "队列里排着、还没跑：库 7352（model_only，design）";
    const RUNNING_7997: &str = "队列里正在跑：库 7997（init）";

    #[test]
    fn no_verified_sample_is_not_an_offline_upgrade() {
        for (tag, states) in [
            ("absent", vec![]),
            ("empty", vec![snap(vec![], "down", true, 0)]),
            ("unknown", vec![snap(vec![svc(proto::SvcName::Backend, proto::SvcState::Unknown)], "down", true, 0)]),
        ] {
            let root = root_with_old_exe(&format!("preflight-{tag}"));
            let mut p = plan(&root, &[("bin/a.exe", b"new")], proto::JobKindName::Upgrade);
            p.ignore_unhealthy = true;
            let env = FakeEnv::new(&root, states, vec![]);
            let out = run(&p, &env);
            assert_eq!(out.report.failed_step, proto::failed_step::PREFLIGHT, "{tag}");
            assert_eq!(std::fs::read(root.join("bin/a.exe")).unwrap(), b"old");
            assert!(apply::list_applied(&root).is_empty());
            assert!(env.stack_calls.borrow().is_empty() && env.increments.borrow().is_empty());
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn failed_commit_is_not_success_and_never_prunes_backups() {
        let root = root_with_old_exe("commit-io");
        for seq in [1, 2] {
            let a = Applied::create(&root, seq, "u-previous").unwrap();
            a.append(JournalLine { op: apply::op::BEGIN.into(), kind: "upgrade".into(), ..Default::default() }).unwrap();
            a.append(JournalLine { op: apply::op::COMMIT.into(), ..Default::default() }).unwrap();
        }
        let mut p = plan(&root, &[("bin/a.exe", b"new-version")], proto::JobKindName::Upgrade);
        p.keep_backups = 1;
        let env = FakeEnv::new(&root, vec![snap(vec![svc(proto::SvcName::Backend, proto::SvcState::Stopped)], "down", true, 0)], vec![]);
        let out = run_with_commit(&p, &env, |_| Err(std::io::Error::other("injected journal fsync error")));
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Failed);
        assert_eq!(out.report.failed_step, "commit");
        assert_eq!(apply::list_applied(&root).len(), 3, "both preceding backups must remain");
        assert!(!apply::list_applied(&root)[0].finished());
        assert_eq!(recover(&root, &env)[0].outcome, proto::UpgradeOutcome::RolledBack);
        assert_eq!(std::fs::read(root.join("bin/a.exe")).unwrap(), b"old");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn consumed_rollback_resumes_only_the_pinned_target_and_runtime() {
        let root = root_with_old_exe("pinned-rb");
        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![]);
        for data in [b"second".as_slice(), b"third".as_slice()] {
            let p = plan(&root, &[("bin/a.exe", data)], proto::JobKindName::Upgrade);
            assert_eq!(run(&p, &env).report.outcome, proto::UpgradeOutcome::Ok);
        }
        let prev = apply::last_committed_upgrade(&root).unwrap();
        let id = prev.dir.file_name().unwrap().to_str().unwrap().to_string();
        let a = Applied::create(&root, 3, "u-interrupted").unwrap();
        a.append(JournalLine { op: apply::op::BEGIN.into(), kind: "rollback".into(), rollback_target: id.clone(), services_running: true, queue_paused: true, queue_state_known: Some(true), ..Default::default() }).unwrap();
        a.append(JournalLine { op: apply::op::ROLLBACK_BEGIN.into(), ..Default::default() }).unwrap();
        do_rollback(&root, &prev, &mut vec![]).unwrap();
        let failed_start = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![4]);
        assert_eq!(recover(&root, &failed_start)[0].outcome, proto::UpgradeOutcome::Failed);
        assert!(!a.finished(), "failed recovery is retryable");
        let resume = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![]);
        assert_eq!(recover(&root, &resume)[0].outcome, proto::UpgradeOutcome::Ok);
        assert_eq!(std::fs::read(root.join("bin/a.exe")).unwrap(), b"second", "older backup must never be consumed");
        assert_ne!(apply::last_committed_upgrade(&root).unwrap().dir, prev.dir);
        assert_eq!(&*resume.stack_calls.borrow(), &["up -NoInit"]);
        assert_eq!(&*resume.increments.borrow(), &[false], "preserve paused queue");
        assert!(recover(&root, &resume).is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ambiguous_legacy_or_missing_rollback_target_never_guesses() {
        for (tag, target) in [("legacy", ""), ("missing", "0008-unknown")] {
            let root = root_with_old_exe(&format!("unbound-{tag}"));
            let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![]);
            let p = plan(&root, &[("bin/a.exe", b"new")], proto::JobKindName::Upgrade);
            assert_eq!(run(&p, &env).report.outcome, proto::UpgradeOutcome::Ok);
            let a = Applied::create(&root, 2, "u-torn").unwrap();
            a.append(JournalLine { op: apply::op::BEGIN.into(), kind: "rollback".into(), rollback_target: target.into(), services_running: true, ..Default::default() }).unwrap();
            let probe = FakeEnv::new(&root, vec![], vec![]);
            let report = recover(&root, &probe);
            assert_eq!(report[0].outcome, proto::UpgradeOutcome::Failed);
            assert_eq!(std::fs::read(root.join("bin/a.exe")).unwrap(), b"new");
            assert!(probe.stack_calls.borrow().is_empty() && probe.increments.borrow().is_empty());
            assert!(apply::last_committed_upgrade(&root).is_some());
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn archive_checkpoint_protects_the_swap_and_rollback() {
        use serde_json::json;
        for scenario in ["busy", "changed", "lost", "recovery-failed", "ok", "damaged"] {
            let root = temp_root(&format!("archive-{scenario}"));
            let args = [("bin/aios-database.exe", &b"new"[..]),
                ("bin/duckdb/duckdb.dll", &b"lib"[..]), ("bin/duckdb/ducklake.duckdb_extension", &b"ext"[..])];
            let mut p = plan(&root, &args, proto::JobKindName::Upgrade);
            let manifest = p.manifest.as_mut().unwrap();
            let be = &manifest.files[0];
            manifest.components.push(proto::UpgradeComponent { id: "backend".into(), path: be.path.clone(),
                sha256: be.sha256.clone(), bytes: be.bytes, ..Default::default() });
            let doc = json!({"name":"test","version":"2","files":manifest.files,
                "history_runtime":{"schema_version":4,"platform":"windows-x64","version":"1.5.2"}});
            let bytes = serde_json::to_vec(&doc).unwrap();
            let hash = apply::sha256_hex(&bytes);
            std::fs::write(store::blobs_dir(&root).join(&hash), &bytes).unwrap();
            manifest.release_json = Some(proto::UpgradeReleaseJson { bytes:bytes.len() as u64, sha256:hash });
            let mut old = doc.clone();
            old["files"][0]["sha256"] = json!(apply::sha256_hex(b"old"));
            std::fs::write(root.join("release.json"), old.to_string()).unwrap();
            for (name, b) in args {
                let target = root.join(name);
                std::fs::create_dir_all(target.parent().unwrap()).unwrap();
                std::fs::write(target, if name.ends_with("exe") { &b"old"[..] } else { b }).unwrap();
            }
            if scenario == "damaged" {
                std::fs::write(root.join("bin/duckdb/duckdb.dll"), "bad").unwrap();
            }
            std::fs::write(root.join("stack.toml"), "[backend.env]\nAIOS_HISTORY_ARCHIVE_DIR='archive'\n").unwrap();
            let before = Checkpoint::default();
            let err = || Err("归档不可用".to_owned());
            let ok = || Ok(before.clone());
            let env = FakeEnv::new(&root,vec![snap(healthy(),"ok",true,5)],vec![]);
            *env.archive_results.borrow_mut() = match scenario {
                "busy" => vec![err()],
                "changed" => vec![ok(),err()],
                "lost" => vec![ok(),ok(),err(),ok()],
                "recovery-failed" => vec![ok(),ok(),err(),err()],
                "ok" => vec![ok(),ok(),ok()],
                _ => vec![],
            };
            let result = run(&p,&env);
            let expected = match scenario {
                "ok" => proto::UpgradeOutcome::Ok,
                "lost" => proto::UpgradeOutcome::RolledBack,
                _ => proto::UpgradeOutcome::Failed,
            };
            assert_eq!(result.report.outcome,expected,"{scenario}: {}",result.report.message);
            assert!(env.archive_results.borrow().is_empty(),"{scenario}");
            if matches!(scenario,"busy"|"changed"|"damaged") { assert!(env.stack_calls.borrow().is_empty()); }
            if scenario=="lost" { assert_eq!(*env.stack_calls.borrow(),vec!["down","up -NoInit","down","up -NoInit"]); }
            assert_eq!(std::fs::read(root.join("bin/aios-database.exe")).unwrap(), if scenario=="ok" {b"new"} else {b"old"});
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn configured_archive_blocks_incomplete_package_before_downtime() {
        let root = temp_root("archive-missing");
        std::fs::write(root.join("stack.toml"), "[backend.env]\nAIOS_HISTORY_ARCHIVE_DIR = 'history'\n").unwrap();
        let mut p = plan(&root, &[("bin/aios-database.exe", b"candidate")], proto::JobKindName::Upgrade);
        p.ignore_unhealthy = true;
        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![]);
        let result = run(&p, &env);
        let calls = env.stack_calls.borrow().clone();
        let untouched = !root.join("bin/aios-database.exe").exists();
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(result.report.outcome, proto::UpgradeOutcome::Failed);
        assert_eq!(result.report.failed_step, proto::failed_step::PREFLIGHT);
        assert!(calls.is_empty() && untouched);
    }

    #[test]
    fn happy_path_stops_swaps_starts_and_commits() {
        let root = temp_root("happy");
        // 装的是旧包
        std::fs::write(root.join("release.json"), br#"{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[]}"#).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin").join("a.exe"), b"old").unwrap();

        let p = plan(&root, &[("bin/a.exe", b"new-content")], proto::JobKindName::Upgrade);
        // 快照：先在跑、后端闲、检查时也健康
        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![0, 0]);

        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Ok, "{}", out.report.message);
        assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"new-content");
        let calls = env.stack_calls.borrow().clone();
        assert_eq!(calls, vec!["down", "up -NoInit"], "先停再起");
        assert!(env.increments.borrow().len() >= 1, "要关一次增量同步");
        assert!(out.report.downtime_ms.is_some());
        // 历史里有
        let hist = std::fs::read_to_string(store::upgrade_dir(&root).join("history.jsonl")).unwrap();
        assert!(hist.contains("\"outcome\":\"ok\""));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn swap_failure_rolls_back_and_still_writes_history() {
        let root = temp_root("swapfail");
        std::fs::write(root.join("release.json"), br#"{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[]}"#).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin").join("a.exe"), b"old").unwrap();
        // `bin/b` 在盘上是个文件，新包却要往 `bin/b/` 下面放东西：内容都齐（过得了动手前的检查），
        // 但换到第二个文件时建不了目录，走换文件中途失败那条路
        std::fs::write(root.join("bin").join("b"), b"i am a file").unwrap();

        let p = plan(&root, &[("bin/a.exe", b"new-content"), ("bin/b/c.exe", b"second")], proto::JobKindName::Upgrade);

        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![0, 0]);
        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::RolledBack, "{}", out.report.message);
        assert_eq!(out.report.failed_step, proto::failed_step::SWAP);
        assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"old", "旧文件要回来");
        assert_eq!(std::fs::read(root.join("bin").join("b")).unwrap(), b"i am a file", "挡路的那个文件没被动");
        // 换文件失败也必须落历史：面板的「上一次结果」靠它
        let hist = std::fs::read_to_string(store::upgrade_dir(&root).join("history.jsonl")).expect("换文件失败也要写历史");
        assert!(hist.contains("\"failed_step\":\"swap\""), "{hist}");
        assert!(hist.contains("\"outcome\":\"rolled_back\""), "{hist}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_content_is_caught_before_anything_is_touched() {
        let root = temp_root("lacking");
        std::fs::write(root.join("release.json"), br#"{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[]}"#).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin").join("a.exe"), b"old").unwrap();

        let p = plan(&root, &[("bin/a.exe", b"new-content"), ("www/index.html", b"<html>")], proto::JobKindName::Upgrade);
        // 内容库里少了一份（交清单时盘上还是新内容、所以没收，之后文件又被改了，就是这个样子）
        let sha = apply::sha256_hex(b"new-content");
        std::fs::remove_file(store::blobs_dir(&root).join(&sha)).unwrap();

        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![]);
        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Failed, "{}", out.report.message);
        assert_eq!(out.report.failed_step, proto::failed_step::PREFLIGHT);
        assert!(out.report.message.contains("bin/a.exe"), "要说清缺的是哪个：{}", out.report.message);
        assert!(!out.report.message.contains("www/index.html"), "没缺的不该点名：{}", out.report.message);
        assert!(out.report.message.contains("重新升级一次"), "{}", out.report.message);
        assert!(env.stack_calls.borrow().is_empty(), "没停服务");
        assert!(env.increments.borrow().is_empty(), "也没动增量同步");
        assert!(!out.report.stopped_services);
        assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"old", "文件一个都没换");
        assert!(!root.join("www").join("index.html").exists(), "齐的那个也不先换");
        assert!(apply::list_applied(&root).is_empty(), "连应用目录都没建，代理重启后没有东西要恢复");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn release_json_already_in_place_is_left_alone_and_needs_no_content() {
        let root = temp_root("rj-same");
        // 盘上的 release.json 就是新包那一份；只是有个网页文件被删了，要放回去
        let page = b"<html>";
        let page_sha = apply::sha256_hex(page);
        let rj_text = format!(r#"{{"name":"pkg","version":"v2","channel":"rc","created_at":"x","files":[{{"path":"www/index.html","bytes":6,"sha256":"{page_sha}"}}]}}"#);
        std::fs::write(root.join("release.json"), &rj_text).unwrap();
        let rj_sha = apply::sha256_hex(rj_text.as_bytes());

        let mut p = plan(&root, &[("www/index.html", page)], proto::JobKindName::Upgrade);
        // 清单带着 release.json，但内容库里没有它：盘上已经是这一份，本来就不用收
        p.manifest.as_mut().unwrap().release_json = Some(proto::UpgradeReleaseJson { bytes: rj_text.len() as u64, sha256: rj_sha });

        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![]);
        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Ok, "{}", out.report.message);
        assert_eq!(std::fs::read(root.join("www").join("index.html")).unwrap(), page, "删掉的文件放回去了");
        assert_eq!(std::fs::read_to_string(root.join("release.json")).unwrap(), rj_text, "release.json 原样留着");
        assert!(out.lines.iter().any(|l| l.contains("release.json 已经是这一版")), "{:?}", out.lines);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn content_shared_by_a_placed_file_and_a_conflict_copy_is_not_moved_away_early() {
        let root = temp_root("shared-conflict");
        // 已装：config/x.toml（本机改过）；新包：config/x.toml 换了新内容，另外新加一个内容相同的 config/y.toml
        let installed_sha = apply::sha256_hex(b"v1");
        std::fs::write(
            root.join("release.json"),
            format!(r#"{{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[{{"path":"config/x.toml","bytes":2,"sha256":"{installed_sha}"}}]}}"#),
        )
        .unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("config").join("x.toml"), b"edited-here").unwrap();

        let p = plan(&root, &[("config/x.toml", b"v2"), ("config/y.toml", b"v2")], proto::JobKindName::Upgrade);
        let stopped = vec![svc(proto::SvcName::Database, proto::SvcState::Stopped), svc(proto::SvcName::Backend, proto::SvcState::Stopped)];
        let env = FakeEnv::new(&root, vec![snap(stopped, "down", true, 0)], vec![]);
        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Ok, "{}", out.report.message);
        assert_eq!(std::fs::read(root.join("config").join("y.toml")).unwrap(), b"v2", "新加的放上了");
        assert_eq!(std::fs::read(root.join("config").join("x.toml")).unwrap(), b"edited-here", "本机改过的留着");
        assert_eq!(out.report.conflicts, vec!["config/x.toml"]);
        let saved = apply::list_applied(&root).into_iter().next().expect("有一次应用").dir.join("conflicts").join("config").join("x.toml");
        assert_eq!(std::fs::read(&saved).unwrap(), b"v2", "新版另存了一份：{}", saved.display());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn content_that_is_also_the_agent_exe_stays_in_the_store() {
        let root = temp_root("shared-agent");
        std::fs::write(root.join("release.json"), br#"{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[]}"#).unwrap();

        // 包里带着代理 exe，和这次要推的代理是同一份内容
        let exe = b"agent-exe-bytes";
        let sha = apply::sha256_hex(exe);
        let mut p = plan(&root, &[("www/deploy-dash-agent.exe", exe)], proto::JobKindName::Upgrade);
        p.manifest.as_mut().unwrap().agent =
            Some(proto::UpgradeAgentExe { kind: proto::agent_kind::HEADLESS.into(), version: "9.9.9".into(), sha256: sha.clone(), bytes: exe.len() as u64 });

        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![]);
        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Ok, "{}", out.report.message);
        assert_eq!(std::fs::read(root.join("www").join("deploy-dash-agent.exe")).unwrap(), exe, "包里那份放上了");
        assert_eq!(store::blob_len(&root, &sha), Some(exe.len() as u64), "内容库里那份还在：换完文件代理自更新要用");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn up_failing_rolls_back_and_restores_services() {
        let root = temp_root("upfail");
        std::fs::write(root.join("release.json"), br#"{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[]}"#).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin").join("a.exe"), b"old").unwrap();

        let p = plan(&root, &[("bin/a.exe", b"new-content")], proto::JobKindName::Upgrade);
        // down=0，up=4（起不来），换回后的 up=0
        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![0, 4, 0]);

        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::RolledBack, "{}", out.report.message);
        assert_eq!(out.report.failed_step, proto::failed_step::UP);
        assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"old", "文件换回去了");
        assert!(out.report.rollback.as_ref().unwrap().ok);
        let calls = env.stack_calls.borrow().clone();
        assert_eq!(calls, vec!["down", "up -NoInit", "up -NoInit"], "停了、起失败、换回后再起");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn check_failing_rolls_back() {
        let root = temp_root("checkfail");
        std::fs::write(root.join("release.json"), br#"{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[]}"#).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin").join("a.exe"), b"old").unwrap();

        let p = plan(&root, &[("bin/a.exe", b"new")], proto::JobKindName::Upgrade);
        // 升级前健康；换完起来之后后端 bad（检查不过）；换回之后再起又健康
        let bad = vec![svc(proto::SvcName::Database, proto::SvcState::Ok), svc(proto::SvcName::Backend, proto::SvcState::Bad)];
        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5), snap(bad, "degraded", true, 5), snap(healthy(), "ok", true, 5)], vec![0, 0, 0]);

        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::RolledBack, "{}", out.report.message);
        assert_eq!(out.report.failed_step, proto::failed_step::CHECK);
        assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn storage_version_mismatch_rolls_back_unless_allowed() {
        let root = temp_root("storage");
        std::fs::write(root.join("release.json"), br#"{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[]}"#).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin").join("a.exe"), b"old").unwrap();

        let p = plan(&root, &[("bin/a.exe", b"new")], proto::JobKindName::Upgrade);
        // 库版本一直对不上（换回之后再起也对不上，但换回本身成功）
        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", false, 5)], vec![0, 0, 0]);
        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::RolledBack);
        assert_eq!(out.report.failed_step, proto::failed_step::STORAGE);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn nothing_to_do_is_reported_without_stopping_anything() {
        let root = temp_root("noop");
        std::fs::write(root.join("release.json"), br#"{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[]}"#).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        let content = b"same";
        std::fs::write(root.join("bin").join("a.exe"), content).unwrap();
        let sha = apply::sha256_hex(content);
        std::fs::write(
            root.join("release.json"),
            format!(r#"{{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[{{"path":"bin/a.exe","bytes":4,"sha256":"{sha}"}}]}}"#),
        )
        .unwrap();

        let p = plan(&root, &[("bin/a.exe", content)], proto::JobKindName::Upgrade);
        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![]);
        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::NothingToDo);
        assert!(env.stack_calls.borrow().is_empty(), "没有要换的就不停服务");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unhealthy_before_upgrade_blocks_unless_ignored() {
        let root = temp_root("unhealthy");
        std::fs::write(root.join("release.json"), br#"{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[]}"#).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin").join("a.exe"), b"old").unwrap();
        let bad = vec![svc(proto::SvcName::Database, proto::SvcState::Ok), svc(proto::SvcName::Backend, proto::SvcState::Bad)];

        let p = plan(&root, &[("bin/a.exe", b"new")], proto::JobKindName::Upgrade);
        let env = FakeEnv::new(&root, vec![snap(bad, "degraded", true, 5)], vec![]);
        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Failed);
        assert_eq!(out.report.failed_step, proto::failed_step::PREFLIGHT);
        assert!(env.stack_calls.borrow().is_empty(), "什么都没动");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn web_only_change_does_not_stop_services() {
        let root = temp_root("webonly");
        std::fs::write(root.join("release.json"), br#"{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[]}"#).unwrap();
        let p = plan(&root, &[("www/index.html", b"<html>")], proto::JobKindName::Upgrade);
        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![]);
        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Ok, "{}", out.report.message);
        assert!(env.stack_calls.borrow().is_empty(), "只换网页不停服务");
        assert_eq!(out.report.downtime_ms, None);
        assert!(out.report.message.contains("没停服务"), "{}", out.report.message);
        assert_eq!(std::fs::read(root.join("www").join("index.html")).unwrap(), b"<html>");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recover_rolls_back_an_unfinished_upgrade() {
        let root = temp_root("recover");
        std::fs::write(root.join("release.json"), br#"{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[]}"#).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin").join("a.exe"), b"old").unwrap();

        // 造一次「换到一半就死了」的日志：begin → backup → place，但没有 commit
        let a = Applied::create(&root, 1, "u-dead").unwrap();
        a.append(JournalLine { op: apply::op::BEGIN.into(), kind: "upgrade".into(), session: "u-dead".into(), services_running: false, ..Default::default() }).unwrap();
        let new_sha = apply::sha256_hex(b"half-applied");
        std::fs::create_dir_all(store::blobs_dir(&root)).unwrap();
        std::fs::write(store::blobs_dir(&root).join(&new_sha), b"half-applied").unwrap();
        apply::replace_file(&root, &a, "bin/a.exe", &new_sha, true).unwrap();
        assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"half-applied");

        let unknown = FakeEnv::new(&root, vec![], vec![]);
        assert_eq!(recover(&root, &unknown)[0].outcome, proto::UpgradeOutcome::Failed);
        assert_eq!(std::fs::read(root.join("bin/a.exe")).unwrap(), b"half-applied", "未知状态不换文件");
        let env = FakeEnv::new(&root, vec![snap(vec![svc(proto::SvcName::Backend, proto::SvcState::Stopped)], "down", true, 0)], vec![]);
        let reports = recover(&root, &env);
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].outcome, proto::UpgradeOutcome::RolledBack);
        assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"old", "换回旧版");
        assert!(a.finished(), "日志收尾了，下次不会重复处理");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recover_skips_finished_work() {
        let root = temp_root("recover-skip");
        let a = Applied::create(&root, 1, "u-done").unwrap();
        a.append(JournalLine { op: apply::op::BEGIN.into(), kind: "upgrade".into(), ..Default::default() }).unwrap();
        a.append(JournalLine { op: apply::op::COMMIT.into(), ..Default::default() }).unwrap();
        let env = FakeEnv::new(&root, vec![], vec![]);
        assert!(recover(&root, &env).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rollback_task_restores_the_previous_version() {
        let root = temp_root("rollback-task");
        std::fs::write(root.join("release.json"), br#"{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[]}"#).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin").join("a.exe"), b"old").unwrap();

        // 先做一次成功升级
        let up = plan(&root, &[("bin/a.exe", b"new")], proto::JobKindName::Upgrade);
        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![0, 0]);
        assert_eq!(run(&up, &env).report.outcome, proto::UpgradeOutcome::Ok);
        assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"new");

        // 再换回
        let mut rb = plan(&root, &[], proto::JobKindName::Rollback);
        rb.manifest = None;
        let env2 = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![0, 0]);
        let out = run(&rb, &env2);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Ok, "{}", out.report.message);
        assert_eq!(out.report.id, "0002-u-test", "report.id 不得错位 +1");
        assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"old", "旧版回来了");
        assert!(apply::last_committed_upgrade(&root).is_none(), "已消费的旧升级应带 ROLLED_BACK 标记");
        // 二次回滚必须拒绝（没有备份）
        let env3 = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![0, 0]);
        let out2 = run(&rb, &env3);
        assert_eq!(out2.report.outcome, proto::UpgradeOutcome::Failed);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn report_id_matches_created_seq_and_rollback_up_fail_does_not_forge_zero_files() {
        let root = temp_root("rb-fail-up");
        std::fs::write(root.join("release.json"), br#"{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[]}"#).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin").join("a.exe"), b"old").unwrap();

        let up = plan(&root, &[("bin/a.exe", b"new")], proto::JobKindName::Upgrade);
        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![0, 0]);
        let up_out = run(&up, &env);
        assert_eq!(up_out.report.id, "0001-u-test");

        let mut rb = plan(&root, &[], proto::JobKindName::Rollback);
        rb.manifest = None;
        // down=0，up=4 失败
        let env2 = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![0, 4]);
        let out = run(&rb, &env2);
        assert_eq!(out.report.id, "0002-u-test");
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Failed);
        assert_eq!(out.report.failed_step, proto::failed_step::UP);
        assert!(out.report.rollback.is_none());
        assert!(!out.report.message.contains("恢复 0 个文件"), "不得伪造恢复 0 文件：{}", out.report.message);
        assert!(recover(&root, &env2).is_empty(), "失败的 rollback 不应在重启后被重复 recover");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ignore_unhealthy_with_down_backend_does_not_wait_300s_and_cancel_works_in_wait_idle() {
        let root = temp_root("wait-idle-unhealthy");
        std::fs::write(root.join("release.json"), br#"{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[]}"#).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin").join("a.exe"), b"old").unwrap();

        let mut p = plan(&root, &[("bin/a.exe", b"new")], proto::JobKindName::Upgrade);
        p.ignore_unhealthy = true;
        p.wait_idle_secs = 300;
        let down_backend = vec![svc(proto::SvcName::Database, proto::SvcState::Ok), svc(proto::SvcName::Backend, proto::SvcState::Bad)];
        let mut s = snap(down_backend, "down", true, 0);
        s.backend = None;
        let env = FakeEnv::new(&root, vec![s, snap(healthy(), "ok", true, 5)], vec![0, 0]);
        let t0 = Instant::now();
        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Ok, "{}", out.report.message);
        assert!(t0.elapsed() < Duration::from_secs(2), "ignore_unhealthy 且后端 down 时不能盲等 300s");

        // 测试 wait_idle 可安全取消
        let env_cancel = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 0)], vec![]);
        *env_cancel.cancelled.borrow_mut() = true;
        assert!(matches!(wait_idle(&env_cancel, 10, false), WaitIdle::Cancelled));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 装着旧包、`bin/a.exe` 是旧内容的根。
    fn root_with_old_exe(tag: &str) -> PathBuf {
        let root = temp_root(tag);
        std::fs::write(root.join("release.json"), br#"{"name":"pkg","version":"v1","channel":"rc","created_at":"x","files":[]}"#).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin").join("a.exe"), b"old").unwrap();
        root
    }

    #[test]
    fn down_failing_brings_services_back_and_writes_history() {
        let root = root_with_old_exe("downfail");
        let p = plan(&root, &[("bin/a.exe", b"new-content")], proto::JobKindName::Upgrade);
        // down=1（真机上见过：服务停掉了，最后才报错退出），接着的 up=0
        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![1, 0]);

        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Failed, "{}", out.report.message);
        assert_eq!(out.report.failed_step, proto::failed_step::DOWN);
        assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"old", "文件一个都没换");
        let calls = env.stack_calls.borrow().clone();
        assert_eq!(calls, vec!["down", "up -NoInit"], "停失败以后要把服务拉回来");
        assert!(out.report.message.contains("服务已经恢复运行"), "{}", out.report.message);
        assert!(out.report.stopped_services, "动过服务");
        assert!(out.report.downtime_ms.is_some(), "服务回来了才有停服时长");
        assert!(out.report.rollback.is_none(), "没换过文件，不算换回");
        assert_eq!(env.increments.borrow().last(), Some(&true), "增量同步恢复成原来开着的样子");
        // 动过服务的失败要落历史：面板的「上一次结果」靠它
        let hist = std::fs::read_to_string(store::upgrade_dir(&root).join("history.jsonl")).expect("停失败也要写历史");
        assert!(hist.contains("\"failed_step\":\"down\""), "{hist}");
        // 日志收了尾：代理重启以后不会把它当成没做完的升级再处理一遍
        assert!(recover(&root, &env).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 快照一份一份地给（最后一份一直重复）：用来表达「后端起来以后必备数据先是在入库，过一会儿才出结论」。
    struct SeqEnv {
        snaps: RefCell<Vec<StackState>>,
        asked: RefCell<usize>,
    }

    impl SeqEnv {
        fn new(snaps: Vec<StackState>) -> SeqEnv {
            SeqEnv { snaps: RefCell::new(snaps), asked: RefCell::new(0) }
        }
    }

    impl Env for SeqEnv {
        fn snapshot(&self) -> Option<StackState> {
            *self.asked.borrow_mut() += 1;
            let mut snaps = self.snaps.borrow_mut();
            if snaps.len() > 1 { Some(snaps.remove(0)) } else { snaps.first().cloned() }
        }
        fn stack(&self, _args: &[&str], _on_line: &mut dyn FnMut(&str)) -> anyhow::Result<stack_cli::StackRun> {
            Ok(stack_cli::StackRun { code: 0, lines: Vec::new() })
        }
        fn set_increments(&self, _on: bool) -> Option<bool> {
            Some(true)
        }
        fn line(&self, _text: &str) {}
        fn sleep(&self, _d: Duration) {}
    }

    /// 同一份快照，后端报了必备数据的结论。
    fn essential(mut s: StackState, verdict: &str, reason: &str) -> StackState {
        let b = s.backend.as_mut().unwrap();
        b.essential_verdict = verdict.into();
        b.essential_reason = reason.into();
        s
    }

    /// ADR-110：后端每次启动都要先把必备数据（SYST 等）入到文件的最新会话。升级换完文件起服务以后的检查：后端报「还在
    /// 入库」时不判、接着等（哪怕健康状态已经是 ok），等到结论是「已入库」才数稳定的那两份；一直在入库到时限，说清是
    /// 没等到结论；结论是「没有全部入库」不算通过，原因用后端给的那一句。老后端不报这一格，照原来的判。
    #[test]
    fn check_waits_for_the_essential_data_verdict_and_fails_when_it_did_not_load() {
        let root = temp_root("essential-check");
        let mut p = plan(&root, &[], proto::JobKindName::Upgrade);
        p.check_secs = 1;
        let ok = || snap(healthy(), "ok", true, 5);

        // 先是在入库（健康状态已经是 ok），第三份起入好了：要等到入好以后的两份才算过。
        let env = SeqEnv::new(vec![essential(ok(), "loading", "还在入库：SYST 8191（running）"), essential(ok(), "loading", ""), essential(ok(), "ready", "")]);
        assert_eq!(check_services(&p, &env, true), Check::Ok);
        assert_eq!(*env.asked.borrow(), 4, "两份在入库的不算数，入好以后再数两份");

        // 一直在入库：等到时限，不算过，说清是没等到结论。
        let env = SeqEnv::new(vec![essential(ok(), "loading", "还在入库：SYST 8191（running）")]);
        match check_services(&p, &env, true) {
            Check::Unhealthy(why) => assert!(why.contains("必备数据") && why.contains("还在入库"), "{why}"),
            other => panic!("还在入库不该算过: {other:?}"),
        }
        assert!(*env.asked.borrow() > 2, "是等到时限的，不是一问就回");

        // 没有全部入库：跳过并记录日志，不阻断部署（即便老后端因此标成 degraded 也不回退）；如果另有别的降级项仍不放过。
        let failed = essential(snap(healthy(), "degraded", true, 5), "failed", "DICT 5100：入库失败 3 次，已停止自动重试：文件被占用");
        assert_eq!(check_services(&p, &SeqEnv::new(vec![failed]), true), Check::Ok);
        assert_eq!(check_services(&p, &SeqEnv::new(vec![essential(ok(), "failed", "")]), true), Check::Ok);

        let mut other_degraded = essential(snap(healthy(), "degraded", true, 5), "failed", "DICT 5100：文件被占用");
        other_degraded.backend.as_mut().unwrap().degraded_sections.push("dbnum_consistency".into());
        match check_services(&p, &SeqEnv::new(vec![other_degraded]), true) {
            Check::Unhealthy(why) => assert!(why.contains("degraded"), "{why}"),
            other => panic!("另有别的降级项时仍不应通过: {other:?}"),
        }

        // 老后端不报这一格、读透形态报 off：照原来的判，两份 ok 就过。
        let env = SeqEnv::new(vec![ok()]);
        assert_eq!(check_services(&p, &env, true), Check::Ok);
        assert_eq!(*env.asked.borrow(), 2);
        assert_eq!(check_services(&p, &SeqEnv::new(vec![essential(ok(), "off", "读透形态不入库")]), true), Check::Ok);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn down_failing_and_services_not_coming_back_is_said_plainly() {
        // 起服务也被拒（真机上见过：别的进程占着包里的程序，`stack up` 退出码 4）
        let root = root_with_old_exe("downfail-upfail");
        let p = plan(&root, &[("bin/a.exe", b"new-content")], proto::JobKindName::Upgrade);
        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![1, 4]);
        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Failed);
        assert_eq!(out.report.failed_step, proto::failed_step::DOWN);
        assert!(out.report.message.contains("服务没能恢复运行（stack up 退出码 4"), "{}", out.report.message);
        assert!(out.report.message.contains("要人处理"), "{}", out.report.message);
        assert_eq!(out.report.downtime_ms, None, "服务没回来就没有停服时长");
        assert_eq!(env.stack_calls.borrow().clone(), vec!["down", "up -NoInit"]);
        assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"old");
        assert!(recover(&root, &env).is_empty(), "结果里已经写明要人处理，代理重启后不再自己重试");
        let _ = std::fs::remove_dir_all(&root);

        // 起来了但检查不过，一样算没恢复
        let root = root_with_old_exe("downfail-checkfail");
        let mut p = plan(&root, &[("bin/a.exe", b"new-content")], proto::JobKindName::Upgrade);
        p.check_secs = 1;
        let bad = vec![svc(proto::SvcName::Database, proto::SvcState::Ok), svc(proto::SvcName::Backend, proto::SvcState::Bad)];
        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5), snap(bad, "degraded", true, 5)], vec![1, 0]);
        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Failed);
        assert_eq!(out.report.failed_step, proto::failed_step::DOWN);
        assert!(out.report.message.contains("起来以后检查没过"), "{}", out.report.message);
        assert_eq!(out.report.downtime_ms, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn services_stopped_before_upgrade_are_left_stopped_and_the_report_says_unchecked() {
        let root = root_with_old_exe("was-stopped");
        let p = plan(&root, &[("bin/a.exe", b"new-content")], proto::JobKindName::Upgrade);
        let stopped = vec![svc(proto::SvcName::Database, proto::SvcState::Stopped), svc(proto::SvcName::Backend, proto::SvcState::Stopped)];
        let env = FakeEnv::new(&root, vec![snap(stopped, "down", true, 0)], vec![]);

        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Ok, "{}", out.report.message);
        assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"new-content", "文件照换");
        assert!(env.stack_calls.borrow().is_empty(), "原来就停着：不停也不起");
        assert!(out.report.message.contains("服务原来就停着，没有起，也没有检查"), "{}", out.report.message);
        assert!(!out.report.message.contains("没停服务"), "「没停服务」说的是不用停、服务一直在跑，这里不是：{}", out.report.message);
        assert!(!out.report.stopped_services);
        assert_eq!(out.report.downtime_ms, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn skip_self_rel_leaves_running_agent_untouched_during_file_swap_and_keeps_agent_blob() {
        let root = root_with_old_exe("skip-self");
        std::fs::write(root.join("deploy-dash-agent.exe"), b"old-running-agent").unwrap();
        let agent_new = b"new-agent-binary";
        let mut p = plan(&root, &[("bin/a.exe", b"new-service"), ("deploy-dash-agent.exe", agent_new)], proto::JobKindName::Upgrade);
        p.skip_self_rel = Some("deploy-dash-agent.exe".into());
        if let Some(m) = p.manifest.as_mut() {
            m.agent = Some(proto::UpgradeAgentExe {
                kind: "headless".into(),
                version: "0.2.0".into(),
                sha256: apply::sha256_hex(agent_new),
                bytes: agent_new.len() as u64,
            });
        }
        let env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![0, 0]);
        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Ok, "{}", out.report.message);
        assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"new-service");
        assert_eq!(std::fs::read(root.join("deploy-dash-agent.exe")).unwrap(), b"old-running-agent", "普通换文件阶段不碰运行中的代理 exe");
        assert!(store::blobs_dir(&root).join(apply::sha256_hex(agent_new)).is_file(), "内容库里的代理 blob 留给后续 handover");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rows_only_queued_in_a_paused_queue_are_stopped_with_force() {
        // 2026-11-21 腾讯云：队列暂停着、里面排着一行。快照说后端闲，`stack down` 却把那一行算作忙、拒停（退出码 6），
        // 升级自己又不会去开队列：等多久都一样
        let root = root_with_old_exe("queued-paused");
        let p = plan(&root, &[("bin/a.exe", b"new-content")], proto::JobKindName::Upgrade);
        let env = FakeEnv::new(&root, vec![paused(snap(healthy(), "ok", true, 5))], vec![0, 0]);
        *env.busy.borrow_mut() = vec![Some(busy(&[QUEUED_7352]))];

        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Ok, "{}", out.report.message);
        assert_eq!(env.stack_calls.borrow().clone(), vec!["down -Force", "up -NoInit"]);
        assert!(out.lines.iter().any(|l| l.contains("带 -Force 停") && l.contains("库 7352")), "{:?}", out.lines);
        assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"new-content");
        assert!(out.report.stopped_services && out.report.downtime_ms.is_some());
        assert_eq!(env.increments.borrow().clone(), vec![false], "队列原来就停着：不去开它，升级完也还停着");
        let _ = std::fs::remove_dir_all(&root);

        // 先有正在跑的活，后来只剩排着的：接着等、再问一次
        let root = root_with_old_exe("running-then-queued");
        let p = plan(&root, &[("bin/a.exe", b"new-content")], proto::JobKindName::Upgrade);
        let env = FakeEnv::new(&root, vec![paused(snap(healthy(), "ok", true, 5))], vec![0, 0]);
        *env.busy.borrow_mut() = vec![Some(busy(&[RUNNING_7997, QUEUED_7352])), Some(busy(&[QUEUED_7352]))];
        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Ok, "{}", out.report.message);
        assert_eq!(env.stack_calls.borrow().clone(), vec!["down -Force", "up -NoInit"]);
        let _ = std::fs::remove_dir_all(&root);

        // 问下来不忙：照常停，不带 -Force
        let root = root_with_old_exe("asked-idle");
        let p = plan(&root, &[("bin/a.exe", b"new-content")], proto::JobKindName::Upgrade);
        let env = FakeEnv::new(&root, vec![paused(snap(healthy(), "ok", true, 5))], vec![0, 0]);
        *env.busy.borrow_mut() = vec![Some(busy(&[]))];
        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Ok, "{}", out.report.message);
        assert_eq!(env.stack_calls.borrow().clone(), vec!["down", "up -NoInit"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn work_that_never_ends_is_named_and_nothing_is_stopped() {
        let cases = [
            ("running", busy(&[RUNNING_7997, QUEUED_7352]), true, RUNNING_7997),
            ("no-answer", stack_cli::BusyCheck::default(), true, "接口没有应答"),
            ("no-record", stack_cli::BusyCheck { no_record: true, ..busy(&[QUEUED_7352]) }, true, "版本记录还没有写上"),
            // 队列没停：排着的行会被接着跑，等它们跑完
            ("not-paused", busy(&[QUEUED_7352]), false, QUEUED_7352),
        ];
        for (tag, answer, queue_paused, said) in cases {
            let root = root_with_old_exe(&format!("never-idle-{tag}"));
            let p = plan(&root, &[("bin/a.exe", b"new-content")], proto::JobKindName::Upgrade);
            let s = snap(healthy(), "ok", true, 5);
            let env = FakeEnv::new(&root, vec![if queue_paused { paused(s) } else { s }], vec![]);
            *env.busy.borrow_mut() = vec![Some(answer)];
            let out = run(&p, &env);
            assert_eq!(out.report.outcome, proto::UpgradeOutcome::Failed, "{tag}");
            assert_eq!(out.report.failed_step, proto::failed_step::WAIT_IDLE, "{tag}");
            assert!(out.report.message.contains(said), "{tag}：{}", out.report.message);
            assert!(env.stack_calls.borrow().is_empty(), "{tag}：一个服务都没停");
            assert!(!out.report.stopped_services, "{tag}");
            assert_eq!(out.report.downtime_ms, None, "{tag}");
            assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"old", "{tag}");
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn down_refusing_stops_nothing_and_the_report_says_so() {
        // 2026-11-21 腾讯云：`stack down` 拒停（退出码 6），升级却又跑了一次 `up`、报告写「停过服务」，
        // 原因是最后一行「输入 Y 回车就是它」
        let root = root_with_old_exe("down-refused");
        let p = plan(&root, &[("bin/a.exe", b"new-content")], proto::JobKindName::Upgrade);
        let mut env = FakeEnv::new(&root, vec![snap(healthy(), "ok", true, 5)], vec![stack_cli::DOWN_REFUSED_BUSY]);
        env.down_lines = [
            "stack down —— plant-stack",
            "✗ 后端正在忙，这一次什么都没有停。它手上的活：",
            "· 队列里排着、还没跑：库 7352（model_only，design）",
            "为什么不停：后端没有「自己退出」的入口，停它只能直接结束进程。正在做的初始化、增量会停在半截，",
            "下一步：等它做完再停（运行 stack status 或可在部署面板查看进度）；确实要现在停：stack down -Force",
            "（双击「停止」的话，窗口最后会用英文问一句要不要照停，输入 Y 回车就是它。）",
        ]
        .map(String::from)
        .to_vec();

        let out = run(&p, &env);
        assert_eq!(out.report.outcome, proto::UpgradeOutcome::Failed);
        assert_eq!(out.report.failed_step, proto::failed_step::DOWN);
        assert_eq!(env.stack_calls.borrow().clone(), vec!["down"], "什么都没停，不用拉起来");
        assert!(
            out.report.message.contains("后端正在忙，这一次什么都没有停。它手上的活：队列里排着、还没跑：库 7352（model_only，design）"),
            "{}",
            out.report.message
        );
        assert!(!out.report.message.contains("输入 Y"), "{}", out.report.message);
        assert!(!out.report.stopped_services, "没停过服务");
        assert_eq!(out.report.downtime_ms, None);
        assert_eq!(std::fs::read(root.join("bin").join("a.exe")).unwrap(), b"old");
        assert_eq!(env.increments.borrow().last(), Some(&true), "增量同步恢复成原来开着的样子");
        let hist = std::fs::read_to_string(store::upgrade_dir(&root).join("history.jsonl")).expect("拒停也写历史");
        assert!(hist.contains("\"failed_step\":\"down\"") && hist.contains("\"stopped_services\":false"), "{hist}");
        assert!(recover(&root, &env).is_empty(), "日志收了尾");
        let _ = std::fs::remove_dir_all(&root);
    }
}
