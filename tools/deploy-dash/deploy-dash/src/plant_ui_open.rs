//! 单击「启动 rs-server」起好之后，替人在系统浏览器里打开 plant-ui 网页版。
//!
//! 只有这一种点法会自动开：全部启动、重启、启动别的服务都不开，plant-ui 照旧在控制条上点。
//! 只在本机那一台上开：rs-server 报上来的地址是服务那台机器的本机地址，它的 `/config.json`
//! 也只把库账号发给本机来源，换台机器打开要么连不上服务、要么连不上库。
//!
//! 「起好」要两样都齐：启动任务做成了，快照里的 rs-server 也是正常。只看快照会被点之前
//! 那次的旧状态骗到；只看退出码，换个驱动就不一定等过就绪检查。任务本身要跑多久由 stack 的
//! `timeouts.rs_server_sec` 管，这里不另设期限。

use std::time::{Duration, Instant};

use crate::fleet_state::ServerId;
use crate::model::{JobKind, Svc, SvcState};

/// 任务做成之后，等快照里的 rs-server 变正常最多等这么久；再晚突然弹出一个浏览器窗口只会吓人一跳。
pub const PATIENCE: Duration = Duration::from_secs(60);

pub const NOT_LOCAL: &str =
    "rs-server 不在这台机器上：它的地址和库账号只对服务那台机器有效，在这里打开用不了。";
pub const TOO_SLOW: &str = "启动做完一分钟了，面板上的 rs-server 还没显示正常，不再替你打开；它正常后点控制条上的「plant-ui」。";

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// 在系统浏览器里打开这个地址。
    Open(String),
    /// 不开了，提示里说为什么。
    Skip(&'static str),
}

#[derive(Debug, Default)]
pub struct PlantUiOpener {
    pending: Option<Pending>,
}

#[derive(Debug)]
struct Pending {
    server: ServerId,
    local: bool,
    /// 启动任务做成的时刻；还没做完时为 `None`。
    started: Option<Instant>,
}

impl PlantUiOpener {
    /// 点了「启动 rs-server」。`local`：点的是不是本机那一台。再点一次就从头等。
    pub fn arm(&mut self, server: ServerId, local: bool) {
        self.pending = Some(Pending {
            server,
            local,
            started: None,
        });
    }

    /// 有任务做完了。等的那个没做成就作罢（失败另有提示）；不是本机那一台，就在这时说明不开的原因。
    pub fn on_job_finished(
        &mut self,
        server: ServerId,
        kind: JobKind,
        exit_code: i32,
        now: Instant,
    ) -> Option<Verdict> {
        let pending = self.pending.as_mut().filter(|p| {
            p.server == server && p.started.is_none() && kind == JobKind::Start(Svc::RsServer)
        })?;
        if exit_code != 0 {
            self.pending = None;
            return None;
        }
        if !pending.local {
            self.pending = None;
            return Some(Verdict::Skip(NOT_LOCAL));
        }
        pending.started = Some(now);
        None
    }

