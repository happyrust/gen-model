//! 批量升级与历史回滚抽屉（U4）+ 面板端后台自动监听（U6）。
//! 所有网络 I/O（扫描 / 预览 / 传包 / 应用 / 探活 / 历史 / 回滚 / 代理单升 / 摆包）均放后台线程执行，
//! 通过通道回传 UI 事件，不阻塞 GPUI 渲染主线程。

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use deploy_dash_proto as proto;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::DashApp;
use crate::client_store::StoredToken;
use crate::data::upgrade::{self, ApplyOptions, AutoWatchState, Event, Preview, Source, Summary, Target, WatchTick};
use crate::fleet_state::UpgradeBadge;
use crate::ui::sheets::SheetKind;
use crate::ui::tokens::{Tokens, tnum};

const CANARY_SOAK_SECS: u64 = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpgradePhase {
    Idle,
    Previewing,
    Running,
    CanarySoak {
        canary: Target,
        started_at: Instant,
        expect_running: bool,
        rest: Vec<Target>,
        probing: bool,
    },
    Done,
}

#[derive(Clone, Debug)]
pub struct NodeProgress {
    pub name: String,
    pub host: String,
    pub stage: String,
    pub sent_bytes: u64,
    pub total_bytes: u64,
    pub outcome: Option<String>,
    pub agent_note: Option<String>,
    pub skipped: bool,
}

pub struct UpgradeUiState {
    pub source_input: Entity<InputState>,
    pub stage_spec_input: Entity<InputState>,
    pub pre_cmd_input: Entity<InputState>,
    pub show_stage_cfg: bool,
    pub source_dir: String,
    pub source: Option<Source>,
    pub source_error: Option<String>,
    pub stage_running: bool,
    pub stage_lines: Vec<String>,
    pub stage_note: Option<(bool, String)>,
    pub phase: UpgradePhase,
    pub previews: Vec<Preview>,
    pub selected: BTreeSet<String>,
    pub expanded: BTreeSet<String>,
    pub overwrite_modified: BTreeMap<String, BTreeSet<String>>,
    pub canary: bool,
    pub allow_storage_rebuild: bool,
    pub ignore_unhealthy: bool,
    pub no_agent: bool,
    pub progress: BTreeMap<String, NodeProgress>,
    pub log_lines: Vec<String>,
    pub summary: Option<Summary>,
    pub histories: BTreeMap<String, Result<Vec<proto::UpgradeReport>, String>>,
    pub history_loading: bool,
    pub op_note: Option<(bool, String)>,
    pub auto_watch: AutoWatchState,
    pub watch_enabled: bool,
    pub watch_status: String,
    pub watch_active_pkg: Option<(String, Source)>,
    pub watch_running: bool,
    /// 本机运行根（`--stack-root` / `deploy-dash.real.toml`）：来源包目录留空时用它。
    pub stack_root: Option<PathBuf>,
}

impl UpgradeUiState {
    pub fn new(initial: &crate::client_store::UpgradeSettings, window: &mut Window, cx: &mut App) -> Self {
        let mk = |window: &mut Window, cx: &mut App, ph: &str, val: &str| {
            let ph = ph.to_string();
            let val = val.to_string();
            cx.new(|cx| {
                let mut s = InputState::new(window, cx).placeholder(ph);
                s.set_value(val, window, cx);
                s
            })
        };
        let source_input = mk(window, cx, "留空 = 使用本机运行包（自动扫 bin/ www/ config/ …）", &initial.source_dir);
        let stage_spec_input = mk(window, cx, "摆包脚本 New-StackRelease.ps1 或发行说明（可空）", &initial.stage_spec);
        let pre_cmd_input = mk(window, cx, "摆包前先执行的命令（可空，支持 {source}）", &initial.pre_command);
        let mut st = Self {
            source_input,
            stage_spec_input,
            pre_cmd_input,
            show_stage_cfg: false,
            source_dir: initial.source_dir.clone(),
            source: None,
            source_error: None,
            stage_running: false,
            stage_lines: Vec::new(),
            stage_note: None,
            phase: UpgradePhase::Idle,
            previews: Vec::new(),
            selected: BTreeSet::new(),
            expanded: BTreeSet::new(),
            overwrite_modified: BTreeMap::new(),
            canary: true,
            allow_storage_rebuild: false,
            ignore_unhealthy: false,
            no_agent: false,
            progress: BTreeMap::new(),
            log_lines: Vec::new(),
            summary: None,
            histories: BTreeMap::new(),
            history_loading: false,
            op_note: None,
            auto_watch: AutoWatchState::new(),
            watch_enabled: false,
            watch_status: "未开启".to_string(),
            watch_active_pkg: None,
            watch_running: false,
            stack_root: None,
        };
        if !st.source_dir.trim().is_empty() {
            st.reload_source_local();
        }
        st
    }

    pub fn reload_source_local(&mut self) {
        let dir = self.source_dir.trim();
        let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_else(|| PathBuf::from("."));
        let explicit = (!dir.is_empty()).then(|| std::path::Path::new(dir));
        match upgrade::resolve_source(explicit, &exe_dir, self.stack_root.as_deref()) {
            Ok(src) => {
                let problems = src.verify();
                if problems.is_empty() {
                    self.source = Some(src);
                    self.source_error = None;
                } else {
                    self.source = None;
                    let head: Vec<String> = problems.into_iter().take(4).collect();
                    self.source_error = Some(format!("来源包不完整：{}", head.join("；")));
                }
            }
            Err(e) => {
                self.source = None;
                self.source_error = Some(e);
            }
        }
    }
}

fn mb_text(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

fn outcome_label(o: proto::UpgradeOutcome) -> (&'static str, bool) {
    match o {
        proto::UpgradeOutcome::Ok => ("成功", true),
        proto::UpgradeOutcome::NothingToDo => ("无需更新", true),
        proto::UpgradeOutcome::RolledBack => ("已自动换回", false),
        proto::UpgradeOutcome::Failed => ("失败", false),
        proto::UpgradeOutcome::Unknown => ("未知", false),
    }
}

impl DashApp {
    pub(crate) fn open_upgrade_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_sheet(SheetKind::Upgrade, window, cx);
        // 来源包目录留空时用本机运行根：打开就解析一次
        if self.upgrade.source.is_none() {
            self.upgrade.reload_source_local();
        }
        if self.upgrade.source.is_some() && self.upgrade.previews.is_empty() && self.upgrade.phase != UpgradePhase::Previewing {
            self.refresh_upgrade_previews(window, cx);
        }
    }

    /// 收集服务器列表中所有远程服务器作为升级目标。
    pub(crate) fn upgrade_targets(&self) -> Vec<Target> {
        let mut out = Vec::new();
        for s in self.fleet.servers() {
            if s.local {
                continue;
            }
            let Some(e) = self.entries.get(&s.id) else { continue };
            let token = e.token.secret().map(|t| t.expose().to_string()).unwrap_or_default();
            let upgrade_key = match &e.upgrade_key {
                StoredToken::Present(k) => k.expose().to_string(),
                _ => String::new(),
            };
            out.push(Target {
                name: e.name.clone(),
                host: e.address.clone(),
                port: e.port,
                token,
                upgrade_key,
                auto_upgrade: e.auto_upgrade,
            });
        }
        out
    }

    pub(crate) fn sync_upgrade_settings_from_inputs(&mut self, cx: &mut Context<Self>) {
        let src = self.upgrade.source_input.read(cx).value().trim().to_string();
        let spec = self.upgrade.stage_spec_input.read(cx).value().trim().to_string();
        let pre = self.upgrade.pre_cmd_input.read(cx).value().trim().to_string();
        let changed = self.panel.upgrade.source_dir != src
            || self.panel.upgrade.stage_spec != spec
            || self.panel.upgrade.pre_command != pre;
        self.upgrade.source_dir = src.clone();
        if changed {
            self.panel.upgrade.source_dir = src;
            self.panel.upgrade.stage_spec = spec;
            self.panel.upgrade.pre_command = pre;
            self.save_panel();
        }
    }

    pub(crate) fn pick_upgrade_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择来源包目录（内含 release.json）".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                let text = p.display().to_string();
                let _ = this.update_in(cx, |app, window, cx| {
                    let input = app.upgrade.source_input.clone();
                    input.update(cx, |s, cx| s.set_value(text, window, cx));
                    app.scan_upgrade_source(window, cx);
                });
            }
        })
        .detach();
    }

    pub(crate) fn scan_upgrade_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_upgrade_settings_from_inputs(cx);
        self.upgrade.reload_source_local();
        self.upgrade.previews.clear();
        self.upgrade.selected.clear();
        self.upgrade.op_note = None;
        cx.notify();
        if self.upgrade.source.is_some() {
            self.refresh_upgrade_previews(window, cx);
        }
    }

    pub(crate) fn run_stage_release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.upgrade.stage_running {
            return;
        }
        self.sync_upgrade_settings_from_inputs(cx);
        let dir = PathBuf::from(self.upgrade.source_dir.trim());
        if dir.as_os_str().is_empty() {
            self.upgrade.stage_note = Some((false, "摆包要先填来源包目录（留空只影响「用本机运行包」）".into()));
            cx.notify();
            return;
        }
        let spec = self.panel.upgrade.stage_spec.clone();
        let pre = self.panel.upgrade.pre_command.clone();
        self.upgrade.stage_running = true;
        self.upgrade.stage_lines.clear();
        self.upgrade.stage_note = None;
        let (line_tx, line_rx) = async_channel::unbounded::<String>();
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            while let Ok(line) = line_rx.recv().await {
                let _ = weak.update(cx, |app, cx| {
                    app.upgrade.stage_lines.push(line);
                    if app.upgrade.stage_lines.len() > 200 {
                        let excess = app.upgrade.stage_lines.len() - 200;
                        app.upgrade.stage_lines.drain(..excess);
                    }
                    cx.notify();
                });
            }
        })
        .detach();

        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let spec_path = PathBuf::from(spec.trim());
                    upgrade::stage_release(&dir, &spec_path, &pre, |l| {
                        let _ = line_tx.try_send(l.to_string());
                    })
                })
                .await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.upgrade.stage_running = false;
                match res {
                    Ok(()) => {
                        app.upgrade.stage_note = Some((true, "摆包完成，已重新读取 release.json".into()));
                        app.scan_upgrade_source(window, cx);
                    }
                    Err(e) => {
                        app.upgrade.stage_note = Some((false, e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn refresh_upgrade_previews(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 来源还没读出来（例如首次打开、目录留空）就先解析一次
        if self.upgrade.source.is_none() {
            self.upgrade.reload_source_local();
        }
        let Some(src) = self.upgrade.source.clone() else {
            self.upgrade.source_error = Some("读不到来源包：填一个目录，或者让面板在本机运行根里打开".into());
            cx.notify();
            return;
        };
        let targets = self.upgrade_targets();
        if targets.is_empty() {
            self.upgrade.previews.clear();
            cx.notify();
            return;
        }
        let agent = if self.upgrade.no_agent { None } else { upgrade::agent_exe_beside_panel() };
        self.upgrade.phase = UpgradePhase::Previewing;
        self.upgrade.op_note = None;
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let previews: Vec<Preview> = cx
                .background_executor()
                .spawn(async move {
                    std::thread::scope(|scope| {
                        let handles: Vec<_> = targets
                            .iter()
                            .map(|t| {
                                let src = &src;
                                let agent = agent.as_ref();
                                scope.spawn(move || upgrade::preview(t, src, agent))
                            })
                            .collect();
                        handles.into_iter().filter_map(|h| h.join().ok()).collect()
                    })
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.apply_preview_badges(&previews);
                let prev_sel = app.upgrade.selected.clone();
                let mut next_sel = BTreeSet::new();
                for p in &previews {
                    if p.can_upgrade() && (prev_sel.is_empty() || prev_sel.contains(&p.target.name)) {
                        next_sel.insert(p.target.name.clone());
                    }
                }
                app.upgrade.selected = next_sel;
                app.upgrade.previews = previews;
                app.upgrade.phase = UpgradePhase::Idle;
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn apply_preview_badges(&mut self, previews: &[Preview]) {
        for p in previews {
            let Some(id) = self.fleet.servers().iter().find(|s| s.name == p.target.name).map(|s| s.id) else { continue };
            // `enabled` 现在是「这台能升级」：不是发布包 → Unmanaged；要求密钥却没有 → Disabled
            let badge = if !p.inventory.managed {
                Some(UpgradeBadge::Unmanaged)
            } else if !p.inventory.enabled {
                Some(UpgradeBadge::Disabled)
            } else if p.blocked.iter().any(|b| b.contains("升级密钥")) {
                Some(UpgradeBadge::KeyMismatch)
            } else if p.blocked.iter().any(|b| b.contains("不支持") || b.contains("upgrade.v1")) {
                Some(UpgradeBadge::Unsupported)
            } else if p.order == proto::ReleaseOrder::Same && !p.plan.agent_changes {
                Some(UpgradeBadge::Latest)
            } else {
                Some(UpgradeBadge::Behind(p.components.len() + usize::from(p.plan.agent_changes)))
            };
            let modified = p.modified.len() + p.plan.conflicts.len();
            self.fleet.set_upgrade_state(id, badge, modified);
        }
    }

    pub(crate) fn confirm_start_upgrade(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked: Vec<&Preview> = self
            .upgrade
            .previews
            .iter()
            .filter(|p| p.can_upgrade() && self.upgrade.selected.contains(&p.target.name))
            .collect();
        if picked.is_empty() {
            return;
        }
        let picked_count = picked.len();
        let stop_cnt = picked.iter().filter(|p| p.needs_stop).count();
        let total_bytes: u64 = picked.iter().map(|p| p.upload_bytes).sum();
        let mut desc = format!("即将升级 {picked_count} 台服务器，共传输 {}。", mb_text(total_bytes));
        if stop_cnt > 0 {
            desc += &format!("其中 {stop_cnt} 台需要短暂停止服务（约 1 分钟/台）。");
        } else {
            desc += "这次变动不需要停服务。";
        }
        if self.upgrade.canary && picked_count > 1 {
            desc += "已开启灰度：先升第 1 台，观察 60 秒并二次探活健康后再升其余服务器。";
        }
        if self.upgrade.allow_storage_rebuild {
            desc += "注意：已勾选「允许重建存储」。";
        }
        let weak = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let weak = weak.clone();
            alert
                .title(format!("开始升级 {picked_count} 台服务器？"))
                .description(desc.clone())
                .show_cancel(true)
                .ok_text("开始升级")
                .ok_variant(ButtonVariant::Primary)
                .cancel_text("取消")
                .on_ok(move |_, window, cx| {
                    let _ = weak.update(cx, |app, cx| app.start_upgrade_round(window, cx));
                    true
                })
        });
    }

    pub(crate) fn start_upgrade_round(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(src) = self.upgrade.source.clone() else { return };
        let targets: Vec<Target> = self
            .upgrade
            .previews
            .iter()
            .filter(|p| p.can_upgrade() && self.upgrade.selected.contains(&p.target.name))
            .map(|p| p.target.clone())
            .collect();
        if targets.is_empty() {
            return;
        }
        let mut overwrite = Vec::new();
        for t in &targets {
            if let Some(paths) = self.upgrade.overwrite_modified.get(&t.name) {
                overwrite.extend(paths.iter().cloned());
            }
        }
        let expect_first_running = self
            .upgrade
            .previews
            .iter()
            .find(|p| p.target.name == targets[0].name)
            .is_some_and(|p| p.inventory.services_running);
        let opts = ApplyOptions {
            wait_idle_secs: 300,
            allow_storage_rebuild: self.upgrade.allow_storage_rebuild,
            ignore_unhealthy: self.upgrade.ignore_unhealthy,
            overwrite_modified: overwrite,
            no_agent: self.upgrade.no_agent,
            canary: self.upgrade.canary && targets.len() > 1,
            parallel_uploads: self.panel.upgrade.parallel_uploads.max(1) as usize,
        };
        let agent = if opts.no_agent { None } else { upgrade::agent_exe_beside_panel() };

        self.upgrade.phase = UpgradePhase::Running;
        self.upgrade.summary = None;
        self.upgrade.log_lines.clear();
        self.upgrade.op_note = None;
        self.upgrade.progress.clear();
        for t in &targets {
            self.upgrade.progress.insert(
                t.name.clone(),
                NodeProgress {
                    name: t.name.clone(),
                    host: format!("{}:{}", t.host, t.port),
                    stage: "等待中…".into(),
                    sent_bytes: 0,
                    total_bytes: 0,
                    outcome: None,
                    agent_note: None,
                    skipped: false,
                },
            );
        }

        let canary_mode = opts.canary;
        let first_target = targets[0].clone();
        let rest_targets: Vec<Target> = targets.iter().skip(1).cloned().collect();

        self.spawn_round_worker(src, targets, agent, opts, canary_mode.then_some((first_target, expect_first_running, rest_targets)), window, cx);
        cx.notify();
    }

    fn spawn_round_worker(
        &mut self,
        src: Source,
        targets: Vec<Target>,
        agent: Option<proto::UpgradeAgentExe>,
        opts: ApplyOptions,
        canary_follow: Option<(Target, bool, Vec<Target>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (ev_tx, ev_rx) = async_channel::unbounded::<Event>();
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            while let Ok(ev) = ev_rx.recv().await {
                let _ = weak.update(cx, |app, cx| {
                    app.handle_upgrade_event(ev);
                    cx.notify();
                });
            }
        })
        .detach();

        cx.spawn_in(window, async move |this, cx| {
            let summary = cx
                .background_executor()
                .spawn(async move {
                    upgrade::run_round(&src, &targets, agent.as_ref(), &opts, |ev| {
                        let _ = ev_tx.try_send(ev);
                    })
                })
                .await;
            let _ = this.update_in(cx, |app, window, cx| {
                let canary_hit = canary_follow.is_some()
                    && !summary.any_failed()
                    && summary.results.iter().any(|r| !r.skipped && r.outcome.is_empty());
                if let Some((canary, expect_running, rest)) = canary_follow
                    && canary_hit
                    && !rest.is_empty()
                {
                    app.upgrade.summary = Some(summary);
                    app.upgrade.phase = UpgradePhase::CanarySoak {
                        canary: canary.clone(),
                        started_at: Instant::now(),
                        expect_running,
                        rest,
                        probing: false,
                    };
                    app.upgrade.log_lines.push(format!("{}：首台升级完成，进入 60 秒灰度观察…", canary.name));
                } else {
                    if let Some(prev) = &mut app.upgrade.summary {
                        prev.results.extend(summary.results.clone());
                    } else {
                        app.upgrade.summary = Some(summary);
                    }
                    app.upgrade.phase = UpgradePhase::Done;
                    app.refresh_upgrade_previews(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_upgrade_event(&mut self, ev: Event) {
        match ev {
            Event::Preview(p) => {
                if let Some(np) = self.upgrade.progress.get_mut(&p.target.name) {
                    np.total_bytes = p.upload_bytes;
                    np.agent_note = p.agent_note.clone();
                }
            }
            Event::Note { name, text } => {
                self.upgrade.log_lines.push(format!("{name}：{text}"));
                if let Some(np) = self.upgrade.progress.get_mut(&name) {
                    np.stage = text;
                }
            }
            Event::Uploading { name, sent, total } => {
                if let Some(np) = self.upgrade.progress.get_mut(&name) {
                    np.sent_bytes = sent;
                    np.total_bytes = total;
                    np.stage = format!("传输中 {}/{}", mb_text(sent), mb_text(total));
                }
            }
            Event::Applying { name, step } => {
                self.upgrade.log_lines.push(format!("{name}：{step}"));
                if let Some(np) = self.upgrade.progress.get_mut(&name) {
                    np.stage = step;
                }
            }
            Event::Applied(r) => {
                let text = if r.outcome.is_empty() {
                    let is_noop = r.report.as_ref().is_some_and(|rep| rep.outcome == proto::UpgradeOutcome::NothingToDo);
                    if is_noop { "无需更新（已是最新）".to_string() } else { "成功".to_string() }
                } else {
                    r.outcome.clone()
                };
                self.upgrade.log_lines.push(format!("{}：{text}", r.name));
                if let Some(np) = self.upgrade.progress.get_mut(&r.name) {
                    np.stage = text;
                    np.outcome = Some(r.outcome);
                    np.agent_note = r.agent_note;
                    np.skipped = r.skipped;
                }
            }
            Event::CanaryReached { name } => {
                self.upgrade.log_lines.push(format!("{name}：第 1 台已完成（灰度暂停）"));
            }
        }
        if self.upgrade.log_lines.len() > 300 {
            let excess = self.upgrade.log_lines.len() - 300;
            self.upgrade.log_lines.drain(..excess);
        }
    }

    /// 每秒由 `DashApp` 心跳调用：驱动灰度 60 秒观察自动探活与续升。
    pub(crate) fn tick_upgrade_soak(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let UpgradePhase::CanarySoak { canary, started_at, expect_running, rest, probing } = &mut self.upgrade.phase else {
            return;
        };
        if *probing || started_at.elapsed() < Duration::from_secs(CANARY_SOAK_SECS) {
            return;
        }
        *probing = true;
        let canary = canary.clone();
        let expect_running = *expect_running;
        let rest = rest.clone();
        self.probe_and_continue_canary(canary, expect_running, rest, window, cx);
    }

    pub(crate) fn probe_and_continue_canary(
        &mut self,
        canary: Target,
        expect_running: bool,
        rest: Vec<Target>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let UpgradePhase::CanarySoak { probing, .. } = &mut self.upgrade.phase {
            *probing = true;
        }
        self.upgrade.log_lines.push(format!("{}：开始二次探活健康检查…", canary.name));
        cx.spawn_in(window, async move |this, cx| {
            let probe = cx
                .background_executor()
                .spawn(async move { upgrade::probe_canary_health(&canary, expect_running) })
                .await;
            let _ = this.update_in(cx, |app, window, cx| {
                match probe {
                    Ok(()) => {
                        let Some(src) = app.upgrade.source.clone() else {
                            app.upgrade.phase = UpgradePhase::Done;
                            return;
                        };
                        app.upgrade.log_lines.push(format!("灰度探活健康，继续升级其余 {} 台…", rest.len()));
                        let mut overwrite = Vec::new();
                        for t in &rest {
                            if let Some(paths) = app.upgrade.overwrite_modified.get(&t.name) {
                                overwrite.extend(paths.iter().cloned());
                            }
                        }
                        let opts = ApplyOptions {
                            wait_idle_secs: 300,
                            allow_storage_rebuild: app.upgrade.allow_storage_rebuild,
                            ignore_unhealthy: app.upgrade.ignore_unhealthy,
                            overwrite_modified: overwrite,
                            no_agent: app.upgrade.no_agent,
                            canary: false,
                            parallel_uploads: app.panel.upgrade.parallel_uploads.max(1) as usize,
                        };
                        let agent = if opts.no_agent { None } else { upgrade::agent_exe_beside_panel() };
                        app.upgrade.phase = UpgradePhase::Running;
                        app.spawn_round_worker(src, rest, agent, opts, None, window, cx);
                    }
                    Err(e) => {
                        app.upgrade.log_lines.push(format!("灰度探活未通过：{e}，已中止其余服务器"));
                        for t in &rest {
                            if let Some(np) = app.upgrade.progress.get_mut(&t.name) {
                                np.stage = "跳过：首台灰度探活未通过".into();
                                np.outcome = Some("跳过：首台灰度探活未通过".into());
                                np.skipped = true;
                            }
                            if let Some(sum) = &mut app.upgrade.summary {
                                sum.results.push(upgrade::Applied {
                                    name: t.name.clone(),
                                    outcome: "跳过：首台灰度探活未通过".into(),
                                    report: None,
                                    skipped: true,
                                    agent_note: None,
                                });
                            }
                        }
                        app.upgrade.phase = UpgradePhase::Done;
                        app.upgrade.op_note = Some((false, e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn abort_canary_rest(&mut self, cx: &mut Context<Self>) {
        let UpgradePhase::CanarySoak { rest, .. } = &self.upgrade.phase else { return };
        for t in rest.clone() {
            if let Some(np) = self.upgrade.progress.get_mut(&t.name) {
                np.stage = "跳过：用户中止其余服务器".into();
                np.outcome = Some("跳过：用户中止".into());
                np.skipped = true;
            }
            if let Some(sum) = &mut self.upgrade.summary {
                sum.results.push(upgrade::Applied {
                    name: t.name,
                    outcome: "跳过：用户中止".into(),
                    report: None,
                    skipped: true,
                    agent_note: None,
                });
            }
        }
        self.upgrade.log_lines.push("已中止其余服务器升级".into());
        self.upgrade.phase = UpgradePhase::Done;
        cx.notify();
    }

    pub(crate) fn load_upgrade_histories(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let targets = self.upgrade_targets();
        if targets.is_empty() || self.upgrade.history_loading {
            return;
        }
        self.upgrade.history_loading = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let map: BTreeMap<String, Result<Vec<proto::UpgradeReport>, String>> = cx
                .background_executor()
                .spawn(async move {
                    let mut out = BTreeMap::new();
                    for t in targets {
                        out.insert(t.name.clone(), upgrade::history(&t, 6));
                    }
                    out
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.upgrade.histories = map;
                app.upgrade.history_loading = false;
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn confirm_rollback(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        let name = target.name.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let weak = weak.clone();
            let target = target.clone();
            alert
                .title(format!("将 {name} 换回上一版本？"))
                .description("会短暂停止正在运行的服务，用升级前保留的备份还原后再启动检查。")
                .show_cancel(true)
                .ok_text("确认换回")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("取消")
                .on_ok(move |_, window, cx| {
                    let _ = weak.update(cx, |app, cx| app.run_rollback(target.clone(), window, cx));
                    true
                })
        });
    }

    fn run_rollback(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let tname = target.name.clone();
        self.upgrade.op_note = Some((true, format!("{tname}：正在执行回滚…")));
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let applied = cx
                .background_executor()
                .spawn(async move { upgrade::rollback(&target, 300, |_| {}) })
                .await;
            let _ = this.update_in(cx, |app, window, cx| {
                let ok = applied.outcome.is_empty() && !applied.skipped;
                let msg = if ok {
                    format!("{tname}：已回滚到上一版")
                } else {
                    format!("{tname}：{}", applied.outcome)
                };
                app.upgrade.op_note = Some((ok, msg.clone()));
                window.push_notification(
                    if ok { Notification::success(msg).title("回滚完成") } else { Notification::error(msg).title("回滚未通过") },
                    cx,
                );
                if ok {
                    app.load_upgrade_histories(window, cx);
                    app.refresh_upgrade_previews(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn run_agent_upgrade(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent) = upgrade::agent_exe_beside_panel() else {
            self.upgrade.op_note = Some((false, "面板 exe 旁边找不到 deploy-dash-agent.exe".into()));
            cx.notify();
            return;
        };
        let tname = target.name.clone();
        self.upgrade.op_note = Some((true, format!("{tname}：正在单独升级代理…")));
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res: Result<String, String> = cx
                .background_executor()
                .spawn(async move {
                    let (session, _) = upgrade::transfer_agent_only(&target, &agent, |_| {})?;
                    upgrade::apply_agent(&target, &session, |_| {})
                })
                .await;
            let _ = this.update_in(cx, |app, window, cx| {
                match res {
                    Ok(msg) => {
                        app.upgrade.op_note = Some((true, format!("{tname}：{msg}")));
                        window.push_notification(Notification::success(msg).title(format!("{tname} 代理升级")), cx);
                        app.refresh_upgrade_previews(window, cx);
                    }
                    Err(e) => {
                        app.upgrade.op_note = Some((false, format!("{tname} 代理升级失败：{e}")));
                        window.push_notification(Notification::error(e).title(format!("{tname} 代理升级失败")), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// U6 后台来源包自动监听（每 5 秒由 DashApp 定时器触发）。
    pub(crate) fn tick_auto_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.upgrade.watch_enabled || self.upgrade.watch_running || self.upgrade.phase == UpgradePhase::Running {
            return;
        }
        let dir = self.upgrade.source_dir.trim();
        // 留空 = 监听本机运行根（扫出来的合成清单也在那儿）
        let path = if dir.is_empty() {
            match self.upgrade.stack_root.clone() {
                Some(p) => p,
                None => {
                    self.upgrade.watch_status = "没设置来源包目录，也没找到本机运行根".into();
                    return;
                }
            }
        } else {
            PathBuf::from(dir)
        };
        let now = Instant::now();
        match self.upgrade.auto_watch.poll_source(&path, now) {
            WatchTick::Idle => {}
            WatchTick::WaitingStability { secs_left } => {
                self.upgrade.watch_status = format!("检测到新包变化，等待 {secs_left} 秒稳定期…");
                cx.notify();
            }
            WatchTick::InvalidSource(e) => {
                self.upgrade.watch_status = format!("来源包暂不可用：{e}");
                self.upgrade.watch_active_pkg = None;
                cx.notify();
            }
            WatchTick::Ready { pkg_sha, source } => {
                self.upgrade.watch_status = format!("来源包已稳定（{} / {}）", source.release.name, source.release.version);
                self.upgrade.watch_active_pkg = Some((pkg_sha, source.clone()));
                self.upgrade.source = Some(source);
                self.upgrade.source_error = None;
                cx.notify();
            }
        }
        let Some((pkg_sha, src)) = self.upgrade.watch_active_pkg.clone() else { return };
        let auto_targets: Vec<Target> = self.upgrade_targets().into_iter().filter(|t| t.auto_upgrade).collect();
        let due = self.upgrade.auto_watch.eligible_targets(&pkg_sha, &auto_targets, now);
        if due.is_empty() {
            return;
        }
        self.upgrade.watch_running = true;
        self.upgrade.watch_status = format!("自动升级 {} 台…", due.len());
        let opts = ApplyOptions {
            wait_idle_secs: 300,
            allow_storage_rebuild: false,
            ignore_unhealthy: false,
            overwrite_modified: Vec::new(),
            no_agent: false,
            canary: false,
            parallel_uploads: self.panel.upgrade.parallel_uploads.max(1) as usize,
        };
        let agent = upgrade::agent_exe_beside_panel();
        cx.spawn_in(window, async move |this, cx| {
            let summary = cx
                .background_executor()
                .spawn(async move { upgrade::run_round(&src, &due, agent.as_ref(), &opts, |_| {}) })
                .await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.upgrade.watch_running = false;
                let notes = app.upgrade.auto_watch.record_round(&pkg_sha, &summary, Instant::now());
                if !notes.is_empty() {
                    app.upgrade.watch_status = notes.join("；");
                    for n in notes {
                        app.upgrade.log_lines.push(format!("[自动监听] {n}"));
                    }
                } else {
                    app.upgrade.watch_status = "自动监听：已完成一轮".into();
                }
                window.push_notification(Notification::info(app.upgrade.watch_status.clone()).title("后台自动升级"), cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn upgrade_sheet(&self, t: &Tokens, weak: WeakEntity<DashApp>, _cx: &App) -> AnyElement {
        let u = &self.upgrade;
        let targets = self.upgrade_targets();
        let busy = matches!(u.phase, UpgradePhase::Previewing | UpgradePhase::Running | UpgradePhase::CanarySoak { .. }) || u.stage_running;

        // 1. 来源包与摆包
        let w_pick = weak.clone();
        let w_scan = weak.clone();
        let w_toggle_stage = weak.clone();
        let w_stage = weak.clone();
        let w_watch = weak.clone();
        let source_card = v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .border_1()
            .border_color(t.line)
            .rounded(t.radius_lg)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(Input::new(&u.source_input).small().disabled(busy)))
                    .child(Button::new("upg-pick").outline().small().icon(IconName::FolderOpen).label("选择…").disabled(busy).on_click(move |_, w, c| {
                        let _ = w_pick.update(c, |app, cx| app.pick_upgrade_source(w, cx));
                    }))
                    .child(Button::new("upg-scan").outline().small().icon(IconName::RefreshCw).label("扫描").disabled(busy).on_click(move |_, w, c| {
                        let _ = w_scan.update(c, |app, cx| app.scan_upgrade_source(w, cx));
                    }))
                    .child(Button::new("upg-stage-toggle").ghost().small().label(if u.show_stage_cfg { "收起摆包" } else { "摆包设置" }).on_click(move |_, _, c| {
                        let _ = w_toggle_stage.update(c, |app, cx| {
                            app.upgrade.show_stage_cfg = !app.upgrade.show_stage_cfg;
                            cx.notify();
                        });
                    })),
            )
            .when_some(u.source.as_ref(), |this, src| {
                this.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .text_xs()
                        .child(Tag::info().small().child(format!("{} {}", src.release.name, src.release.version)))
                        .when(!src.release.channel.is_empty(), |r| r.child(Tag::secondary().small().outline().child(src.release.channel.clone())))
                        .child(div().text_color(t.muted).font_features(tnum()).child(format!("{} 个文件 · {}", src.files.len(), mb_text(src.files.iter().map(|f| f.bytes).sum()))))
                        .child(div().text_color(t.muted).child(format!("来源：{}", src.dir.display())))
                        .when(!src.release.created_at.is_empty(), |r| r.child(div().text_color(t.muted).child(format!("建包 {}", src.release.created_at)))),
                )
            })
            .when_some(u.source_error.as_ref(), |this, err| {
                this.child(
                    h_flex()
                        .gap_1p5()
                        .items_start()
                        .text_xs()
                        .text_color(t.bad_text)
                        .child(Icon::new(IconName::CircleX).size_3p5().flex_none())
                        .child(div().flex_1().child(err.clone())),
                )
            })
            .when(u.show_stage_cfg, |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .pt_2()
                        .border_t_1()
                        .border_color(t.line)
                        .child(div().text_xs().text_color(t.muted).child("摆包（New-StackRelease.ps1 -NoZip -Force + 可选前序命令，保存到 panel.toml [upgrade]）"))
                        .child(Input::new(&u.stage_spec_input).small().disabled(busy))
                        .child(Input::new(&u.pre_cmd_input).small().disabled(busy))
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Button::new("upg-stage-run")
                                        .outline()
                                        .small()
                                        .icon(IconName::Play)
                                        .label("一键摆包")
                                        .loading(u.stage_running)
                                        .disabled(busy)
                                        .on_click(move |_, w, c| {
                                            let _ = w_stage.update(c, |app, cx| app.run_stage_release(w, cx));
                                        }),
                                )
                                .when_some(u.stage_note.as_ref(), |row, (ok, msg)| {
                                    row.child(div().text_xs().text_color(if *ok { t.ok } else { t.bad_text }).child(msg.clone()))
                                }),
                        )
                        .when(!u.stage_lines.is_empty(), |col| {
                            col.child(
                                v_flex()
                                    .id("stage-log")
                                    .max_h(px(96.))
                                    .overflow_y_scroll()
                                    .p_2()
                                    .rounded(t.radius)
                                    .bg(t.soft)
                                    .children(u.stage_lines.iter().rev().take(12).rev().map(|l| div().text_xs().font_family(t.mono.clone()).text_color(t.ink2).child(l.clone()))),
                            )
                        }),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .pt_1()
                    .border_t_1()
                    .border_color(t.line)
                    .child(
                        Checkbox::new("upg-watch")
                            .label("后台监听来源包（稳定 30 秒自动升级勾选「自动升级」的节点）")
                            .checked(u.watch_enabled)
                            .on_click(move |checked: &bool, _, cx| {
                                let on = *checked;
                                let _ = w_watch.update(cx, |app, cx| {
                                    app.sync_upgrade_settings_from_inputs(cx);
                                    app.upgrade.watch_enabled = on;
                                    app.upgrade.watch_status = if on { "已开启监听，等待扫描…".into() } else { "已关闭".into() };
                                    cx.notify();
                                });
                            }),
                    )
                    .child(div().flex_1().text_right().text_xs().text_color(t.muted).truncate().child(u.watch_status.clone())),
            );

        // 2. 预览表
        let w_refresh = weak.clone();
        let w_all = weak.clone();
        let w_none = weak.clone();
        let preview_header = h_flex()
            .w_full()
            .gap_2()
            .items_center()
            .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(t.muted).child("目标服务器升级计划"))
            .child(div().flex_1())
            .child(Button::new("upg-sel-all").ghost().xsmall().label("全选可升").disabled(busy).on_click(move |_, _, c| {
                let _ = w_all.update(c, |app, cx| {
                    app.upgrade.selected = app.upgrade.previews.iter().filter(|p| p.can_upgrade()).map(|p| p.target.name.clone()).collect();
                    cx.notify();
                });
            }))
            .child(Button::new("upg-sel-none").ghost().xsmall().label("全不选").disabled(busy).on_click(move |_, _, c| {
                let _ = w_none.update(c, |app, cx| {
                    app.upgrade.selected.clear();
                    cx.notify();
                });
            }))
            .child(Button::new("upg-preview").outline().xsmall().icon(IconName::RefreshCw).label("刷新预览").loading(u.phase == UpgradePhase::Previewing).disabled(busy || u.source.is_none()).on_click(move |_, w, c| {
                let _ = w_refresh.update(c, |app, cx| app.refresh_upgrade_previews(w, cx));
            }));

        let preview_body: AnyElement = if targets.is_empty() {
            let w_srv = weak.clone();
            v_flex()
                .w_full()
                .p_4()
                .gap_2()
                .items_center()
                .border_1()
                .border_color(t.line)
                .rounded(t.radius_lg)
                .child(div().text_sm().text_color(t.muted).child("还没有远程服务器"))
                .child(Button::new("upg-add-srv").outline().small().label("去添加服务器…").on_click(move |_, w, c| {
                    let _ = w_srv.update(c, |app, cx| app.open_sheet(SheetKind::Servers, w, cx));
                }))
                .into_any_element()
        } else if u.previews.is_empty() {
            v_flex()
                .w_full()
                .p_4()
                .items_center()
                .border_1()
                .border_color(t.line)
                .rounded(t.radius_lg)
                .child(div().text_sm().text_color(t.muted).child(if u.phase == UpgradePhase::Previewing { "正在向各服务器拉取清单比对…" } else { "先选来源包并点「刷新预览」" }))
                .into_any_element()
        } else {
            let has_agent_beside = upgrade::agent_exe_beside_panel().is_some();
            v_flex()
                .w_full()
                .border_1()
                .border_color(t.line)
                .rounded(t.radius_lg)
                .overflow_hidden()
                .children(u.previews.iter().enumerate().map(|(ix, p)| {
                    let tname = p.target.name.clone();
                    let cur_ver = p.inventory.release.as_ref().map(|r| r.version.as_str()).unwrap_or("未托管");
                    let can = p.can_upgrade();
                    let checked = u.selected.contains(&tname);
                    let expanded = u.expanded.contains(&tname);
                    let w_chk = weak.clone();
                    let w_exp = weak.clone();
                    let w_ag = weak.clone();
                    let t_chk = tname.clone();
                    let t_exp = tname.clone();
                    let t_for_agent = p.target.clone();
                    let show_agent_btn = has_agent_beside
                        && p.inventory.enabled
                        && p.inventory.agent_exe.as_ref().is_some_and(|a| a.kind == proto::agent_kind::HEADLESS);
                    let plan = &p.plan;
                    let mut row = v_flex()
                        .w_full()
                        .px_3()
                        .py_2()
                        .gap_1p5()
                        .when(ix > 0, |this| this.border_t_1().border_color(t.line))
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Checkbox::new(("upg-chk", ix))
                                        .label(tname.clone())
                                        .checked(checked)
                                        .disabled(!can || busy)
                                        .on_click(move |c: &bool, _, cx| {
                                            let on = *c;
                                            let tn = t_chk.clone();
                                            let _ = w_chk.update(cx, |app, cx| {
                                                if on {
                                                    app.upgrade.selected.insert(tn);
                                                } else {
                                                    app.upgrade.selected.remove(&tn);
                                                }
                                                cx.notify();
                                            });
                                        }),
                                )
                                .child(div().text_xs().text_color(t.muted).font_features(tnum()).child(format!("{}:{}", p.target.host, p.target.port)))
                                .child(Tag::secondary().small().outline().child(cur_ver.to_string()))
                                .when(can, |r| {
                                    r.child(Tag::info().small().child(format!("+{} ~{} -{}", plan.add, plan.replace, plan.delete)))
                                        .child(div().text_xs().text_color(t.muted).font_features(tnum()).child(mb_text(p.upload_bytes)))
                                        .child(Tag::secondary().small().outline().child(if p.needs_stop { "要停服务" } else { "不停服务" }))
                                })
                                .when(!p.modified.is_empty(), |r| r.child(Tag::warning().small().child(format!("改过 {}", p.modified.len()))))
                                .when(!plan.conflicts.is_empty(), |r| r.child(Tag::danger().small().child(format!("冲突 {}", plan.conflicts.len()))))
                                .when(plan.agent_changes, |r| r.child(Tag::info().small().outline().child("代理可升")))
                                .child(div().flex_1())
                                .when(show_agent_btn, |r| {
                                    r.child(
                                        Button::new(("upg-agent", ix))
                                            .ghost()
                                            .xsmall()
                                            .label("单升代理")
                                            .disabled(busy)
                                            .on_click(move |_, w, c| {
                                                let tgt = t_for_agent.clone();
                                                let _ = w_ag.update(c, |app, cx| app.run_agent_upgrade(tgt, w, cx));
                                            }),
                                    )
                                })
                                .child(Button::new(("upg-exp", ix)).ghost().xsmall().label(if expanded { "收起" } else { "明细" }).on_click(move |_, _, c| {
                                    let tn = t_exp.clone();
                                    let _ = w_exp.update(c, |app, cx| {
                                        if !app.upgrade.expanded.remove(&tn) {
                                            app.upgrade.expanded.insert(tn);
                                        }
                                        cx.notify();
                                    });
                                })),
                        );
                    if !p.blocked.is_empty() {
                        row = row.child(div().pl_6().text_xs().text_color(t.bad_text).child(p.blocked.join("；")));
                    }
                    if let Some(note) = &p.agent_note {
                        row = row.child(div().pl_6().text_xs().text_color(t.muted).child(note.clone()));
                    }
                    if expanded {
                        let mut detail = v_flex().ml_6().p_2().gap_1().rounded(t.radius).bg(t.soft).text_xs();
                        if !p.components.is_empty() {
                            detail = detail.child(div().text_color(t.ink2).child(format!("变更部件：{}", p.components.join("、"))));
                        }
                        if let Some(src) = &u.source {
                            let old_map: BTreeMap<&str, (&str, proto::UpgradeFileState)> = p
                                .inventory
                                .files
                                .iter()
                                .map(|f| (f.path.as_str(), (f.sha256.as_str(), f.state)))
                                .collect();
                            let new_set: BTreeSet<&str> = src.files.iter().map(|f| f.path.as_str()).collect();
                            let add_paths: Vec<&str> = src.files.iter().filter(|f| !old_map.contains_key(f.path.as_str())).map(|f| f.path.as_str()).collect();
                            let replace_paths: Vec<&str> = src
                                .files
                                .iter()
                                .filter(|f| old_map.get(f.path.as_str()).is_some_and(|(sha, st)| *sha != f.sha256 && *st != proto::UpgradeFileState::Modified))
                                .map(|f| f.path.as_str())
                                .collect();
                            let delete_paths: Vec<&str> = p
                                .inventory
                                .files
                                .iter()
                                .filter(|f| !new_set.contains(f.path.as_str()) && f.state != proto::UpgradeFileState::Modified)
                                .map(|f| f.path.as_str())
                                .collect();
                            if !add_paths.is_empty() {
                                detail = detail.child(div().text_color(t.ok).child(format!("新增 ({})：{}", add_paths.len(), add_paths.iter().take(6).copied().collect::<Vec<_>>().join("、"))));
                            }
                            if !replace_paths.is_empty() {
                                detail = detail.child(div().text_color(t.accent).child(format!("替换 ({})：{}", replace_paths.len(), replace_paths.iter().take(6).copied().collect::<Vec<_>>().join("、"))));
                            }
                            if !delete_paths.is_empty() {
                                detail = detail.child(div().text_color(t.warn_text).child(format!("删除 ({})：{}", delete_paths.len(), delete_paths.iter().take(6).copied().collect::<Vec<_>>().join("、"))));
                            }
                        } else {
                            detail = detail.child(div().text_color(t.ink2).child(format!("文件变化：新增 {} · 替换 {} · 删除 {}", plan.add, plan.replace, plan.delete)));
                        }
                        if plan.agent_changes {
                            detail = detail.child(div().text_color(t.accent).child("代理 exe 将随本轮更新"));
                        }
                        if !p.modified.is_empty() {
                            detail = detail.child(div().text_color(t.warn_text).child("本机改过的文件（缺省保留；勾上则强行覆盖）："));
                            let picked_ov = u.overwrite_modified.get(&tname);
                            for (mi, path) in p.modified.iter().enumerate() {
                                let w_ov = weak.clone();
                                let tn = tname.clone();
                                let fp = path.clone();
                                let is_ov = picked_ov.is_some_and(|s| s.contains(path));
                                detail = detail.child(
                                    Checkbox::new(("upg-ov", ix * 100 + mi))
                                        .label(format!("覆盖 {path}"))
                                        .checked(is_ov)
                                        .disabled(busy)
                                        .on_click(move |checked: &bool, _, cx| {
                                            let on = *checked;
                                            let tn = tn.clone();
                                            let fp = fp.clone();
                                            let _ = w_ov.update(cx, |app, cx| {
                                                let set = app.upgrade.overwrite_modified.entry(tn).or_default();
                                                if on {
                                                    set.insert(fp);
                                                } else {
                                                    set.remove(&fp);
                                                }
                                                cx.notify();
                                            });
                                        }),
                                );
                            }
                        }
                        if !plan.conflicts.is_empty() {
                            detail = detail.child(div().text_color(t.bad_text).child(format!("冲突（新版放 conflicts\\）：{}", plan.conflicts.join("、"))));
                        }
                        row = row.child(detail);
                    }
                    row
                }))
                .into_any_element()
        };

        // 3. 升级选项
        let w_can = weak.clone();
        let w_reb = weak.clone();
        let w_ign = weak.clone();
        let w_nag = weak.clone();
        let options_row = h_flex()
            .w_full()
            .gap_4()
            .flex_wrap()
            .child(Checkbox::new("upg-canary").label("灰度（首台后等 60 秒二次探活）").checked(u.canary).disabled(busy).on_click(move |c: &bool, _, cx| {
                let v = *c;
                let _ = w_can.update(cx, |app, cx| { app.upgrade.canary = v; cx.notify(); });
            }))
            .child(Checkbox::new("upg-rebuild").label("允许重建存储").checked(u.allow_storage_rebuild).disabled(busy).on_click(move |c: &bool, _, cx| {
                let v = *c;
                let _ = w_reb.update(cx, |app, cx| { app.upgrade.allow_storage_rebuild = v; cx.notify(); });
            }))
            .child(Checkbox::new("upg-ignore").label("忽略服务不健康").checked(u.ignore_unhealthy).disabled(busy).on_click(move |c: &bool, _, cx| {
                let v = *c;
                let _ = w_ign.update(cx, |app, cx| { app.upgrade.ignore_unhealthy = v; cx.notify(); });
            }))
            .child(Checkbox::new("upg-noagent").label("不升代理 exe").checked(u.no_agent).disabled(busy).on_click(move |c: &bool, _, cx| {
                let v = *c;
                let _ = w_nag.update(cx, |app, cx| { app.upgrade.no_agent = v; cx.notify(); });
            }));

        // 4. 运行进度与灰度观察
        let soak_banner = match &u.phase {
            UpgradePhase::CanarySoak { canary, started_at, expect_running, rest, probing } => {
                let elapsed = started_at.elapsed().as_secs();
                let left = CANARY_SOAK_SECS.saturating_sub(elapsed);
                let w_now = weak.clone();
                let w_abort = weak.clone();
                let c_tgt = canary.clone();
                let r_tgts = rest.clone();
                let exp = *expect_running;
                Some(
                    h_flex()
                        .w_full()
                        .p_3()
                        .gap_3()
                        .items_center()
                        .rounded(t.radius_lg)
                        .bg(t.soft)
                        .border_1()
                        .border_color(t.accent.opacity(0.4))
                        .child(Spinner::new().small().color(t.accent))
                        .child(div().flex_1().text_xs().child(if *probing {
                            format!("正在对 {} 做灰度二次探活…", canary.name)
                        } else {
                            format!("{} 灰度观察中：{left} 秒后自动探活并升级其余 {} 台", canary.name, rest.len())
                        }))
                        .child(
                            Button::new("upg-soak-now")
                                .primary()
                                .xsmall()
                                .label("立即探活并继续")
                                .disabled(*probing)
                                .on_click(move |_, w, c| {
                                    let ct = c_tgt.clone();
                                    let rt = r_tgts.clone();
                                    let _ = w_now.update(c, |app, cx| app.probe_and_continue_canary(ct, exp, rt, w, cx));
                                }),
                        )
                        .child(Button::new("upg-soak-abort").danger().outline().xsmall().label("中止其余服务器").disabled(*probing).on_click(move |_, _, c| {
                            let _ = w_abort.update(c, |app, cx| app.abort_canary_rest(cx));
                        })),
                )
            }
            _ => None,
        };

        let progress_box = (!u.progress.is_empty()).then(|| {
            v_flex()
                .w_full()
                .gap_2()
                .p_3()
                .border_1()
                .border_color(t.line)
                .rounded(t.radius_lg)
                .children(u.progress.values().enumerate().map(|(ix, np)| {
                    let pct = if np.total_bytes > 0 {
                        (np.sent_bytes as f32 / np.total_bytes as f32 * 100.0).clamp(0.0, 100.0)
                    } else if np.outcome.as_deref() == Some("") {
                        100.0
                    } else {
                        0.0
                    };
                    let color = match (&np.outcome, np.skipped) {
                        (_, true) => t.muted,
                        (Some(o), false) if o.is_empty() => t.ok,
                        (Some(_), false) => t.bad_text,
                        (None, _) => t.ink,
                    };
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(np.name.clone()))
                                .child(div().text_xs().text_color(t.muted).child(np.host.clone()))
                                .child(div().flex_1().text_right().text_xs().text_color(color).truncate().child(np.stage.clone())),
                        )
                        .when(np.total_bytes > 0, |col| col.child(Progress::new(("upg-prog", ix)).small().value(pct)))
                        .when_some(np.agent_note.as_ref(), |col, n| col.child(div().text_xs().text_color(t.muted).child(n.clone())))
                }))
                .when(!u.log_lines.is_empty(), |col| {
                    col.child(
                        v_flex()
                            .id("upg-logs")
                            .max_h(px(120.))
                            .overflow_y_scroll()
                            .p_2()
                            .rounded(t.radius)
                            .bg(t.soft)
                            .children(u.log_lines.iter().rev().take(30).rev().map(|l| div().text_xs().font_family(t.mono.clone()).text_color(t.ink2).child(l.clone()))),
                    )
                })
        });

        let summary_box = (u.phase == UpgradePhase::Done)
            .then(|| u.summary.as_ref())
            .flatten()
            .map(|s| {
                let ok_cnt = s.results.iter().filter(|r| !r.skipped && r.outcome.is_empty()).count();
                let fail_cnt = s.results.iter().filter(|r| !r.skipped && !r.outcome.is_empty()).count();
                let skip_cnt = s.results.iter().filter(|r| r.skipped).count();
                let has_err = fail_cnt > 0;
                h_flex()
                    .w_full()
                    .p_2p5()
                    .gap_2()
                    .items_center()
                    .rounded(t.radius)
                    .bg(if has_err { t.bad.opacity(0.10) } else { t.soft })
                    .child(Icon::new(if has_err { IconName::CircleX } else { IconName::CircleCheck }).size_4().text_color(if has_err { t.bad_text } else { t.ok }))
                    .child(div().text_xs().text_color(if has_err { t.bad_text } else { t.ink }).child(format!("本轮结果：成功 {ok_cnt} 台 · 失败/换回 {fail_cnt} 台 · 跳过 {skip_cnt} 台")))
            });

        // 5. 历史报告与回滚
        let w_hist = weak.clone();
        let history_header = h_flex()
            .w_full()
            .items_center()
            .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(t.muted).child("升级历史与一键回滚"))
            .child(div().flex_1())
            .child(
                Button::new("upg-load-hist")
                    .outline()
                    .xsmall()
                    .icon(IconName::Undo2)
                    .label("加载历史报告")
                    .loading(u.history_loading)
                    .disabled(targets.is_empty())
                    .on_click(move |_, w, c| {
                        let _ = w_hist.update(c, |app, cx| app.load_upgrade_histories(w, cx));
                    }),
            );
        let history_body = (!u.histories.is_empty()).then(|| {
            v_flex()
                .w_full()
                .gap_2()
                .children(u.histories.iter().enumerate().map(|(ix, (name, res))| {
                    let tgt = targets.iter().find(|x| &x.name == name).cloned();
                    let can_rb = self
                        .upgrade
                        .previews
                        .iter()
                        .find(|p| &p.target.name == name)
                        .map(|p| p.inventory.can_rollback)
                        .unwrap_or(true);
                    let w_rb = weak.clone();
                    v_flex()
                        .w_full()
                        .p_2p5()
                        .gap_1()
                        .border_1()
                        .border_color(t.line)
                        .rounded(t.radius)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(name.clone()))
                                .child(div().flex_1())
                                .when_some(tgt.filter(|_| can_rb), |row, t_item| {
                                    row.child(Button::new(("upg-rb", ix)).danger().outline().xsmall().label("回滚到上一版…").disabled(busy).on_click(move |_, w, c| {
                                        let t2 = t_item.clone();
                                        let _ = w_rb.update(c, |app, cx| app.confirm_rollback(t2, w, cx));
                                    }))
                                }),
                        )
                        .child(match res {
                            Ok(items) if items.is_empty() => div().text_xs().text_color(t.muted).child("暂无升级记录").into_any_element(),
                            Ok(items) => v_flex()
                                .gap_0p5()
                                .children(items.iter().take(4).map(|rep| {
                                    let (lbl, ok) = outcome_label(rep.outcome);
                                    let from_v = rep.from.as_ref().map(|r| r.version.as_str()).unwrap_or("—");
                                    let to_v = rep.to.as_ref().map(|r| r.version.as_str()).unwrap_or("—");
                                    h_flex()
                                        .gap_2()
                                        .text_xs()
                                        .items_center()
                                        .child(div().font_features(tnum()).text_color(t.muted).child(rep.finished_at.clone()))
                                        .child(div().text_color(if ok { t.ok } else { t.bad_text }).child(lbl))
                                        .child(div().text_color(t.ink2).child(format!("{from_v} → {to_v}")))
                                        .when(!rep.message.is_empty(), |r| r.child(div().flex_1().truncate().text_color(t.muted).child(rep.message.clone())))
                                }))
                                .into_any_element(),
                            Err(e) => div().text_xs().text_color(t.bad_text).child(e.clone()).into_any_element(),
                        })
                }))
        });

        let selected_count = u.previews.iter().filter(|p| p.can_upgrade() && u.selected.contains(&p.target.name)).count();
        let w_close = weak.clone();
        let w_start = weak.clone();
        let footer = h_flex()
            .w_full()
            .items_center()
            .gap_2()
            .when_some(u.op_note.as_ref(), |row, (ok, msg)| {
                row.child(div().flex_1().min_w_0().truncate().text_xs().text_color(if *ok { t.ok } else { t.bad_text }).child(msg.clone()))
            })
            .when(u.op_note.is_none(), |row| row.child(div().flex_1()))
            .child(Button::new("upg-close").ghost().label("关闭").on_click(move |_, w, c| {
                let _ = w_close.update(c, |app, cx| app.close_sheet(w, cx));
            }))
            .child(
                Button::new("upg-start")
                    .primary()
                    .icon(IconName::RotateCw)
                    .label(format!("开始升级 ({selected_count} 台)…"))
                    .disabled(busy || selected_count == 0)
                    .on_click(move |_, w, c| {
                        let _ = w_start.update(c, |app, cx| app.confirm_start_upgrade(w, cx));
                    }),
            );

        v_flex()
            .size_full()
            .gap_4()
            .pt_1()
            .child(
                v_flex()
                    .id("upg-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pr_1()
                    .gap_4()
                    .child(source_card)
                    .child(preview_header)
                    .child(preview_body)
                    .child(options_row)
                    .when_some(soak_banner, |this, b| this.child(b))
                    .when_some(progress_box, |this, p| this.child(p))
                    .when_some(summary_box, |this, s| this.child(s))
                    .child(history_header)
                    .when_some(history_body, |this, h| this.child(h)),
            )
            .child(div().pt_3().pb_4().border_t_1().border_color(t.line).child(footer))
            .into_any_element()
    }
}