    /// 每收完一批事件看一眼当前那一台；`rs_server` 是快照里 rs-server 的状态和地址。
    /// 任务做成了、rs-server 也正常了就开，只开这一次。
    pub fn poll(
        &mut self,
        server: ServerId,
        rs_server: Option<(SvcState, &str)>,
        now: Instant,
    ) -> Option<Verdict> {
        let pending = self.pending.as_ref()?;
        if pending.server != server {
            // 换到别的服务器上了，那一台的任务结果不再送到这里，等不到。
            self.pending = None;
            return None;
        }
        let started = pending.started?;
        if let Some((SvcState::Ok, url)) = rs_server
            && !url.is_empty()
        {
            self.pending = None;
            return Some(Verdict::Open(url.to_string()));
        }
        if now.saturating_duration_since(started) > PATIENCE {
            self.pending = None;
            return Some(Verdict::Skip(TOO_SLOW));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "http://127.0.0.1:9098/";
    const START: JobKind = JobKind::Start(Svc::RsServer);

    fn armed(local: bool) -> (PlantUiOpener, Instant) {
        let mut opener = PlantUiOpener::default();
        opener.arm(1, local);
        (opener, Instant::now())
    }

    fn up() -> Option<(SvcState, &'static str)> {
        Some((SvcState::Ok, URL))
    }

    #[test]
    fn opens_once_after_the_start_succeeds_and_rs_server_is_up() {
        let (mut o, t) = armed(true);
        assert_eq!(o.on_job_finished(1, START, 0, t), None);
        assert_eq!(o.poll(1, up(), t), Some(Verdict::Open(URL.into())));
        assert_eq!(o.poll(1, up(), t), None, "只开一次");
    }

    #[test]
    fn waits_for_rs_server_to_be_up_with_an_address() {
        let (mut o, t) = armed(true);
        o.on_job_finished(1, START, 0, t);
        assert_eq!(o.poll(1, Some((SvcState::Waiting, URL)), t), None);
        assert_eq!(o.poll(1, Some((SvcState::Ok, "")), t), None, "没有地址不开");
        assert_eq!(o.poll(1, None, t), None);
        let later = t + Duration::from_secs(20);
        assert_eq!(o.poll(1, up(), later), Some(Verdict::Open(URL.into())));
    }

    #[test]
    fn an_old_ok_before_the_start_finishes_does_not_count() {
        let (mut o, t) = armed(true);
        assert_eq!(o.poll(1, up(), t), None);
        assert_eq!(o.on_job_finished(1, START, 0, t), None);
        assert_eq!(o.poll(1, up(), t), Some(Verdict::Open(URL.into())));
    }

    #[test]
    fn a_slow_start_is_left_to_the_stack_s_own_timeout() {
        let (mut o, t) = armed(true);
        let much_later = t + Duration::from_secs(600);
        assert_eq!(o.poll(1, None, much_later), None);
        assert_eq!(o.on_job_finished(1, START, 0, much_later), None);
        assert_eq!(o.poll(1, up(), much_later), Some(Verdict::Open(URL.into())));
    }

    #[test]
    fn a_failed_start_is_dropped_quietly() {
        let (mut o, t) = armed(true);
        assert_eq!(o.on_job_finished(1, START, 1, t), None);
        assert_eq!(o.poll(1, up(), t), None);
        assert_eq!(
            o.poll(1, None, t + PATIENCE * 2),
            None,
            "作罢后也不再提示太慢"
        );
    }

    #[test]
    fn other_jobs_and_other_servers_do_not_count() {
        let (mut o, t) = armed(true);
        assert_eq!(
            o.on_job_finished(1, JobKind::Start(Svc::Backend), 0, t),
            None
        );
        assert_eq!(
            o.on_job_finished(1, JobKind::Restart(Svc::RsServer), 0, t),
            None
        );
        assert_eq!(o.on_job_finished(1, JobKind::Up, 0, t), None);
        assert_eq!(o.on_job_finished(2, START, 0, t), None);
        assert_eq!(o.poll(1, up(), t), None);
    }

    #[test]
    fn a_later_job_does_not_restart_the_patience() {
        let (mut o, t) = armed(true);
        o.on_job_finished(1, START, 0, t);
        let late = t + PATIENCE + Duration::from_secs(1);
        assert_eq!(o.on_job_finished(1, START, 0, late), None);
        assert_eq!(o.poll(1, None, late), Some(Verdict::Skip(TOO_SLOW)));
    }

    #[test]
    fn another_machine_gets_the_reason_instead() {
        let (mut o, t) = armed(false);
        assert_eq!(
            o.on_job_finished(1, START, 0, t),
            Some(Verdict::Skip(NOT_LOCAL))
        );
        assert_eq!(o.poll(1, up(), t), None);
    }

    #[test]
    fn another_machine_that_fails_to_start_says_nothing_more() {
        let (mut o, t) = armed(false);
        assert_eq!(o.on_job_finished(1, START, 2, t), None);
    }

    #[test]
    fn gives_up_when_rs_server_does_not_show_up_after_the_start() {
        let (mut o, t) = armed(true);
        o.on_job_finished(1, START, 0, t);
        let waiting = Some((SvcState::Waiting, URL));
        assert_eq!(o.poll(1, waiting, t + PATIENCE), None, "正好到点还等");
        let late = t + PATIENCE + Duration::from_secs(1);
        assert_eq!(o.poll(1, waiting, late), Some(Verdict::Skip(TOO_SLOW)));
        assert_eq!(o.poll(1, up(), late), None);
    }

    #[test]
    fn switching_servers_drops_it() {
        let (mut o, t) = armed(true);
        o.on_job_finished(1, START, 0, t);
        assert_eq!(o.poll(2, up(), t), None);
        assert_eq!(o.poll(1, up(), t), None);
    }

    #[test]
    fn clicking_again_waits_for_the_new_start() {
        let (mut o, t) = armed(true);
        o.on_job_finished(1, START, 0, t);
        o.arm(1, true);
        assert_eq!(o.poll(1, up(), t), None, "第二次点的任务还没做完");
        let later = t + Duration::from_secs(100);
        o.on_job_finished(1, START, 0, later);
        assert_eq!(o.poll(1, up(), later), Some(Verdict::Open(URL.into())));
    }
}
