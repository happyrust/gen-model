//! 根视图：组装各区块、收事件、发命令、开抽屉和对话框。各区块的渲染在 `ui/` 下的文件里。
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::empty::{Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle};
use gpui_kit::component::input::InputState;
use gpui_kit::component::message_scroller::MessageScrollerState;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::select::SelectState;
use gpui_kit::component::status_bar::StatusBar;
use gpui_kit::component::{
    Icon, IconName, IndexPath, Placement, ResizableState, Theme, ThemeMode, TitleBar, WindowExt as _, h_flex,
    resizable_panel, v_flex, v_resizable,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::client_store::{self, ClientStore, PanelSettings, ServerEntry, ServerList, StoredToken};
#[cfg(feature = "remote")]
use crate::data::remote::{self, AgentClient, AgentClientOptions, AgentHandle, ConnState, Focus, Token};
use crate::data::{Command, Fault, StackDriver};
use crate::events::{LogLevel, LogLine, NoticeKind, UiEvent};
#[cfg(feature = "remote")]
use crate::fleet_state::{Probe, Reported};
use crate::fleet_state::{self, BannerKind, Failure, Field, FleetState, FormMode, LOCAL_NAME, ServerId, TestState};
use crate::model::*;
use crate::plant_ui_open::{PlantUiOpener, Verdict as PlantUiVerdict};
use crate::state::{DashState, Fix, LOG_VIEW_CAP, LogFilter, LogStore, RunningJob};
use crate::ui::dialogs::{DialogKind, DialogView};
use crate::ui::fleet::{self, FleetAction, OnFleet, ServerForm};
use crate::ui::sheets::{SheetKind, SheetView};
use crate::ui::tokens::Tokens;
#[cfg(feature = "remote")]
use crate::ui::upgrade::UpgradeUiState;

pub const WINDOW_TITLE: &str = "AIOS 部署面板（GPUI 原型）";
pub const WINDOW_TITLE_REAL: &str = "AIOS 部署面板（真实服务）";
pub const PANEL_VERSION: &str = env!("CARGO_PKG_VERSION");

gpui_kit::actions!(dash, [FocusLogSearch, ClearOrClose, RefreshDashboard]);

#[cfg(feature = "remote")]
pub(crate) type AppAgentHandle = AgentHandle;
#[cfg(not(feature = "remote"))]
pub struct AppAgentHandle;

/// 无服务器（或删掉最后一台）时占位的空驱动，避免留下孤儿后台线程。
struct NullDriver;

impl StackDriver for NullDriver {
    fn start(&mut self, _tx: async_channel::Sender<UiEvent>) {}
    fn send(&self, _cmd: Command) {}
    fn shutdown(&mut self, _wait: bool) {}
    fn source_label(&self) -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("未选择")
    }
    fn is_real(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug)]
pub struct AppOptions {
    pub work_dir: PathBuf,
    pub shots_dir: PathBuf,
    pub selftest: bool,
    pub selftest_exit: Arc<AtomicI32>,
    /// 演示用：`--scenario incident` 时数据层起来后马上注入的故障。
    pub initial_fault: Option<Fault>,
    pub dark: bool,
    /// 真实服务（stack）；自检时走真实模式的那套脚本。
    pub real: bool,
    /// 本机安装根目录（供首启代理失败后重新拉起使用）。
    pub local_root: Option<PathBuf>,
    pub title: &'static str,
}

/// 首次配置与服务设置表单（DASHBOARD-DESIGN 9.2 + 服务端口/远程数据库设置）。输入框状态建在面板里，抽屉每次重建时还在。
pub struct ConfigForm {
    pub root: Entity<InputState>,
    pub name: Entity<InputState>,
    pub dir: Entity<InputState>,
    pub code: Entity<InputState>,
    pub mdb: Entity<InputState>,
    pub version: Entity<SelectState<Vec<SharedString>>>,
    pub db_host: Entity<InputState>,
    pub db_user: Entity<InputState>,
    pub db_pass: Entity<InputState>,
    pub port_db: Entity<InputState>,
    pub port_be: Entity<InputState>,
    pub port_rs: Entity<InputState>,
    pub port_fe: Entity<InputState>,
    pub loopback_only: bool,
    pub db_pass_set: bool,
    pub services_saving: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DbnumSortKey {
    Dbnum,
    DbType,
    Name,
    Size,
    Model,
}

/// 没选中的那几台：各自的数据层、面板状态、日志与选库生成状态。
pub(crate) struct ServerSlot {
    pub(crate) driver: Box<dyn StackDriver>,
    pub(crate) st: DashState,
    pub(crate) logs: LogStore,
    pub(crate) dbnums: Vec<DbnumRow>,
    pub(crate) picked: BTreeSet<u32>,
    pub(crate) gen_checked: bool,
    pub(crate) generating: Vec<u32>,
    pub(crate) preview: Option<Vec<(u32, u32)>>,
    pub(crate) rs_users: RsForwardUsersRead,
    pub(crate) rs_users_loaded: bool,
    pub(crate) rs_last_state: Option<SvcState>,
}

/// 服务器抽屉里表单那一半的状态（行来自 `FleetState::drawer_rows`）。
pub(crate) struct DrawerState {
    pub(crate) mode: FormMode,
    pub(crate) errors: Vec<(Field, String)>,
    pub(crate) test: TestState,
    pub(crate) test_endpoint: String,
    pub(crate) auto_upgrade: bool,
    pub(crate) clear_upgrade_key: bool,
    #[cfg_attr(not(feature = "remote"), allow(dead_code))]
    pub(crate) test_gen: u64,
}

impl DrawerState {
    pub(crate) fn closed() -> Self {
        Self {
            mode: FormMode::Closed,
            errors: Vec::new(),
            test: TestState::Idle,
            test_endpoint: String::new(),
            auto_upgrade: false,
            clear_upgrade_key: false,
            test_gen: 0,
        }
    }
}

/// 远程时配置抽屉「探测」的结果（R10）：问的是服务器上的路径，不是这台电脑的。
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(feature = "remote"), allow(dead_code))]
pub(crate) enum RootProbe {
    Idle,
    Running,
    /// （通没通，给人看的一句）
    Done(bool, String),
}

pub struct DashApp {
    pub(crate) opts: AppOptions,
    pub(crate) driver: Box<dyn StackDriver>,
    pub(crate) st: DashState,
    pub(crate) logs: LogStore,
    /// 桌面面板自身的 tracing 日志（独立于所选服务器，切台不丢失）。
    pub(crate) panel_logs: LogStore,
    pub(crate) log_view: Rc<RefCell<Vec<LogLine>>>,
    pub(crate) log_state: Entity<MessageScrollerState>,
    pub(crate) log_filter: LogFilter,
    pub(crate) log_paused: bool,
    pub(crate) log_pending: u64,
    pub(crate) search: Entity<InputState>,
    pub(crate) form: ConfigForm,
    /// 0 = 填工程；1 = 检查结果
    pub(crate) config_step: usize,
    pub(crate) form_errors: Vec<(&'static str, String)>,
    pub(crate) dbnums: Vec<DbnumRow>,
    pub(crate) dbnum_sort: (DbnumSortKey, bool),
    pub(crate) picked: BTreeSet<u32>,
    /// 控制条上的「生成模型」勾选：缺省不勾；勾上才打开选库的抽屉。
    pub(crate) gen_checked: bool,
    /// 房间模型有缺口时，确认仍继续生成。
    pub(crate) allow_degraded_rooms: bool,
    /// 正在生成的库（最近一次「生成」点名的）。
    pub(crate) generating: Vec<u32>,
    pub(crate) preview: Option<Vec<(u32, u32)>>,
    pub(crate) rs_users: RsForwardUsersRead,
    pub(crate) rs_users_loaded: bool,
    pub(crate) rs_last_state: Option<SvcState>,
    pub(crate) rs_forward_user: String,
    pub(crate) rs_forward_major: String,
    pub(crate) rs_forward_role: String,
    pub(crate) sheet: Option<SheetKind>,
    pub(crate) dark: bool,
    pub(crate) dropped: Arc<AtomicU64>,
    pub(crate) report: Vec<String>,
    pub(crate) selftest_failed: bool,
    pub(crate) mem_mb: f64,
    pub(crate) upper_h: f32,
    pub(crate) split_state: Entity<ResizableState>,
    pub(crate) main_focus: FocusHandle,
    pub(crate) allow_close: bool,
    pub(crate) closing_after_stop: bool,
    // ── 多服务器（R13）──
    pub(crate) fleet: FleetState,
    /// `driver` / `st` / `logs` 现在属于哪一台（空机群时为 `ServerId::MAX`）。
    pub(crate) current: ServerId,
    pub(crate) parked: HashMap<ServerId, ServerSlot>,
    /// servers.toml 里的那几台（本机那一项不在里面）。令牌在 `StoredToken` 里，只在建 `AgentClient` 时取出来。
    pub(crate) entries: HashMap<ServerId, ServerEntry>,
    /// 经代理的那几台（含本机经代理时）的只读句柄：连接状态、下次重试、摘要、焦点、探测。
    #[cfg_attr(not(feature = "remote"), allow(dead_code))]
    pub(crate) handles: HashMap<ServerId, AppAgentHandle>,
    /// 后台那几台上次收的摘要的 `seq`（变了才算新数据）。
    #[cfg_attr(not(feature = "remote"), allow(dead_code))]
    pub(crate) summary_seq: HashMap<ServerId, u64>,
    pub(crate) store: Option<ClientStore>,
    pub(crate) panel: PanelSettings,
    /// 读 servers.toml / panel.toml 时的提示（坏行、解不开的令牌），抽屉里列出来。
    pub(crate) store_notes: Vec<String>,
    pub(crate) server_form: ServerForm,
    pub(crate) drawer: DrawerState,
    pub(crate) list_focus: FocusHandle,
    pub(crate) root_probe: RootProbe,
    #[cfg(feature = "remote")]
    pub(crate) upgrade: UpgradeUiState,
    /// 自检时弹过的提示标题（核对「开面板不弹已连上」用；平时不记）。
    #[cfg(feature = "remote")]
    pub(crate) notice_titles: Vec<String>,
    /// 单击「启动 rs-server」之后等它起好、替人打开 plant-ui（见 `plant_ui_open`）。
    plant_ui_open: PlantUiOpener,
    _subs: Vec<Subscription>,
}

impl DashApp {
    /// `local_handle`：本机那一台经代理（真实模式）时，它的 `AgentClient` 的句柄；直接管 stack、模拟数据时是 None。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        opts: AppOptions,
        mut driver: Box<dyn StackDriver>,
        local_handle: Option<AppAgentHandle>,
        ui_rx: async_channel::Receiver<UiEvent>,
        ui_tx: async_channel::Sender<UiEvent>,
        dropped: Arc<AtomicU64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        window.set_window_title(opts.title);
        let input = |window: &mut Window, cx: &mut Context<Self>, ph: &str| {
            let ph = ph.to_string();
            cx.new(|cx| InputState::new(window, cx).placeholder(ph))
        };
        let form = ConfigForm {
            root: input(window, cx, "例如 D:\\AVEVA\\Projects\\E3D3.1"),
            name: input(window, cx, "工程根目录下那个项目文件夹的名字"),
            dir: input(window, cx, "和项目名不一样时才填"),
            code: input(window, cx, "整数，例如 1516"),
            mdb: input(window, cx, "ALL"),
            version: cx.new(|cx| SelectState::new(vec![SharedString::from("e3d31"), SharedString::from("e3d210")], Some(IndexPath::new(0)), window, cx)),
            db_host: input(window, cx, "默认本机 IP（远程库填服务器 IP）"),
            db_user: input(window, cx, "缺省 root"),
            db_pass: cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("留空保留原密码")),
            port_db: input(window, cx, "8009"),
            port_be: input(window, cx, "8022"),
            port_rs: input(window, cx, "9098"),
            port_fe: input(window, cx, "3100"),
            loopback_only: false,
            db_pass_set: false,
            services_saving: false,
        };
        cx.bind_keys(fleet::key_bindings());
        cx.bind_keys([
            KeyBinding::new("ctrl-f", FocusLogSearch, None),
            KeyBinding::new("escape", ClearOrClose, None),
            KeyBinding::new("f5", RefreshDashboard, None),
        ]);
        // 自检用自己的目录，不碰 %LOCALAPPDATA%\AiosDeployDash
        let store = if opts.selftest { Some(ClientStore::at(opts.work_dir.join("client-store"))) } else { ClientStore::user_default() };
        let panel = store.as_ref().map(|s| s.load_panel()).unwrap_or_default();
        let loaded = store.as_ref().map(|s| s.load_servers()).unwrap_or_default();
        if !opts.selftest
            && let Some(s) = &store
        {
            if panel.rewrite {
                let _ = s.save_panel(&panel.value);
            }
            if loaded.rewrite {
                let _ = s.save_servers(&loaded.value);
            }
        }
        let mut store_notes = panel.notes.clone();
        store_notes.extend(loaded.notes.iter().cloned());
        if !cfg!(feature = "remote") && !loaded.value.servers.is_empty() {
            store_notes.push("当前编译未开启 remote 特性，已忽略远程服务器列表。".into());
        }
        let server_form = ServerForm::new(window, cx);
        let search = input(window, cx, "搜索日志");
        let log_state = cx.new(|cx| MessageScrollerState::new(0, cx));
        let split_state = cx.new(|_| ResizableState::default());
        #[cfg(feature = "remote")]
        let mut upgrade = UpgradeUiState::new(&panel.value.upgrade, window, cx);
        #[cfg(feature = "remote")]
        {
            upgrade.stack_root = opts.local_root.clone();
        }
        let mut subs = Vec::new();
        subs.push(cx.observe(&search, |this, s, cx| {
            let q = s.read(cx).value().to_lowercase();
            if q != this.log_filter.search {
                this.log_filter.search = q;
                this.rebuild_log_view(cx);
            }
        }));
        subs.push(cx.on_app_quit(|app, _cx| {
            app.driver.shutdown(true);
            for slot in app.parked.values_mut() {
                slot.driver.shutdown(true);
            }
            async {}
        }));

        // 窗口关闭拦截（乙15）：本地服务运行中提醒确认
        let weak_close = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let Some(app_entity) = weak_close.upgrade() else { return true };
            app_entity.update(cx, |app, cx| app.should_close_window(window, cx))
        });

        // 事件泵：面板自身日志 / 全局通知 → 每 16 ms 左右批量交给界面
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(first) = ui_rx.recv().await {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let mut batch = vec![first];
                while batch.len() < 20_000 {
                    match ui_rx.try_recv() {
                        Ok(ev) => batch.push(ev),
                        Err(_) => break,
                    }
                }
                if this.update_in(cx, |app, window, cx| app.on_panel_events(batch, window, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        // 每秒走一下：「更新于 N 秒前」、计时器、面板内存、灰度观察与每 5 秒一次的 U6 自动监听
        cx.spawn_in(window, async move |this, cx| {
            let mut ticks = 0u64;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                ticks = ticks.wrapping_add(1);
                let ok = this.update_in(cx, |app, window, cx| {
                    app.mem_mb = crate::winsys::process_memory_mb().0;
                    app.mirror_fleet();
                    app.check_closing_after_stop(window);
                    #[cfg(feature = "remote")]
                    {
                        app.tick_upgrade_soak(window, cx);
                        if ticks % crate::data::upgrade::WATCH_POLL_SECS == 0 {
                            app.tick_auto_watch(window, cx);
                        }
                    }
                    cx.notify();
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();

        let _ = ui_tx;
        let now = Instant::now();
        let mut fleet = FleetState::default();
        let mut parked: HashMap<ServerId, ServerSlot> = HashMap::new();
        let entries: HashMap<ServerId, ServerEntry> = HashMap::new();
        let mut handles: HashMap<ServerId, AppAgentHandle> = HashMap::new();
        // main.rs 交来的那一台：真实模式是本机，否则是模拟数据。远程客户端（exe 旁没有 stack.ps1）列表里已有服务器时，
        // 不再列一台「模拟数据」充数；两样都没有才是今天的模拟面板。
        if !cfg!(feature = "remote") || opts.real || opts.selftest || loaded.value.servers.is_empty() {
            let id = fleet.add(if opts.real { LOCAL_NAME } else { "模拟数据" }, "127.0.0.1", true, now);
            let (tx, rx) = async_channel::bounded(200_000);
            driver.start(tx);
            if let Some(f) = opts.initial_fault {
                driver.send(Command::InjectFault(f));
            }
            pump_server(id, rx, window, cx);
            parked.insert(id, empty_slot(driver));
            if let Some(h) = local_handle {
                handles.insert(id, h);
            }
        } else {
            driver.shutdown(true);
        }

        #[cfg(feature = "remote")]
        let mut entries = entries;
        #[cfg(feature = "remote")]
        for entry in loaded.value.servers {
            let id = fleet.add(&entry.name, &entry.endpoint(), false, now);
            fleet.set_auto_upgrade(id, entry.auto_upgrade);
            let (slot, handle) = connect_remote(id, &entry, Focus::Background, window, cx);
            parked.insert(id, slot);
            handles.insert(id, handle);
            entries.insert(id, entry);
        }

        let (first, slot) = if let Some(sw) = fleet.select_initial(panel.value.selected.as_deref())
            && let Some(slot) = parked.remove(&sw.to)
        {
            (sw.to, slot)
        } else {
            (ServerId::MAX, empty_slot(Box::new(NullDriver)))
        };
        #[cfg(feature = "remote")]
        for (id, h) in &handles {
            h.set_focus(if *id == first { Focus::Selected } else { Focus::Background });
        }
        let dark = opts.dark;
        if dark {
            Theme::change(ThemeMode::Dark, Some(window), cx);
        }
        let rs_forward_user = panel.value.rs_forward_user.clone().unwrap_or_default();
        let rs_forward_major = panel.value.rs_forward_major.clone().filter(|m| RS_FORWARD_MAJORS.iter().any(|(code, _)| code == m)).unwrap_or_else(|| "GY".to_string());
        let rs_forward_role = panel.value.rs_forward_role.clone().filter(|r| RS_FORWARD_ROLES.iter().any(|(code, _)| code == r)).unwrap_or_else(|| "设计".to_string());
        let app = Self {
            opts,
            driver: slot.driver,
            st: slot.st,
            logs: slot.logs,
            panel_logs: LogStore::default(),
            log_view: Rc::new(RefCell::new(Vec::new())),
            log_state,
            log_filter: LogFilter::default(),
            log_paused: false,
            log_pending: 0,
            search,
            form,
            config_step: 0,
            form_errors: Vec::new(),
            dbnums: slot.dbnums,
            dbnum_sort: (DbnumSortKey::Dbnum, false),
            picked: slot.picked,
            gen_checked: slot.gen_checked,
            allow_degraded_rooms: false,
            generating: slot.generating,
            preview: slot.preview,
            rs_users: slot.rs_users,
            rs_users_loaded: slot.rs_users_loaded,
            rs_last_state: slot.rs_last_state,
            rs_forward_user,
            rs_forward_major,
            rs_forward_role,
            sheet: None,
            dark,
            dropped,
            report: Vec::new(),
            selftest_failed: false,
            mem_mb: 0.0,
            upper_h: 0.0,
            split_state,
            main_focus: cx.focus_handle(),
            allow_close: false,
            closing_after_stop: false,
            fleet,
            current: first,
            parked,
            entries,
            handles,
            summary_seq: HashMap::new(),
            store,
            panel: panel.value,
            store_notes,
            server_form,
            drawer: DrawerState::closed(),
            list_focus: cx.focus_handle(),
            root_probe: RootProbe::Idle,
            #[cfg(feature = "remote")]
            upgrade,
            #[cfg(feature = "remote")]
            notice_titles: Vec::new(),
            plant_ui_open: PlantUiOpener::default(),
            _subs: subs,
        };
        tracing::info!(target: "app", "面板已打开：数据来源 {}，工作目录 {}", app.driver.source_label(), app.opts.work_dir.display());
        if app.opts.selftest {
            let real = app.opts.real;
            cx.spawn_in(window, async move |this, cx| {
                let result = if real { crate::selftest::run_real(this.clone(), cx).await } else { crate::selftest::run(this.clone(), cx).await };
                if let Err(e) = result {
                    tracing::error!(target: "app", "自检中断：{e:#}");
                    let _ = this.update(cx, |app, _| {
                        app.selftest_failed = true;
                        app.write_report(&format!("自检中断：{e:#}"));
                    });
                }
                let failed = this.update(cx, |app, _| app.selftest_failed).unwrap_or(true);
                if failed {
                    let _ = this.update(cx, |app, _| app.opts.selftest_exit.store(1, Ordering::Relaxed));
                }
                let _ = cx.update(|_, cx| cx.quit());
            })
            .detach();
        }
        app
    }

    pub(crate) fn cmd(&mut self, c: Command) {
        if matches!(c, Command::StartService(Svc::RsServer)) && self.opts.real && !self.opts.selftest {
            let local = self.fleet.get(self.current).is_some_and(|s| s.local);
            self.plant_ui_open.arm(self.current, local);
        }
        self.driver.send(c);
    }

    /// 自检时不挂悬停提示和悬停高亮：桌面上的鼠标停在窗口哪儿，截图里就会多出一个提示框。
    pub(crate) fn hover_ui(&self) -> bool {
        !self.opts.selftest
    }

    /// 当前正在编辑中的服务器已存升级密钥指纹（仅在编辑模式下读取）。
    pub(crate) fn drawer_editing_key_id(&self) -> Option<String> {
        #[cfg(feature = "remote")]
        if let FormMode::Editing { id, has_upgrade_key: true, .. } = self.drawer.mode
            && let Some(e) = self.entries.get(&id)
            && let Some(sec) = e.upgrade_key.secret()
        {
            return Some(crate::data::upgrade::key_id_of(sec.expose()));
        }
        None
    }

    // ───────────────────────── 窗口关闭拦截 ─────────────────────────

    fn local_services_running(&self) -> bool {
        if !self.current_is_remote()
            && self.st.snapshot.as_ref().is_some_and(|s| s.services.iter().any(|x| x.pid != 0))
        {
            return true;
        }
        for (id, slot) in &self.parked {
            let is_local = self.fleet.get(*id).is_some_and(|s| s.local);
            if is_local && slot.st.snapshot.as_ref().is_some_and(|s| s.services.iter().any(|x| x.pid != 0)) {
                return true;
            }
        }
        false
    }

    fn stop_local_services_before_close(&mut self) {
        self.closing_after_stop = true;
        if !self.current_is_remote()
            && self.st.snapshot.as_ref().is_some_and(|s| s.services.iter().any(|x| x.pid != 0))
        {
            self.driver.send(Command::Down { force: false });
        }
        for (id, slot) in &mut self.parked {
            let is_local = self.fleet.get(*id).is_some_and(|s| s.local);
            if is_local && slot.st.snapshot.as_ref().is_some_and(|s| s.services.iter().any(|x| x.pid != 0)) {
                slot.driver.send(Command::Down { force: false });
            }
        }
    }

    fn check_closing_after_stop(&mut self, window: &mut Window) {
        if self.closing_after_stop && !self.local_services_running() {
            self.closing_after_stop = false;
            self.allow_close = true;
            window.remove_window();
        }
    }

    fn should_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.opts.selftest || self.allow_close {
            return true;
        }
        if !self.local_services_running() {
            return true;
        }
        if window.has_active_dialog(cx) {
            return false;
        }
        let weak = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let w_cancel = weak.clone();
            let w_keep = weak.clone();
            let w_stop = weak.clone();
            alert
                .title("本机还有服务在运行，要一起停止吗？")
                .description("可以直接关掉面板让服务继续在后台运行，也可以先把本机全部服务停掉再退出。")
                .footer(
                    DialogFooter::new()
                        .child(Button::new("close-cancel").ghost().label("取消").on_click(move |_, window, cx| {
                            let _ = w_cancel.update(cx, |app, _| app.closing_after_stop = false);
                            window.close_dialog(cx);
                        }))
                        .child(Button::new("close-keep").outline().label("留着服务并关闭").on_click(move |_, window, cx| {
                            let _ = w_keep.update(cx, |app, _| app.allow_close = true);
                            window.close_dialog(cx);
                            window.remove_window();
                        }))
                        .child(Button::new("close-stop").danger().label("全部停止并关闭").on_click(move |_, window, cx| {
                            let _ = w_stop.update(cx, |app, cx| {
                                app.stop_local_services_before_close();
                                cx.notify();
                            });
                            window.close_dialog(cx);
                            window.push_notification(Notification::info("正在停止本机全部服务，停好后会自动关闭窗口。").title("正在停止服务"), cx);
                        })),
                )
        });
        false
    }

    // ───────────────────────── 事件 ─────────────────────────

    fn on_panel_events(&mut self, batch: Vec<UiEvent>, window: &mut Window, cx: &mut Context<Self>) {
        let mut new_panel_lines = Vec::new();
        for ev in batch {
            match ev {
                UiEvent::LogLines(lines) => new_panel_lines.extend(lines),
                UiEvent::Notice { kind, title, message } => self.push_notice(kind, title, message, window, cx),
                _ => {}
            }
        }
        if !new_panel_lines.is_empty() {
            self.append_panel_logs(new_panel_lines, cx);
        }
        cx.notify();
    }

    fn push_notice(&mut self, kind: NoticeKind, title: String, message: String, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(feature = "remote")]
        if self.opts.selftest {
            self.notice_titles.push(title.clone());
        }
        let note = match kind {
            NoticeKind::Info => Notification::info(message),
            NoticeKind::Success => Notification::success(message),
            NoticeKind::Warning => Notification::warning(message),
            NoticeKind::Error => Notification::error(message),
        };
        window.push_notification(note.title(title), cx);
    }

    fn on_server_events(&mut self, id: ServerId, batch: Vec<UiEvent>, window: &mut Window, cx: &mut Context<Self>) {
        if id != self.current && !self.parked.contains_key(&id) {
            return;
        }
        let now = Instant::now();
        let fresh = batch.iter().any(|e| matches!(e, UiEvent::Snapshot(_)));
        let failed = batch.iter().rev().find_map(|e| match e {
            UiEvent::SnapshotFailed { reason } => Some(reason.clone()),
            _ => None,
        });
        if id == self.current {
            #[cfg(feature = "remote")]
            let batch: Vec<UiEvent> = if self.has_handle(id) { batch.into_iter().filter(|e| !is_connection_notice(e)).collect() } else { batch };
            self.on_events(batch, window, cx);
            #[cfg(feature = "remote")]
            self.align_job_starts(now);
        } else if let Some(slot) = self.parked.get_mut(&id) {
            feed_background(slot, batch, now);
        }
        if fresh {
            let st = if id == self.current { Some(&self.st) } else { self.parked.get(&id).map(|s| &s.st) };
            if let Some(summary) = st.and_then(|s| s.fleet_summary()) {
                self.fleet.on_summary(id, summary, now, SystemTime::now(), None);
            }
        }
        // 有句柄的（经代理）连接状态照 AgentClient 的判定（mirror_fleet）；没有句柄的（本机直连 stack、模拟数据）照失败事件数
        if !self.has_handle(id)
            && let Some(reason) = failed
        {
            self.fleet.on_failure(id, Failure::Unreachable(reason), now);
        }
        cx.notify();
    }

    pub(crate) fn has_handle(&self, id: ServerId) -> bool {
        self.handles.contains_key(&id)
    }

    /// 每秒一次：连接状态照各台 `AgentClient` 的判定；后台那几台的摘要从句柄里读。
    #[cfg(feature = "remote")]
    pub(crate) fn mirror_fleet(&mut self) {
        let now = Instant::now();
        let wall = SystemTime::now();
        for (id, h) in &self.handles {
            if *id != self.current
                && let Some(s) = h.summary()
                && self.summary_seq.get(id) != Some(&s.seq)
            {
                self.summary_seq.insert(*id, s.seq);
                let rtt = h.agent().map(|a| a.rtt_ms.min(u32::MAX as u64) as u32);
                self.fleet.on_summary(*id, summary_from_proto(&s), now, wall, rtt);
            }
            self.fleet.on_reported_at(*id, reported_of(h.state()), h.retry_in(), h.last_contact(), now, wall);
        }
        self.align_job_starts(now);
    }

    #[cfg(not(feature = "remote"))]
    pub(crate) fn mirror_fleet(&mut self) {}

    /// 经代理的那几台：正在跑的任务的「用时」从代理任务表里的开始时刻算（用服务端时钟偏移校准跨机时钟差）。
    #[cfg(feature = "remote")]
    fn align_job_starts(&mut self, now: Instant) {
        for (id, h) in &self.handles {
            let st = if *id == self.current {
                &mut self.st
            } else if let Some(slot) = self.parked.get_mut(id) {
                &mut slot.st
            } else {
                continue;
            };
            if st.job.is_none() {
                continue;
            }
            let server_wall = st.server_now();
            if let Some(job) = h.summary().and_then(|s| s.job)
                && let Some(started) = job.started_at.as_deref().and_then(crate::state::parse_iso)
            {
                st.align_job_start(job.id, started, now, server_wall);
            }
        }
    }

    fn on_events(&mut self, batch: Vec<UiEvent>, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut new_lines = Vec::new();
        for ev in batch {
            match ev {
                UiEvent::Snapshot(s) => self.st.on_snapshot(*s, now),
                UiEvent::SnapshotFailed { reason } => {
                    self.st.snapshot_failures += 1;
                    self.st.last_failure = Some(reason);
                }
                UiEvent::Metrics(m) => self.st.on_metrics(*m),
                UiEvent::BackendJobs(j) => self.st.on_backend_jobs(*j),
                UiEvent::HistorySeed(seed) => self.st.on_seed(&seed, now),
                UiEvent::JobStarted { id, kind } => {
                    self.st.job = Some(RunningJob { id, kind, started: now, step_started: [None; 4], step_done: [None; 4], restart_stopped: false });
                    if kind == JobKind::Doctor {
                        self.st.doctor_running = true;
                    }
                }
                UiEvent::JobFinished { id, kind, exit_code, message } => {
                    if self.st.job.as_ref().is_some_and(|j| j.id == id) {
                        self.st.job = None;
                    }
                    if kind == JobKind::Init {
                        self.generating.clear();
                        self.picked.clear();
                    }
                    self.on_job_finished(kind, exit_code, &message, window, cx);
                    if let Some(verdict) = self.plant_ui_open.on_job_finished(self.current, kind, exit_code, now) {
                        self.apply_plant_ui_verdict(verdict, window, cx);
                    }
                }
                UiEvent::LogLines(lines) => new_lines.extend(lines),
                UiEvent::Notice { kind, title, message } => self.push_notice(kind, title, message, window, cx),
                UiEvent::Doctor(report) => {
                    self.st.doctor_running = false;
                    self.form_errors = report
                        .problems
                        .iter()
                        .filter_map(|p| field_key(&p.field).map(|k| (k, format!("{}：{}", p.what, p.next))))
                        .collect();
                    if self.sheet == Some(SheetKind::Config) {
                        self.config_step = if self.form_errors.is_empty() { 1 } else { 0 };
                    }
                    self.st.doctor = Some(report);
                }
                UiEvent::DownBusy { reasons } => {
                    if self.closing_after_stop {
                        self.closing_after_stop = false;
                    }
                    self.confirm_force_stop(reasons, window, cx);
                }
                UiEvent::Dbnums(rows) => self.dbnums = rows,
                // 房间清单只在网页的「房间」页显示，桌面窗口版不读也不显示
                UiEvent::Rooms(_) => {}
                UiEvent::RsForwardUsers(read) => {
                    self.rs_users_loaded = true;
                    self.rs_users = read;
                }
                UiEvent::UpdatePreview(rows) => self.preview = Some(rows),
            }
        }
        let rs_svc = self.st.snapshot.as_ref().and_then(|s| s.svc(Svc::RsServer));
        if let Some(svc) = rs_svc {
            if svc.enabled && svc.state != SvcState::Disabled {
                let became_ok = svc.state == SvcState::Ok && self.rs_last_state != Some(SvcState::Ok);
                self.rs_last_state = Some(svc.state);
                if svc.state == SvcState::Ok && (became_ok || !self.rs_users_loaded) {
                    self.rs_users_loaded = true;
                    self.cmd(Command::ListRsForwardUsers);
                }
            } else {
                self.rs_last_state = None;
            }
        }
        let rs_server = self.st.snapshot.as_ref().and_then(|s| s.svc(Svc::RsServer).map(|x| (x.state, s.urls.rs_server.as_str())));
        if let Some(verdict) = self.plant_ui_open.poll(self.current, rs_server, now) {
            self.apply_plant_ui_verdict(verdict, window, cx);
        }
        if !new_lines.is_empty() {
            self.append_logs(new_lines, cx);
        }
        cx.notify();
    }

    /// 自动打开 plant-ui 的结果：开了记一行日志，不开就弹提示说为什么。
    fn apply_plant_ui_verdict(&mut self, verdict: PlantUiVerdict, window: &mut Window, cx: &mut Context<Self>) {
        match verdict {
            PlantUiVerdict::Open(url) => {
                let target = self.rs_server_open_url(&url);
                tracing::info!(target: "app", "rs-server 起好了，在浏览器里打开 plant-ui：{target}");
                cx.open_url(&target);
            }
            PlantUiVerdict::Skip(why) => {
                self.push_notice(NoticeKind::Info, "plant-ui 没有自动打开".into(), why.into(), window, cx);
            }
        }
    }

    pub(crate) fn selected_rs_forward_user(&self) -> Option<&RsForwardUser> {
        if self.rs_forward_user.is_empty() {
            return None;
        }
        self.rs_users.users.iter().find(|u| u.code == self.rs_forward_user)
    }

    pub(crate) fn rs_server_open_url(&self, base_url: &str) -> String {
        build_rs_forward_url(base_url, self.selected_rs_forward_user(), &self.rs_forward_major, &self.rs_forward_role)
    }

    pub(crate) fn set_rs_forward_user(&mut self, code: String, cx: &mut Context<Self>) {
        self.rs_forward_user = code.clone();
        self.panel.rs_forward_user = if code.is_empty() { None } else { Some(code) };
        self.save_panel();
        cx.notify();
    }

    pub(crate) fn set_rs_forward_major(&mut self, major: String, cx: &mut Context<Self>) {
        self.rs_forward_major = major.clone();
        self.panel.rs_forward_major = Some(major);
        self.save_panel();
        cx.notify();
    }

    pub(crate) fn set_rs_forward_role(&mut self, role: String, cx: &mut Context<Self>) {
        self.rs_forward_role = role.clone();
        self.panel.rs_forward_role = Some(role);
        self.save_panel();
        cx.notify();
    }

    pub(crate) fn refresh_rs_forward_users(&mut self, cx: &mut Context<Self>) {
        self.rs_users_loaded = true;
        self.cmd(Command::ListRsForwardUsers);
        cx.notify();
    }

    fn on_job_finished(&mut self, kind: JobKind, code: i32, message: &str, window: &mut Window, cx: &mut Context<Self>) {
        // 无论成败或被拒绝（含 Commander::not_started），绝不让检查步骤无限转圈
        if matches!(kind, JobKind::Doctor | JobKind::Configure) {
            self.st.doctor_running = false;
        }
        match (kind, code) {
            (JobKind::Configure, 0) => {
                // 远端代理已在 JobFinished 前把 result.doctor 推过来了，不必重复跑第二次 Doctor
                if self.st.doctor.is_none() {
                    self.st.doctor_running = true;
                    self.cmd(Command::Doctor);
                }
            }
            (JobKind::Doctor, _) | (JobKind::Init, 0) | (JobKind::Update, 0) | (JobKind::ReinitMeta, 0) => {}
            (JobKind::RebuildRooms, c) => {
                let (ok, title, body) = crate::model::rebuild_rooms_notice(c, message);
                let note = if ok { Notification::success(body) } else { Notification::error(body) };
                window.push_notification(note.title(title), cx);
            }
            (_, 6) => {}
            (k, 0) if k.is_lifecycle() => {
                window.push_notification(Notification::success(message.to_string()).title(k.label()), cx);
            }
            (k, c) => {
                let msg = if message.is_empty() { format!("退出码 {c}") } else { format!("{message}（退出码 {c}）") };
                window.push_notification(Notification::error(msg).title(format!("{}没完成", k.label())), cx);
            }
        }
    }

    // ───────────────────────── 日志 ─────────────────────────

    fn append_logs(&mut self, lines: Vec<LogLine>, cx: &mut Context<Self>) {
        let mut to_view = Vec::new();
        for line in lines {
            if self.log_filter.matches(&line) {
                if self.log_paused {
                    self.log_pending += 1;
                } else {
                    to_view.push(line.clone());
                }
            }
            self.logs.push(line);
        }
        self.push_lines_to_view(to_view, cx);
    }

    fn append_panel_logs(&mut self, lines: Vec<LogLine>, cx: &mut Context<Self>) {
        let mut to_view = Vec::new();
        for line in lines {
            if self.log_filter.matches(&line) {
                if self.log_paused {
                    self.log_pending += 1;
                } else {
                    to_view.push(line.clone());
                }
            }
            self.panel_logs.push(line);
        }
        self.push_lines_to_view(to_view, cx);
    }

    fn push_lines_to_view(&mut self, lines: Vec<LogLine>, cx: &mut Context<Self>) {
        if lines.is_empty() {
            return;
        }
        let old_len = self.log_view.borrow().len();
        let added = lines.len();
        let (trim, new_len) = {
            let mut v = self.log_view.borrow_mut();
            v.extend(lines);
            let trim = v.len().saturating_sub(LOG_VIEW_CAP);
            if trim > 0 {
                v.drain(..trim);
            }
            (trim, v.len())
        };
        self.log_state.update(cx, |s, cx| {
            if trim > old_len {
                s.reset(new_len, cx);
            } else {
                if trim > 0 {
                    s.splice(0..trim, 0, cx);
                }
                s.append(added, cx);
            }
        });
    }

    pub(crate) fn rebuild_log_view(&mut self, cx: &mut Context<Self>) {
        let lines = self.logs.collect_merged(&self.panel_logs, &self.log_filter, LOG_VIEW_CAP);
        let n = lines.len();
        *self.log_view.borrow_mut() = lines;
        self.log_pending = 0;
        self.log_state.update(cx, |s, cx| {
            s.reset(n, cx);
            s.scroll_to_end(cx);
        });
        cx.notify();
    }

    pub(crate) fn set_log_source(&mut self, source: usize, cx: &mut Context<Self>) {
        self.log_filter.source = source;
        self.st.selected = if (1..=4).contains(&source) { Some(Svc::ALL[source - 1]) } else { None };
        self.rebuild_log_view(cx);
    }

    pub(crate) fn set_log_level(&mut self, level: Option<LogLevel>, cx: &mut Context<Self>) {
        self.log_filter.min_level = level;
        self.rebuild_log_view(cx);
    }

    pub(crate) fn set_log_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        self.log_paused = paused;
        if !paused {
            self.rebuild_log_view(cx);
        }
        cx.notify();
    }

    /// 单击服务行：选中它并把日志筛到它；再点一次取消。
    pub(crate) fn toggle_select(&mut self, svc: Svc, cx: &mut Context<Self>) {
        if self.st.selected == Some(svc) {
            self.set_log_source(0, cx);
        } else {
            self.set_log_source(1 + svc.index(), cx);
        }
    }

    pub(crate) fn view_logs(&mut self, svc: Svc, cx: &mut Context<Self>) {
        self.log_filter.min_level = None;
        self.set_log_source(1 + svc.index(), cx);
    }

    // ───────────────────────── 操作 ─────────────────────────

    pub(crate) fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dark = !self.dark;
        Theme::change(if self.dark { ThemeMode::Dark } else { ThemeMode::Light }, Some(window), cx);
        cx.notify();
    }

    pub(crate) fn start_all(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.cmd(Command::Up);
        cx.notify();
    }

    pub(crate) fn confirm_stop_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title("停止全部服务？")
                .description("按 前端 → rs-server → 后端 → 数据库 的顺序停。正在用网页的人会断开。")
                .show_cancel(true)
                .ok_text("全部停止")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("取消")
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |app, _| app.cmd(Command::Down { force: false }));
                    true
                })
        });
    }

    fn confirm_force_stop(&mut self, reasons: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let body = format!(
            "正在：{}。手上的活会停在半截，下次启动重做；库版本记录还没写时停下，rs-server 可能一直起不来。",
            reasons.join("；")
        );
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title("后端正在忙，强行停止？")
                .description(body.clone())
                .show_cancel(true)
                .ok_text("强行停止")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("取消")
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |app, _| app.cmd(Command::Down { force: true }));
                    true
                })
        });
    }

    /// 重启：进程已经不在（或异常）时直接起；正常运行的要先确认。
    pub(crate) fn restart(&mut self, svc: Svc, window: &mut Window, cx: &mut Context<Self>) {
        let running_ok = self.st.snapshot.as_ref().and_then(|s| s.svc(svc)).is_some_and(|s| s.state == SvcState::Ok && s.pid != 0);
        if !running_ok {
            self.cmd(Command::RestartService(svc));
            cx.notify();
            return;
        }
        let this = cx.entity().downgrade();
        let body = match svc {
            Svc::Backend => "正在进行的初始化或增量会中断；rs-server 和前端会短暂断开。",
            Svc::Database => "后端、rs-server 会短暂连不上数据库。",
            _ => "网页会短暂打不开。",
        };
        let title = format!("重启{}？", svc.title());
        let ok = format!("重启{}", svc.title());
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title(title.clone())
                .description(body)
                .show_cancel(true)
                .ok_text(ok.clone())
                .cancel_text("取消")
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |app, _| app.cmd(Command::RestartService(svc)));
                    true
                })
        });
    }

    pub(crate) fn confirm_stop(&mut self, svc: Svc, window: &mut Window, cx: &mut Context<Self>) {
        let running: Vec<Svc> = svc
            .dependents()
            .iter()
            .copied()
            .filter(|d| self.st.snapshot.as_ref().and_then(|s| s.svc(*d)).is_some_and(|x| x.pid != 0))
            .collect();
        let this = cx.entity().downgrade();
        let (body, ok) = if running.is_empty() {
            (
                match svc {
                    Svc::Frontend => "网页打不开，直到再次启动。".to_string(),
                    Svc::RsServer => "元数据、提资、校审这些接口不可用，直到再次启动。".to_string(),
                    _ => "依赖它的功能会不可用，直到再次启动。".to_string(),
                },
                format!("停止{}", svc.title()),
            )
        } else {
            (
                format!("{}依赖它，会一起停。", running.iter().map(|s| s.title()).collect::<Vec<_>>().join("、")),
                format!("停止 {} 个服务", running.len() + 1),
            )
        };
        let title = format!("停止{}？", svc.title());
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title(title.clone())
                .description(body.clone())
                .show_cancel(true)
                .ok_text(ok.clone())
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("取消")
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |app, _| app.cmd(Command::StopService { svc, force: false }));
                    true
                })
        });
    }

    pub(crate) fn run_doctor(&mut self, cx: &mut Context<Self>) {
        self.st.doctor = None;
        self.st.doctor_running = true;
        self.cmd(Command::Doctor);
        cx.notify();
    }

    pub(crate) fn fix(&mut self, fix: Fix, window: &mut Window, cx: &mut Context<Self>) {
        match fix {
            Fix::Restart(svc) => self.restart(svc, window, cx),
            Fix::ViewSvc(svc) => self.open_service_sheet(svc, window, cx),
            Fix::ViewJobs => self.open_jobs_sheet(window, cx),
            Fix::ViewDoctor => {
                self.config_step = 1;
                self.open_config_sheet(window, cx);
            }
            Fix::OpenLogsDir => self.open_folder(format!("{}\\logs", self.root_dir()), window, cx),
            Fix::RebuildRooms => self.confirm_rebuild_rooms(window, cx),
        }
    }

    /// 删掉全部房间数据和房间缓存（含已经生成过模型的库），再从设计文件全部重新生成。进行中不能生成模型。
    /// 确认框的话和网页那边（web/build/c3-actions.js 的 `confirmRebuildRooms`）是同一段，改一边要改另一边。
    pub(crate) fn confirm_rebuild_rooms(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title("重新初始化房间模型？")
                .description("会删掉全部房间数据和房间缓存（含已经生成过模型的库），再从设计文件全部重新生成：重新读取每个库的房间数据、重新生成面板、预热网格、逐库重算房间关系。不再读缓存，比以前慢；进行期间不能生成模型，做完才能继续。清理之后如果失败或被中断，房间数据是缺的，要再执行一次（后端重启时也会自动补齐）。")
                .show_cancel(true)
                .ok_text("重新初始化")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("取消")
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |app, _| app.cmd(Command::RebuildRooms));
                    true
                })
        });
    }

    pub(crate) fn root_dir(&self) -> String {
        self.st
            .snapshot
            .as_ref()
            .map(|s| s.root.clone())
            .filter(|r| !r.is_empty())
            .or_else(|| {
                if !self.current_is_remote() {
                    self.opts.local_root.as_ref().map(|p| p.display().to_string())
                } else {
                    None
                }
            })
            .unwrap_or_default()
    }

    /// 远程节点、模拟数据与本机缺目录各自给出清晰提示；本机存在才调用 `explorer.exe`。
    pub(crate) fn open_folder(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.current_is_remote() {
            window.push_notification(
                Notification::info(format!("该目录在远程服务器上（{path}），不能在本机资源管理器中直接打开。")).title("远程目录"),
                cx,
            );
            return;
        }
        if path.trim().is_empty() {
            window.push_notification(Notification::info("还没有拿到运行目录路径。".to_string()).title("打开文件夹"), cx);
            return;
        }
        if std::path::Path::new(&path).is_dir() {
            let _ = std::process::Command::new("explorer.exe").arg(&path).spawn();
        } else if self.driver.is_real() {
            window.push_notification(Notification::warning(format!("本机找不到这个目录：{path}")).title("目录不存在"), cx);
        } else {
            window.push_notification(Notification::info(format!("会打开 {path}（模拟数据，这个目录不存在）")).title("打开文件夹"), cx);
        }
    }

    pub(crate) fn inject(&mut self, fault: Fault, cx: &mut Context<Self>) {
        self.cmd(Command::InjectFault(fault));
        cx.notify();
    }

    /// 增量同步开关：开 = 后端队列恢复出队；关 = 暂停（状态以后端的 queue_paused 为准，下一份快照就看得到）。
    pub(crate) fn set_increments(&mut self, on: bool, cx: &mut Context<Self>) {
        self.cmd(Command::SetIncrements(on));
        cx.notify();
    }

    /// 「自动重启」开关（规范 045）：开关的样子以代理下一份快照为准。
    pub(crate) fn set_watchdog(&mut self, on: bool, cx: &mut Context<Self>) {
        self.cmd(Command::SetWatchdog(on));
        cx.notify();
    }

    /// 恢复一个被守护暂停了的服务。
    pub(crate) fn resume_watchdog(&mut self, svc: Svc, cx: &mut Context<Self>) {
        self.cmd(Command::ResumeWatchdog(svc));
        cx.notify();
    }

    // ───────────────────────── 多服务器 ─────────────────────────

    /// 换到另一台：选中那台的 slot 和后台那台对调；保留各自 dbnums/picked/generating。
    pub(crate) fn switch_to(&mut self, to: ServerId, window: &mut Window, cx: &mut Context<Self>) {
        if to == self.current {
            return;
        }
        let Some(slot) = self.parked.remove(&to) else { return };
        let old = ServerSlot {
            driver: std::mem::replace(&mut self.driver, slot.driver),
            st: std::mem::replace(&mut self.st, slot.st),
            logs: std::mem::replace(&mut self.logs, slot.logs),
            dbnums: std::mem::replace(&mut self.dbnums, slot.dbnums),
            picked: std::mem::replace(&mut self.picked, slot.picked),
            gen_checked: std::mem::replace(&mut self.gen_checked, slot.gen_checked),
            generating: std::mem::replace(&mut self.generating, slot.generating),
            preview: std::mem::replace(&mut self.preview, slot.preview),
            rs_users: std::mem::replace(&mut self.rs_users, slot.rs_users),
            rs_users_loaded: std::mem::replace(&mut self.rs_users_loaded, slot.rs_users_loaded),
            rs_last_state: std::mem::replace(&mut self.rs_last_state, slot.rs_last_state),
        };
        let from = std::mem::replace(&mut self.current, to);
        if from != ServerId::MAX {
            self.parked.insert(from, old);
        } else {
            let mut old_drv = old.driver;
            old_drv.shutdown(true);
        }
        #[cfg(feature = "remote")]
        {
            if let Some(h) = self.handles.get(&from) {
                h.set_focus(Focus::Background);
            }
            if let Some(h) = self.handles.get(&to) {
                h.set_focus(Focus::Selected);
            }
        }
        self.root_probe = RootProbe::Idle;
        if matches!(self.sheet, Some(SheetKind::Config | SheetKind::Service(_) | SheetKind::Jobs | SheetKind::Generate)) {
            self.close_sheet(window, cx);
        }
        self.form_errors.clear();
        self.config_step = 0;
        self.rebuild_log_view(cx);
        self.panel.selected = self.fleet.get(to).map(|s| s.name.clone());
        self.save_panel();
        cx.notify();
    }

    pub(crate) fn select_server(&mut self, id: ServerId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(sw) = self.fleet.select(id) {
            self.switch_to(sw.to, window, cx);
        }
    }

    fn select_nth_server(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(sw) = self.fleet.select_nth(n) {
            self.switch_to(sw.to, window, cx);
        }
    }

    fn step_server(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(sw) = self.fleet.select_step(delta) {
            self.switch_to(sw.to, window, cx);
        }
    }

    pub(crate) fn save_panel(&mut self) {
        if let Some(store) = &self.store
            && let Err(e) = store.save_panel(&self.panel)
        {
            tracing::warn!(target: "app", "面板设置没存上：{e}");
        }
    }

    fn save_servers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = &self.store else { return };
        let list = ServerList { servers: self.fleet.servers().iter().filter_map(|s| self.entries.get(&s.id).cloned()).collect() };
        if let Err(msg) = store.save_servers(&list) {
            window.push_notification(Notification::error(msg).title("服务器列表没存上"), cx);
        }
    }

    /// 列表、汇总条、横幅、抽屉上所有点击都到这里。
    pub(crate) fn fleet_action(&mut self, action: FleetAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            FleetAction::Select(id) => self.select_server(id, window, cx),
            FleetAction::ToggleList => {
                let width = window.viewport_size().width.as_f32();
                let mode = fleet_state::list_mode(width, self.fleet.len(), self.panel.list_collapsed);
                if let Some(collapsed) = fleet_state::toggle_list(mode) {
                    self.panel.list_collapsed = Some(collapsed);
                    self.save_panel();
                }
            }
            FleetAction::OpenServers => {
                if self.sheet != Some(SheetKind::Servers) {
                    self.open_sheet(SheetKind::Servers, window, cx);
                }
            }
            #[cfg(feature = "remote")]
            FleetAction::OpenUpgrade => self.open_upgrade_sheet(window, cx),
            FleetAction::Add => {
                self.drawer = DrawerState { mode: FormMode::Adding, ..DrawerState::closed() };
                self.server_form.load(None, window, cx);
                self.fleet_action(FleetAction::OpenServers, window, cx);
            }
            FleetAction::Edit(id) => {
                let Some(e) = self.entries.get(&id).cloned() else { return };
                let has_token = e.password.is_saved() || e.token.is_saved();
                let has_key = e.upgrade_key.is_saved();
                self.drawer = DrawerState {
                    mode: FormMode::Editing { id, has_token, has_upgrade_key: has_key },
                    auto_upgrade: e.auto_upgrade,
                    ..DrawerState::closed()
                };
                self.server_form.load(Some((&e.name, &e.address, e.port, &e.username, &e.note, has_token, has_key)), window, cx);
                self.fleet_action(FleetAction::OpenServers, window, cx);
            }
            FleetAction::Delete(id) => self.delete_server(id, window, cx),
            FleetAction::Move(id, delta) => {
                if self.fleet.move_by(id, delta) {
                    self.save_servers(window, cx);
                }
            }
            FleetAction::SetAutoUpgrade(on) => {
                self.drawer.auto_upgrade = on;
            }
            FleetAction::ClearUpgradeKey => {
                self.drawer.clear_upgrade_key = true;
                if let FormMode::Editing { id, has_token, .. } = self.drawer.mode {
                    self.drawer.mode = FormMode::Editing { id, has_token, has_upgrade_key: false };
                }
                self.server_form.upgrade_key.update(cx, |s, cx| {
                    s.set_value("", window, cx);
                    s.set_placeholder("已标记清除，保存后生效", window, cx);
                });
            }
            FleetAction::Test => {
                #[cfg(feature = "remote")]
                self.test_server(window, cx);
            }
            FleetAction::Save => self.save_server(window, cx),
            FleetAction::CancelEdit => {
                self.drawer = DrawerState::closed();
                self.server_form.clear_token(window, cx);
            }
            FleetAction::Retry(id) => {
                self.fleet.retry(id, Instant::now());
                #[cfg(feature = "remote")]
                if let Some(h) = self.handles.get(&id) {
                    h.retry_now();
                }
                if id == self.current {
                    self.cmd(Command::RefreshNow);
                }
            }
            FleetAction::Relaunch(id) => {
                #[cfg(feature = "remote")]
                self.relaunch_local(id, window, cx);
                let _ = id;
            }
        }
        cx.notify();
    }

    fn delete_server(&mut self, id: ServerId, window: &mut Window, cx: &mut Context<Self>) {
        let was_current = id == self.current;
        let switch = self.fleet.remove(id);
        self.entries.remove(&id);
        self.summary_seq.remove(&id);
        self.handles.remove(&id);
        if let Some(sw) = switch {
            // 删的是选中的那台：先换到邻居，它自己的 slot 就停到 parked 里了
            self.switch_to(sw.to, window, cx);
        }
        if let Some(mut slot) = self.parked.remove(&id) {
            slot.driver.shutdown(true);
        } else if was_current && switch.is_none() {
            // 删掉最后一台（也是当前选中）：立刻关掉驱动，进入无服务器空态，不再留下孤儿线程
            let mut old = std::mem::replace(&mut self.driver, Box::new(NullDriver));
            old.shutdown(true);
            self.current = ServerId::MAX;
            self.st = DashState::default();
            self.logs = LogStore::default();
            self.dbnums.clear();
            self.picked.clear();
            self.gen_checked = false;
            self.generating.clear();
            self.preview = None;
            self.form_errors.clear();
            self.config_step = 0;
            self.root_probe = RootProbe::Idle;
            self.rebuild_log_view(cx);
            self.panel.selected = None;
            self.save_panel();
            if matches!(self.sheet, Some(SheetKind::Config | SheetKind::Service(_) | SheetKind::Jobs | SheetKind::Generate)) {
                self.close_sheet(window, cx);
            }
        }
        if matches!(self.drawer.mode, FormMode::Editing { id: editing, .. } if editing == id) {
            self.drawer = DrawerState::closed();
            self.server_form.clear_token(window, cx);
        }
        self.save_servers(window, cx);
    }

    /// 「保存」：先在界面上检查，过了才写 servers.toml（令牌与升级密钥 DPAPI 加密）。地址或令牌变了就换一个新的 AgentClient。
    fn save_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.server_form.read(self.drawer.auto_upgrade, cx);
        let editing = match self.drawer.mode {
            FormMode::Editing { id, has_token, .. } => Some((id, has_token)),
            _ => None,
        };
        let others = self.fleet.other_names(editing.map(|e| e.0));
        let form = match fleet_state::validate_form(&input, &others, editing.is_some_and(|e| e.1)) {
            Ok(form) => form,
            Err(errors) => {
                self.drawer.errors = errors;
                return;
            }
        };
        let now = Instant::now();
        let endpoint = client_store::endpoint(&form.address, form.port);
        let token_changed = form.password.is_some() || form.token.is_some();
        let id = match editing {
            None => {
                let id = self.fleet.add(&form.name, &endpoint, false, now);
                self.fleet.set_auto_upgrade(id, form.auto_upgrade);
                let entry = ServerEntry {
                    name: form.name,
                    address: form.address,
                    port: form.port,
                    username: form.username,
                    password: form.password.map(StoredToken::Present).unwrap_or_default(),
                    token: form.token.map(StoredToken::Present).unwrap_or_default(),
                    note: form.note,
                    order: 0,
                    upgrade_key: form.upgrade_key.map(StoredToken::Present).unwrap_or_default(),
                    auto_upgrade: form.auto_upgrade,
                };
                self.entries.insert(id, entry);
                id
            }
            Some((id, _)) => {
                let Some(e) = self.entries.get_mut(&id) else { return };
                let user_changed = e.username != form.username;
                e.name = form.name;
                e.address = form.address;
                e.port = form.port;
                e.username = form.username;
                e.note = form.note;
                e.auto_upgrade = form.auto_upgrade;
                if let Some(p) = form.password {
                    e.password = StoredToken::Present(p);
                    e.token = StoredToken::None;
                } else if user_changed {
                    e.token = StoredToken::None;
                }
                if let Some(t) = form.token {
                    e.token = StoredToken::Present(t);
                }
                if let Some(k) = form.upgrade_key {
                    e.upgrade_key = StoredToken::Present(k);
                } else if self.drawer.clear_upgrade_key {
                    e.upgrade_key = StoredToken::None;
                }
                let name = e.name.clone();
                self.fleet.set_auto_upgrade(id, e.auto_upgrade);
                let moved = self.fleet.update(id, &name, &endpoint, now);
                if id == self.current {
                    self.panel.selected = Some(name.clone());
                    self.save_panel();
                    #[cfg(feature = "remote")]
                    if let Some(h) = self.handles.get(&id) {
                        h.set_display_name(&name);
                    }
                }
                if !moved && !token_changed {
                    self.save_servers(window, cx);
                    self.drawer = DrawerState::closed();
                    self.server_form.clear_token(window, cx);
                    return;
                }
                self.fleet.reset_conn(id, now);
                id
            }
        };
        #[cfg(feature = "remote")]
        {
            if self.current == ServerId::MAX {
                if let Some(sw) = self.fleet.select(id) {
                    let _ = sw;
                    self.current = id;
                    let entry = self.entries.get(&id).cloned();
                    if let Some(entry) = entry {
                        let (slot, handle) = connect_remote(id, &entry, Focus::Selected, window, cx);
                        self.handles.insert(id, handle);
                        let mut old = std::mem::replace(&mut self.driver, slot.driver);
                        old.shutdown(true);
                        self.st = slot.st;
                        self.logs = slot.logs;
                        self.rebuild_log_view(cx);
                        self.panel.selected = Some(entry.name);
                        self.save_panel();
                    }
                }
            } else {
                self.reconnect(id, window, cx);
            }
        }
        #[cfg(not(feature = "remote"))]
        let _ = id;
        self.save_servers(window, cx);
        self.drawer = DrawerState::closed();
        self.server_form.clear_token(window, cx);
    }

    /// 给这台换一个新的数据层（新加的、改了地址或令牌的）。选中的那台就地换掉，状态和日志清空。
    #[cfg(feature = "remote")]
    fn reconnect(&mut self, id: ServerId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get(&id).cloned() else { return };
        let focus = if id == self.current { Focus::Selected } else { Focus::Background };
        let (slot, handle) = connect_remote(id, &entry, focus, window, cx);
        self.handles.insert(id, handle);
        self.summary_seq.remove(&id);
        if id == self.current {
            let mut old = std::mem::replace(&mut self.driver, slot.driver);
            old.shutdown(true);
            self.st = slot.st;
            self.logs = slot.logs;
            self.dbnums = slot.dbnums;
            self.picked = slot.picked;
            self.gen_checked = slot.gen_checked;
            self.generating = slot.generating;
            self.preview = slot.preview;
            self.rebuild_log_view(cx);
        } else if let Some(mut old) = self.parked.insert(id, slot) {
            old.driver.shutdown(true);
        }
    }

    /// 「测试连接」：不建 AgentClient，问一次 `/v1/ping` 和 `/v1/info`（后台线程），结果分三种失败说清楚。
    #[cfg(feature = "remote")]
    fn test_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.server_form.read(self.drawer.auto_upgrade, cx);
        let (address, port) = match fleet_state::validate_endpoint(&input.address, &input.port) {
            Ok(found) => found,
            Err(errs) => {
                self.drawer.errors = errs;
                return;
            }
        };
        let username = {
            let u = input.username.trim();
            if u.is_empty() { "admin".to_string() } else { u.to_string() }
        };
        let (saved_pass, saved_tok) = match self.drawer.mode {
            FormMode::Editing { id, .. } => self
                .entries
                .get(&id)
                .map(|e| (
                    e.password.secret().map(|s| s.expose().to_string()),
                    e.token.secret().map(|s| s.expose().to_string()),
                ))
                .unwrap_or((None, None)),
            _ => (None, None),
        };
        let password = if !input.password.is_empty() { input.password.clone() } else { saved_pass.unwrap_or_default() };
        let token = Token::new(saved_tok.unwrap_or_default());
        self.drawer.errors.clear();
        self.drawer.test_gen = self.drawer.test_gen.wrapping_add(1);
        let test_gen = self.drawer.test_gen;
        self.drawer.test = TestState::Running;
        self.drawer.test_endpoint = client_store::endpoint(&address, port);
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { remote::test_connection_with_login(&address, port, &username, &password, &token).map(|(p, _)| p) })
                .await;
            let probe = match result {
                Ok(p) => Probe::Ok {
                    agent_version: p.info.agent_version,
                    stack_name: p.info.name,
                    stack_version: p.info.stack_version,
                    rtt_ms: p.rtt_ms.min(u32::MAX as u64) as u32,
                },
                Err(ConnState::Unauthorized) => Probe::WrongToken,
                Err(ConnState::Incompatible { agent_version, schema }) => Probe::OldAgent { agent_version, schema },
                Err(ConnState::Unreachable { reason }) => Probe::WrongAddress(bare_reason(reason)),
                Err(other) => Probe::WrongAddress(format!("{other:?}")),
            };
            let _ = this.update(cx, |app, cx| {
                if app.drawer.test_gen != test_gen || app.sheet != Some(SheetKind::Servers) || matches!(app.drawer.mode, FormMode::Closed) {
                    return;
                }
                app.drawer.test = TestState::Done(probe);
                cx.notify();
            });
        })
        .detach();
    }

    /// 本机那一项「重新拉起代理」：后台线程跑 `ensure_local_agent`，成功后按新端口/令牌重建 `AgentClient`。
    #[cfg(feature = "remote")]
    fn relaunch_local(&mut self, id: ServerId, window: &mut Window, cx: &mut Context<Self>) {
        let root_str = self.root_dir();
        let root = if !root_str.is_empty() {
            PathBuf::from(root_str)
        } else if let Some(r) = &self.opts.local_root {
            r.clone()
        } else {
            window.push_notification(Notification::warning("还不知道本机的安装目录：关掉面板再开一次。".to_string()), cx);
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_executor().spawn(async move { remote::ensure_local_agent(&root) }).await;
            let _ = this.update_in(cx, |app, window, cx| match result {
                Ok(agent) => {
                    let mut opts = AgentClientOptions::local(&agent);
                    opts.backoff = fleet_state::backoff;
                    let client = AgentClient::new(opts);
                    let handle = client.handle();
                    let focus = if id == app.current { Focus::Selected } else { Focus::Background };
                    handle.set_focus(focus);
                    let mut driver: Box<dyn StackDriver> = Box::new(client);
                    let (tx, rx) = async_channel::bounded(200_000);
                    driver.start(tx);
                    pump_server(id, rx, window, cx);
                    app.handles.insert(id, handle);
                    app.fleet.reset_conn(id, Instant::now());
                    if id == app.current {
                        std::mem::replace(&mut app.driver, driver).shutdown(true);
                        app.cmd(Command::RefreshNow);
                    } else if let Some(slot) = app.parked.get_mut(&id) {
                        std::mem::replace(&mut slot.driver, driver).shutdown(true);
                    } else {
                        driver.shutdown(true);
                    }
                }
                Err(e) => window.push_notification(Notification::error(e).title("没拉起本机的代理"), cx),
            });
        })
        .detach();
    }

    /// 自检「本机经代理」：把选中的本机那一台的数据层换成连 `127.0.0.1:<port>` 的 `AgentClient`。
    #[cfg(feature = "remote")]
    pub(crate) fn attach_local_agent(&mut self, port: u16, token: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mut opts = AgentClientOptions::new(LOCAL_NAME, "127.0.0.1", port, Token::new(token));
        opts.backoff = fleet_state::backoff;
        let client = AgentClient::new(opts);
        let handle = client.handle();
        let mut driver: Box<dyn StackDriver> = Box::new(client);
        let (tx, rx) = async_channel::bounded(200_000);
        driver.start(tx);
        pump_server(self.current, rx, window, cx);
        std::mem::replace(&mut self.driver, driver).shutdown(true);
        self.handles.insert(self.current, handle);
        self.fleet.reset_conn(self.current, Instant::now());
        self.st = DashState::default();
        self.logs = LogStore::default();
        self.rebuild_log_view(cx);
        cx.notify();
    }

    /// 选中那台连不上时的横幅。「重新拉起代理」只给经代理的本机那一台（直接管 stack 时没有代理可拉）。
    pub(crate) fn connection_banner(&self, now: Instant, data_clock: Option<&str>) -> Option<fleet_state::Banner> {
        let mut b = self.fleet.banner(now, data_clock)?;
        b.relaunch = b.relaunch && self.has_handle(self.current);
        if b.relaunch && matches!(b.kind, BannerKind::Unreachable | BannerKind::NeverConnected) {
            let reason = match self.fleet.get(self.current).and_then(|s| s.conn.last_failure.as_ref()) {
                Some(Failure::Unreachable(r)) if !r.trim().is_empty() => r.trim().trim_end_matches('。').to_string(),
                _ => "没有回应".to_string(),
            };
            b.text = match (b.kind, data_clock) {
                (BannerKind::Unreachable, Some(t)) => format!("本机代理不在了（{reason}）：点「重新拉起代理」。下面是 {t} 的数据。"),
                (BannerKind::Unreachable, None) => format!("本机代理不在了（{reason}）：点「重新拉起代理」。"),
                _ => format!("本机代理没起来（{reason}）：点「重新拉起代理」。"),
            };
        }
        Some(b)
    }

    /// 选中的这台是不是在别的电脑上（经代理、又不是本机那一项）：配置抽屉的「选择…」要换成「探测」。
    pub(crate) fn current_is_remote(&self) -> bool {
        self.has_handle(self.current) && self.fleet.get(self.current).is_some_and(|s| !s.local)
    }

    /// 远程时配置抽屉的「探测」（R10）：问代理服务器上这个路径在不在、是不是目录、读不读得了。
    #[cfg(feature = "remote")]
    pub(crate) fn probe_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.form_value(&self.form.root, cx);
        if path.is_empty() {
            self.root_probe = RootProbe::Done(false, "先填服务器上的工程根目录，再探测".into());
            cx.notify();
            return;
        }
        let Some(handle) = self.handles.get(&self.current).cloned() else { return };
        let server = self.current;
        self.root_probe = RootProbe::Running;
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_executor().spawn(async move { handle.probe_path(&path) }).await;
            let outcome = match result {
                Ok(p) if p.exists && p.is_dir && p.readable => (true, "服务器上有这个文件夹，读得了".to_string()),
                Ok(p) if p.exists && p.is_dir => (false, "服务器上有这个文件夹，但代理读不了（权限？）".to_string()),
                Ok(p) if p.exists => (false, "服务器上有这个路径，但它不是文件夹".to_string()),
                Ok(_) => (false, "服务器上没有这个路径".to_string()),
                Err(e) => (false, e),
            };
            let _ = this.update(cx, |app, cx| {
                if app.current == server {
                    app.root_probe = RootProbe::Done(outcome.0, outcome.1);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    #[cfg(not(feature = "remote"))]
    pub(crate) fn probe_root(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}

    /// 给 `ui\fleet.rs` 的组件的回调：点击都转到 `fleet_action`。
    pub(crate) fn fleet_handler(&self, cx: &mut Context<Self>) -> OnFleet {
        let weak = cx.entity().downgrade();
        Rc::new(move |action, window, cx| {
            let _ = weak.update(cx, |app, cx| app.fleet_action(action, window, cx));
        })
    }

    /// 「生成模型」勾选：勾上打开选库的抽屉并读库列表；去掉就关抽屉、清掉已勾的库。
    pub(crate) fn toggle_generate(&mut self, checked: bool, window: &mut Window, cx: &mut Context<Self>) {
        if checked {
            self.gen_checked = true;
            self.cmd(Command::ListDbnums);
            if self.sheet != Some(SheetKind::Generate) {
                self.open_sheet(SheetKind::Generate, window, cx);
            }
        } else {
            self.gen_checked = false;
            if self.st.job.as_ref().is_none_or(|j| j.kind != JobKind::Init) {
                self.picked.clear();
            }
            if self.sheet == Some(SheetKind::Generate) {
                self.close_sheet(window, cx);
            }
        }
        cx.notify();
    }

    /// 只给勾选的库生成。没勾「生成模型」或一个库都没选就什么都不做。
    pub(crate) fn start_generate(&mut self, cx: &mut Context<Self>) {
        if !self.gen_checked || self.picked.is_empty() {
            return;
        }
        let room = self.st.snapshot.as_ref().and_then(|s| s.backend.as_ref());
        let status = room.map(|b| b.room_status.as_str()).unwrap_or("");
        let busy = room.is_some_and(|b| b.room_busy());
        let allow = status == "degraded" && self.allow_degraded_rooms;
        if crate::model::room_init_block(status, busy, allow).is_some() {
            return;
        }
        let dbs: Vec<u32> = self.picked.iter().copied().collect();
        self.generating = dbs.clone();
        self.cmd(Command::Init { dbnums: dbs, allow_degraded_rooms: allow });
        cx.notify();
    }

    /// 无需逐个勾选，将全部未初始化的设计库一次性排入初始化队列。
    pub(crate) fn start_generate_all(&mut self, cx: &mut Context<Self>) {
        if !self.gen_checked {
            return;
        }
        let room = self.st.snapshot.as_ref().and_then(|s| s.backend.as_ref());
        let status = room.map(|b| b.room_status.as_str()).unwrap_or("");
        let busy = room.is_some_and(|b| b.room_busy());
        let allow = status == "degraded" && self.allow_degraded_rooms;
        if crate::model::room_init_block(status, busy, allow).is_some() {
            return;
        }
        let mut dbs: Vec<u32> = self
            .dbnums
            .iter()
            .filter(|r| !r.initialized && (r.db_type.is_empty() || r.db_type == "DESI" || r.db_type == "ISOD"))
            .map(|r| r.dbnum)
            .collect();
        dbs.sort_unstable();
        dbs.dedup();
        if dbs.is_empty() {
            return;
        }
        self.generating = dbs.clone();
        self.cmd(Command::Init { dbnums: dbs, allow_degraded_rooms: allow });
        cx.notify();
    }

    // ───────────────────────── 抽屉和对话框 ─────────────────────────

    pub(crate) fn open_sheet(&mut self, kind: SheetKind, window: &mut Window, cx: &mut Context<Self>) {
        self.sheet = Some(kind);
        let app = cx.entity();
        let view = cx.new(|cx| SheetView::new(&app, kind, cx));
        let (title, size) = match kind {
            SheetKind::Config => ("配置工程".to_string(), px(520.)),
            SheetKind::Service(s) => (s.title().to_string(), px(560.)),
            SheetKind::Jobs => ("后端任务".to_string(), px(560.)),
            SheetKind::Generate => ("生成模型".to_string(), px(660.)),
            SheetKind::Servers => ("服务器".to_string(), px(520.)),
            #[cfg(feature = "remote")]
            SheetKind::Upgrade => ("软件升级与历史回滚".to_string(), px(740.)),
        };
        let weak = cx.entity().downgrade();
        window.open_sheet_at(Placement::Right, cx, move |sheet, _, _| {
            let weak = weak.clone();
            sheet
                .title(title.clone())
                .size(size)
                .resizable(false)
                .on_close(move |_, window, cx| {
                    let _ = weak.update(cx, |app, cx| {
                        // 换抽屉时旧抽屉的回调可能晚到：只收拾自己那一个
                        if app.sheet != Some(kind) {
                            return;
                        }
                        if kind == SheetKind::Generate {
                            app.gen_checked = false;
                            if app.st.job.as_ref().is_none_or(|j| j.kind != JobKind::Init) {
                                app.picked.clear();
                            }
                        }
                        if kind == SheetKind::Servers {
                            app.drawer = DrawerState::closed();
                            app.server_form.clear_token(window, cx);
                        }
                        app.sheet = None;
                        cx.notify();
                    });
                })
                .child(view.clone())
        });
        cx.notify();
    }

    fn fill_config_form(&self, p: &ProjectInfo, window: &mut Window, cx: &mut Context<Self>) {
        let pairs = [
            (&self.form.root, p.e3d_root.clone()),
            (&self.form.name, p.name.clone()),
            (&self.form.dir, p.dir.clone()),
            (&self.form.code, p.code.clone()),
            (&self.form.mdb, p.mdb.clone()),
        ];
        for (state, value) in pairs {
            state.update(cx, |s, cx| s.set_value(value, window, cx));
        }
        if !p.e3d_version.is_empty() {
            let target = SharedString::from(p.e3d_version.clone());
            self.form.version.update(cx, |s, cx| s.set_selected_value(&target, window, cx));
        }
    }

    #[cfg(feature = "remote")]
    fn fill_services_config(&mut self, cfg: &deploy_dash_proto::ConfigSummary, window: &mut Window, cx: &mut Context<Self>) {
        let mut ports = [8009u16, 8022, 9098, 3100];
        for s in &cfg.services {
            if let Some(i) = s.name.index() {
                ports[i] = s.port;
            }
        }
        let db_host = if cfg.database.host.trim().is_empty() { deploy_agent::server::default_local_ip() } else { cfg.database.host.clone() };
        for (state, val) in [
            (&self.form.db_host, db_host),
            (&self.form.db_user, cfg.database.user.clone()),
            (&self.form.db_pass, String::new()),
            (&self.form.port_db, ports[0].to_string()),
            (&self.form.port_be, ports[1].to_string()),
            (&self.form.port_rs, ports[2].to_string()),
            (&self.form.port_fe, ports[3].to_string()),
        ] {
            state.update(cx, |s, cx| s.set_value(val, window, cx));
        }
        self.form.loopback_only = cfg.listen.loopback_only;
        self.form.db_pass_set = cfg.database.password_set;
    }

    pub(crate) fn open_config_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.root_probe = RootProbe::Idle;
        self.form.services_saving = false;
        self.form_errors.clear();
        let prefill = self
            .st
            .snapshot
            .as_ref()
            .and_then(|s| s.project.as_ref().or(s.project_defaults.as_ref()))
            .cloned();
        if let Some(p) = &prefill {
            self.fill_config_form(p, window, cx);
        }
        if let Some(snap) = self.st.snapshot.as_ref() {
            let mut ports = [8009u16, 8022, 9098, 3100];
            for s in &snap.services {
                ports[s.svc.index()] = s.port;
            }
            for (state, val) in [
                (&self.form.port_db, ports[0].to_string()),
                (&self.form.port_be, ports[1].to_string()),
                (&self.form.port_rs, ports[2].to_string()),
                (&self.form.port_fe, ports[3].to_string()),
            ] {
                state.update(cx, |s, cx| s.set_value(val, window, cx));
            }
            if self.form_value(&self.form.db_host, cx).is_empty() {
                let ip = deploy_agent::server::default_local_ip();
                self.form.db_host.update(cx, |s, cx| s.set_value(ip, window, cx));
            }
        }
        #[cfg(feature = "remote")]
        if let Some(h) = self.handles.get(&self.current).cloned() {
            let server = self.current;
            let need_proj = prefill.is_none();
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(cfg) = cx.background_executor().spawn(async move { h.config_summary() }).await {
                    let _ = this.update_in(cx, |app, window, cx| {
                        if app.current == server && app.sheet == Some(SheetKind::Config) {
                            if need_proj
                                && let Some(p) = &cfg.project
                                && app.form_value(&app.form.root, cx).is_empty()
                                && app.form_value(&app.form.name, cx).is_empty()
                            {
                                let info = ProjectInfo {
                                    e3d_root: p.e3d_root.clone(),
                                    name: p.name.clone(),
                                    dir: p.dir.clone(),
                                    code: p.code.clone(),
                                    e3d_version: p.e3d_version.clone(),
                                    mdb: p.mdb.clone(),
                                };
                                app.fill_config_form(&info, window, cx);
                            }
                            app.fill_services_config(&cfg, window, cx);
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        } else if let Some(local_root) = self.opts.local_root.clone() {
            let cfg = deploy_agent::stackcfg::summary(&local_root.join("stack.toml"), &local_root, None, &[], env!("CARGO_PKG_VERSION"));
            self.fill_services_config(&cfg, window, cx);
        }
        self.open_sheet(SheetKind::Config, window, cx);
    }

    pub(crate) fn open_service_sheet(&mut self, svc: Svc, window: &mut Window, cx: &mut Context<Self>) {
        self.open_sheet(SheetKind::Service(svc), window, cx);
    }

    pub(crate) fn open_jobs_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_sheet(SheetKind::Jobs, window, cx);
    }

    pub(crate) fn close_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sheet == Some(SheetKind::Generate) {
            self.gen_checked = false;
        }
        window.close_sheet(cx);
        self.sheet = None;
        cx.notify();
    }

    pub(crate) fn form_value(&self, which: &Entity<InputState>, cx: &App) -> String {
        which.read(cx).value().trim().to_string()
    }

    /// 「保存并检查」：先校验工程与服务/数据库参数，先落盘服务端口与远程库配置，再发 configure + doctor。
    pub(crate) fn save_and_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.services_saving {
            return;
        }
        let form = ProjectForm {
            e3d_root: self.form_value(&self.form.root, cx),
            name: self.form_value(&self.form.name, cx),
            dir: self.form_value(&self.form.dir, cx),
            code: self.form_value(&self.form.code, cx),
            e3d_version: self.form.version.read(cx).selected_value().map(|v| v.to_string()).unwrap_or_else(|| "e3d31".into()),
            mdb: self.form_value(&self.form.mdb, cx),
        };
        let db_host_raw = self.form_value(&self.form.db_host, cx);
        let db_host = if db_host_raw.is_empty() { deploy_agent::server::default_local_ip() } else { db_host_raw };
        let db_user = self.form_value(&self.form.db_user, cx);
        let db_pass = self.form.db_pass.read(cx).value().to_string();
        let parse_port = |s: &str, def: u16| -> Result<u16, String> {
            let t = s.trim();
            if t.is_empty() {
                return Ok(def);
            }
            t.parse::<u16>().ok().filter(|&p| p > 0).ok_or_else(|| "端口要是 1–65535 的整数".to_string())
        };
        let mut errors = Vec::new();
        if form.e3d_root.is_empty() {
            errors.push(("root", "必填：E3D 工程根目录".to_string()));
        }
        if form.name.is_empty() {
            errors.push(("name", "必填：项目名".to_string()));
        }
        if ["/", "\\", ":", ".."].iter().any(|bad| form.dir.contains(bad)) || form.dir == "." {
            errors.push(("dir", "只能写一段文件夹名，不能带 / \\ : ..".to_string()));
        }
        if form.code.parse::<u32>().is_err() {
            errors.push(("code", "项目编码要是整数".to_string()));
        }
        if db_host.chars().any(|c| c.is_whitespace() || c == '/' || c == '\\' || c == '"' || c.is_control()) || db_host.matches(':').count() == 1 {
            errors.push(("db_host", "请只填数据库 IP 或主机名，不要带端口或斜杠".to_string()));
        }
        if db_user.chars().any(|c| c.is_control()) {
            errors.push(("db_user", "用户名不能含控制字符".to_string()));
        }
        if db_pass.chars().any(|c| c.is_control()) {
            errors.push(("db_pass", "密码不能含控制字符".to_string()));
        }
        let p_db = parse_port(&self.form_value(&self.form.port_db, cx), 8009).map_err(|e| errors.push(("port_db", e))).unwrap_or(8009);
        let p_be = parse_port(&self.form_value(&self.form.port_be, cx), 8022).map_err(|e| errors.push(("port_be", e))).unwrap_or(8022);
        let p_rs = parse_port(&self.form_value(&self.form.port_rs, cx), 9098).map_err(|e| errors.push(("port_rs", e))).unwrap_or(9098);
        let p_fe = parse_port(&self.form_value(&self.form.port_fe, cx), 3100).map_err(|e| errors.push(("port_fe", e))).unwrap_or(3100);
        let port_items = [("port_db", "数据库", p_db), ("port_be", "后端", p_be), ("port_rs", "rs-server", p_rs), ("port_fe", "前端", p_fe)];
        for i in 0..port_items.len() {
            for j in (i + 1)..port_items.len() {
                if port_items[i].2 == port_items[j].2 {
                    errors.push((port_items[j].0, format!("{}与{}端口不能重复（{}）", port_items[i].1, port_items[j].1, port_items[j].2)));
                }
            }
        }
        self.form_errors = errors;
        if !self.form_errors.is_empty() {
            cx.notify();
            return;
        }
        let loopback_only = self.form.loopback_only;

        #[cfg(feature = "remote")]
        if let Some(h) = self.handles.get(&self.current).cloned() {
            let mut body_obj = deploy_dash_proto::serde_json::json!({
                "database": p_db,
                "backend": p_be,
                "rs_server": p_rs,
                "frontend": p_fe,
                "loopback_only": loopback_only,
                "database_host": db_host,
                "database_user": db_user,
            });
            if !db_pass.is_empty() {
                body_obj["database_password"] = deploy_dash_proto::serde_json::Value::String(db_pass);
            }
            let body_json = body_obj.to_string();
            let server = self.current;
            self.form.services_saving = true;
            cx.notify();
            cx.spawn_in(window, async move |this, cx| {
                let res = cx.background_executor().spawn(async move { h.put_services_config(&body_json) }).await;
                let _ = this.update_in(cx, |app, _window, cx| {
                    app.form.services_saving = false;
                    if app.current != server {
                        return;
                    }
                    match res {
                        Ok(()) => {
                            app.config_step = 1;
                            app.st.doctor = None;
                            app.st.doctor_running = true;
                            app.cmd(Command::Configure(form));
                        }
                        Err(msg) => {
                            app.form_errors = vec![("services", msg)];
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        #[cfg(feature = "remote")]
        if let Some(local_root) = self.opts.local_root.clone() {
            let upd = deploy_agent::stackcfg::ServicesPortUpdate {
                database: p_db,
                backend: p_be,
                rs_server: p_rs,
                frontend: p_fe,
                loopback_only,
                stack_name: None,
                reset_work: false,
                database_host: Some(db_host),
                database_user: Some(db_user),
                database_password: (!db_pass.is_empty()).then_some(db_pass),
                room_enabled: None,
                room_key_words: None,
                ..Default::default()
            };
            if let Err(msg) = deploy_agent::stackcfg::update_services_toml(&local_root.join("stack.toml"), &upd) {
                self.form_errors = vec![("services", msg)];
                cx.notify();
                return;
            }
        }
        self.config_step = 1;
        self.st.doctor = None;
        self.st.doctor_running = true;
        self.cmd(Command::Configure(form));
        let _ = window;
        cx.notify();
    }

    pub(crate) fn start_from_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_sheet(window, cx);
        self.cmd(Command::Up);
    }

    pub(crate) fn pick_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("选择 E3D 工程根目录".into()) });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                this.update_in(cx, |app, window, cx| {
                    let root = app.form.root.clone();
                    root.update(cx, |s, cx| s.set_value(p.display().to_string(), window, cx));
                })?;
            }
            anyhow::Ok(())
        })
        .detach();
    }

    pub(crate) fn open_changelog_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let app = cx.entity();
        let view = cx.new(|cx| crate::ui::changelog::ChangelogView::new(&app, cx));
        window.open_dialog(cx, move |dialog, _, _| dialog.title("全栈版本与更新说明").w(px(720.)).child(view.clone()));
    }

    pub(crate) fn open_db_dialog(&mut self, kind: DialogKind, window: &mut Window, cx: &mut Context<Self>) {
        self.picked.clear();
        self.preview = None;
        self.cmd(Command::ListDbnums);
        let app = cx.entity();
        let view = cx.new(|cx| DialogView::new(&app, kind, cx));
        let title = match kind {
            DialogKind::Init => "初始化库",
            DialogKind::Update => "增量更新",
        };
        window.open_dialog(cx, move |dialog, _, _| dialog.title(title).w(px(520.)).child(view.clone()));
    }

    pub(crate) fn write_report(&mut self, tail: &str) {
        if !tail.is_empty() {
            self.report.push(tail.to_string());
        }
        let mut text = String::from("# deploy-dash 自检记录\n\n");
        for line in &self.report {
            text += "- ";
            text += line;
            text += "\n";
        }
        let _ = std::fs::write(self.opts.work_dir.join("selftest-report.md"), text);
    }

    pub(crate) fn note(&mut self, line: impl Into<String>) {
        let line = line.into();
        tracing::info!(target: "selftest", "{line}");
        self.report.push(line);
    }
}

fn empty_slot(driver: Box<dyn StackDriver>) -> ServerSlot {
    ServerSlot {
        driver,
        st: DashState::default(),
        logs: LogStore::default(),
        dbnums: Vec::new(),
        picked: BTreeSet::new(),
        gen_checked: false,
        generating: Vec::new(),
        preview: None,
        rs_users: RsForwardUsersRead::default(),
        rs_users_loaded: false,
        rs_last_state: None,
    }
}

/// 每台服务器一个事件泵：事件带上是哪一台，再交给面板（写法同原来的泵：每 16 ms 左右一批）。
fn pump_server(id: ServerId, rx: async_channel::Receiver<UiEvent>, window: &mut Window, cx: &mut Context<DashApp>) {
    cx.spawn_in(window, async move |this, cx| {
        while let Ok(first) = rx.recv().await {
            cx.background_executor().timer(Duration::from_millis(16)).await;
            let mut batch = vec![first];
            while batch.len() < 20_000 {
                match rx.try_recv() {
                    Ok(ev) => batch.push(ev),
                    Err(_) => break,
                }
            }
            if this.update_in(cx, |app, window, cx| app.on_server_events(id, batch, window, cx)).is_err() {
                break;
            }
        }
    })
    .detach();
}

/// 后台那几台的事件：喂它自己的 DashState（列表和汇总要用）；对话框、通知都是选中那台的事。
fn feed_background(slot: &mut ServerSlot, batch: Vec<UiEvent>, now: Instant) {
    let st = &mut slot.st;
    for ev in batch {
        match ev {
            UiEvent::LogLines(lines) => lines.into_iter().for_each(|l| slot.logs.push(l)),
            UiEvent::Snapshot(s) => st.on_snapshot(*s, now),
            UiEvent::SnapshotFailed { reason } => {
                st.snapshot_failures += 1;
                st.last_failure = Some(reason);
            }
            UiEvent::Metrics(m) => st.on_metrics(*m),
            UiEvent::BackendJobs(j) => st.on_backend_jobs(*j),
            UiEvent::HistorySeed(seed) => st.on_seed(&seed, now),
            UiEvent::JobStarted { id, kind } => {
                st.job = Some(RunningJob { id, kind, started: now, step_started: [None; 4], step_done: [None; 4], restart_stopped: false });
                if kind == JobKind::Doctor {
                    st.doctor_running = true;
                }
            }
            UiEvent::JobFinished { id, kind, .. } => {
                if st.job.as_ref().is_some_and(|j| j.id == id) {
                    st.job = None;
                }
                if matches!(kind, JobKind::Doctor | JobKind::Configure) {
                    st.doctor_running = false;
                }
                if kind == JobKind::Init {
                    slot.generating.clear();
                    slot.picked.clear();
                }
            }
            UiEvent::Doctor(report) => {
                st.doctor_running = false;
                st.doctor = Some(report);
            }
            UiEvent::Dbnums(rows) => slot.dbnums = rows,
            UiEvent::RsForwardUsers(read) => {
                slot.rs_users_loaded = true;
                slot.rs_users = read;
            }
            UiEvent::UpdatePreview(rows) => slot.preview = Some(rows),
            _ => {}
        }
    }
}

fn field_key(field: &str) -> Option<&'static str> {
    match field {
        "project.e3d_root" => Some("root"),
        "project.name" => Some("name"),
        "project.dir" => Some("dir"),
        "project.code" => Some("code"),
        "project.e3d_version" => Some("version"),
        "project.mdb" => Some("mdb"),
        _ => None,
    }
}

impl Render for DashApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Tokens::new(cx);
        let now = Instant::now();
        let width = window.viewport_size().width.as_f32();
        let layout = fleet_state::layout(width, self.fleet.len(), self.panel.list_collapsed);
        let (narrow, wide) = (layout.tier.narrow(), layout.tier.wide());
        let on = self.fleet_handler(cx);
        let hover = self.hover_ui();
        let upper = crate::ui::kpi::TILE_H + 12.0 + crate::ui::services::TABLE_H;
        if self.upper_h == 0.0 {
            self.upper_h = upper + 12.0;
        }

        let main: AnyElement = if self.fleet.is_empty() {
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(self.render_empty_fleet(&t, cx))
                .child(self.render_status_bar(&t, cx))
                .into_any_element()
        } else {
            let data_clock = self.st.snapshot.as_ref().map(|s| crate::ui::format::clock(s.generated_at));
            let fleet_banner = self
                .connection_banner(now, data_clock.as_deref())
                .filter(|_| self.fleet.len() > 1 || self.has_handle(self.current))
                .map(|b| fleet::unreachable_banner(&t, self.current, &b, &on));
            let banner = fleet_banner.or_else(|| self.render_error_banner(&t, now, cx));
            let dim = self.st.stale(now) || self.st.snapshot_failures >= 2 || self.fleet.selected_down(now);
            let skeleton = self.fleet.needs_skeleton() && self.st.snapshot.is_none();
            let table_w = if wide {
                (layout.main_w - 32.0) * 0.70 - 12.0
            } else {
                layout.main_w - 32.0
            };
            let upper_view = v_flex()
                .id("upper")
                .size_full()
                .overflow_y_scroll()
                .gap_3()
                .when(dim, |this| this.opacity(fleet::DIM_OPACITY))
                .when(skeleton, |this| this.child(fleet::first_connect_skeleton(&t)))
                .when(!skeleton, |this| {
                    this.child(self.render_kpis(&t, now, wide, cx)).child(
                        h_flex()
                            .w_full()
                            .gap_3()
                            .items_start()
                            .child(div().flex_1().min_w_0().child(self.render_services(&t, now, table_w, narrow, window, cx)))
                            .when(wide, |this| this.child(div().w(px(layout.main_w * 0.30)).child(self.render_jobs_panel(&t, now, cx)))),
                    )
                });
            let logs = self.render_logs(&t, narrow, cx);
            let weak = cx.entity().downgrade();
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(self.render_header(&t, now, narrow, window, cx))
                .child(self.render_controls(&t, cx))
                .when_some(banner, |this, b| this.child(b))
                .child(
                    div().flex_1().min_h_0().px_4().pt_3().pb_3().child(
                        v_resizable("dash-split")
                            .with_state(&self.split_state)
                            .on_resize(move |state, _, cx| {
                                if let Some(first) = state.read(cx).sizes().first() {
                                    let h = first.as_f32();
                                    let _ = weak.update(cx, |app, _| app.upper_h = h);
                                }
                            })
                            .child(
                                resizable_panel()
                                    .size(px(self.upper_h))
                                    .size_range(px(120.)..px(upper + 120.0))
                                    .child(div().size_full().pb_3().child(upper_view)),
                            )
                            .child(resizable_panel().size_range(px(140.)..Pixels::MAX).child(logs)),
                    ),
                )
                .child(self.render_status_bar(&t, cx))
                .into_any_element()
        };

        v_flex()
            .key_context("DashMain")
            .track_focus(&self.main_focus)
            .size_full()
            .bg(t.page)
            .text_color(t.ink)
            .on_action(cx.listener(|this, _: &FocusLogSearch, window, cx| {
                this.search.update(cx, |s, cx| s.focus(window, cx));
            }))
            .on_action(cx.listener(|this, _: &RefreshDashboard, _, cx| {
                this.fleet.retry(this.current, Instant::now());
                #[cfg(feature = "remote")]
                if let Some(h) = this.handles.get(&this.current) {
                    h.retry_now();
                }
                this.cmd(Command::RefreshNow);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ClearOrClose, window, cx| {
                if window.has_active_dialog(cx) {
                    window.close_dialog(cx);
                } else if this.sheet.is_some() {
                    this.close_sheet(window, cx);
                } else if !this.log_filter.search.is_empty() {
                    this.search.update(cx, |s, cx| s.set_value("", window, cx));
                    this.log_filter.search.clear();
                    this.rebuild_log_view(cx);
                } else if this.log_filter.source != 0 || this.log_filter.min_level.is_some() || this.st.selected.is_some() {
                    this.log_filter.min_level = None;
                    this.set_log_source(0, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &fleet::ToggleServerList, window, cx| this.fleet_action(FleetAction::ToggleList, window, cx)))
            .on_action(cx.listener(|this, _: &fleet::PrevServer, window, cx| this.step_server(-1, window, cx)))
            .on_action(cx.listener(|this, _: &fleet::NextServer, window, cx| this.step_server(1, window, cx)))
            .on_action(cx.listener(|this, _: &fleet::Server1, window, cx| this.select_nth_server(1, window, cx)))
            .on_action(cx.listener(|this, _: &fleet::Server2, window, cx| this.select_nth_server(2, window, cx)))
            .on_action(cx.listener(|this, _: &fleet::Server3, window, cx| this.select_nth_server(3, window, cx)))
            .on_action(cx.listener(|this, _: &fleet::Server4, window, cx| this.select_nth_server(4, window, cx)))
            .on_action(cx.listener(|this, _: &fleet::Server5, window, cx| this.select_nth_server(5, window, cx)))
            .on_action(cx.listener(|this, _: &fleet::Server6, window, cx| this.select_nth_server(6, window, cx)))
            .on_action(cx.listener(|this, _: &fleet::Server7, window, cx| this.select_nth_server(7, window, cx)))
            .on_action(cx.listener(|this, _: &fleet::Server8, window, cx| this.select_nth_server(8, window, cx)))
            .on_action(cx.listener(|this, _: &fleet::Server9, window, cx| this.select_nth_server(9, window, cx)))
            .child(self.render_title_bar(&t, cx))
            .when(layout.summary_bar, |this| this.child(fleet::summary_bar(&t, &self.fleet.bar(now), hover, &on)))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(fleet::server_list(&t, &self.fleet.rows(now), layout.list, hover, Some(&self.list_focus), &on))
                    .child(main),
            )
    }
}

impl DashApp {
    fn render_empty_fleet(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .child(
                Empty::new()
                    .header(
                        EmptyHeader::new()
                            .media(EmptyMedia::new().with_variant(EmptyMediaVariant::Icon).child(Icon::new(IconName::Settings2)))
                            .title(EmptyTitle::new().child("还没有配置服务器"))
                            .description(EmptyDescription::new().child("添加一台远程服务器，或带 --real / --mock 重新打开面板。")),
                    )
                    .content(
                        EmptyContent::new().child(
                            Button::new("empty-add-server")
                                .primary()
                                .icon(IconName::Plus)
                                .label("添加服务器…")
                                .on_click(cx.listener(|this, _, window, cx| this.fleet_action(FleetAction::Add, window, cx))),
                        ),
                    ),
            )
            .border_b_1()
            .border_color(t.line)
            .into_any_element()
    }

    fn render_title_bar(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        // 经代理、还没拿到过快照的那台（连不上、正在连）不知道配没配置，不写「未配置」
        let unknown = if self.fleet.is_empty() || self.has_handle(self.current) { "—" } else { "未配置" };
        let name = self.st.snapshot.as_ref().map(|s| s.name.clone()).unwrap_or_else(|| unknown.into());
        let root = self.root_dir();
        TitleBar::new().child(
            h_flex()
                .w_full()
                .pr_2()
                .gap_2()
                .items_center()
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("AIOS 部署面板"))
                .when(self.fleet.len() > 1 || self.has_handle(self.current), |this| {
                    let name = self.fleet.get(self.current).map(|s| s.name.clone()).unwrap_or_default();
                    this.child(div().text_sm().font_weight(FontWeight::MEDIUM).child(format!("· {name}")))
                })
                .child(
                    div()
                        .id("stack-name")
                        .text_sm()
                        .text_color(t.muted)
                        .child(format!("· {name}"))
                        .when(!root.is_empty() && self.hover_ui(), |this| {
                            let tip = format!("运行目录 {root}");
                            this.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                        }),
                )
                .child(gpui_kit::component::tag::Tag::secondary().outline().child(self.driver.source_label()))
                .child(div().flex_1())
                .child(
                    Button::new("theme")
                        .ghost()
                        .icon(if self.dark { IconName::Sun } else { IconName::Moon })
                        .accessibility_label(if self.dark { "切到浅色" } else { "切到深色" })
                        .when(self.hover_ui(), |b| b.tooltip(if self.dark { "切到浅色" } else { "切到深色" }))
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_theme(window, cx))),
                ),
        )
        .into_any_element()
    }

    fn render_status_bar(&self, t: &Tokens, _cx: &mut Context<Self>) -> AnyElement {
        let snap = self.st.snapshot.as_ref();
        let agent = self
            .fleet
            .get(self.current)
            .and_then(|s| s.conn.agent_version.clone().map(|v| (v, s.conn.rtt_ms)))
            .map(|(v, rtt)| format!(" · 代理 {v}{}", rtt.map(|ms| format!(" · 往返 {ms} ms")).unwrap_or_default()))
            .unwrap_or_default();
        let left = match snap {
            Some(s) => format!(
                "运行目录 {} · stack {} · 面板 {} · 后端 {} · 起停时每 1 秒、平时每 2 秒刷新{agent}",
                s.root, s.stack_version, PANEL_VERSION, s.backend_exe_note
            ),
            None if self.fleet.is_empty() => format!("面板 {PANEL_VERSION} · 没有服务器"),
            None => format!("面板 {PANEL_VERSION} · 正在读取状态{agent}"),
        };
        let dropped = self.dropped.load(Ordering::Relaxed);
        let total_logs = self.logs.kept() + self.panel_logs.kept();
        let right = format!(
            "{} · 面板内存 {:.0} MB · 日志 {} 行{}",
            self.driver.source_label(),
            self.mem_mb,
            crate::ui::format::thousands(total_logs as u64),
            if dropped > 0 { format!("（通道丢弃 {dropped}）") } else { String::new() }
        );
        StatusBar::new()
            .left(div().text_xs().text_color(t.muted).child(left))
            .right(div().text_xs().text_color(t.muted).child(right))
            .into_any_element()
    }
}

#[cfg(feature = "remote")]
fn is_connection_notice(ev: &UiEvent) -> bool {
    match ev {
        UiEvent::Notice { kind: NoticeKind::Info, title, .. } => title.starts_with("已连上 "),
        UiEvent::Notice { kind: NoticeKind::Error, title, .. } => title.starts_with("连不上 ") || title.ends_with(" 拒绝了令牌") || title == "代理版本对不上",
        _ => false,
    }
}

#[cfg(feature = "remote")]
fn bare_reason(reason: String) -> String {
    match reason.strip_prefix("连不上 ").and_then(|r| r.split_once(": ")) {
        Some((who, rest)) if !who.contains(' ') && !rest.is_empty() => rest.to_string(),
        _ => reason,
    }
}

#[cfg(feature = "remote")]
fn reported_of(state: ConnState) -> Reported {
    match state {
        ConnState::Connecting => Reported::Connecting,
        ConnState::Connected { agent_version, rtt_ms, .. } => Reported::Connected { agent_version, rtt_ms: rtt_ms.min(u32::MAX as u64) as u32 },
        ConnState::Unreachable { reason } => Reported::Down(Failure::Unreachable(bare_reason(reason))),
        ConnState::Unauthorized => Reported::Down(Failure::Unauthorized),
        ConnState::Incompatible { agent_version, schema } => Reported::Down(Failure::Incompatible { agent_version, schema }),
    }
}

#[cfg(feature = "remote")]
fn summary_from_proto(s: &deploy_dash_proto::StatusSummary) -> fleet_state::Summary {
    use deploy_dash_proto as proto;
    let mut services = [None; 4];
    for x in &s.services {
        let Some(i) = x.name.index() else { continue };
        let state = match x.state {
            proto::SvcState::Ok => SvcState::Ok,
            proto::SvcState::Stopped => SvcState::Stopped,
            proto::SvcState::Waiting => SvcState::Waiting,
            proto::SvcState::Disabled => SvcState::Disabled,
            proto::SvcState::Bad | proto::SvcState::Unknown => SvcState::Bad,
        };
        let reason = match x.reason_code {
            proto::ReasonCode::NotRunning => ReasonCode::NotRunning,
            proto::ReasonCode::HealthFailed => ReasonCode::HealthFailed,
            proto::ReasonCode::PortTaken => ReasonCode::PortTaken,
            proto::ReasonCode::Unreadable => ReasonCode::Unreadable,
            proto::ReasonCode::WaitingStorageVersion => ReasonCode::WaitingStorageVersion,
            proto::ReasonCode::DbDisconnected => ReasonCode::DbDisconnected,
            proto::ReasonCode::None | proto::ReasonCode::Unknown => ReasonCode::None,
        };
        services[i] = Some(fleet_state::SvcLite { state, reason, pid: None });
    }
    let disk = |role: &str| s.host.as_ref().and_then(|h| h.disks.iter().find(|d| d.role.split(',').any(|r| r.trim() == role)));
    fleet_state::Summary {
        stack_name: s.stack.name.clone(),
        first_run: s.stack.first_run,
        lock_command: (!s.stack.lock_command.is_empty()).then(|| s.stack.lock_command.clone()),
        job: s.job.as_ref().filter(|j| j.state.is_active()).map(|j| fleet_state::JobLite {
            label: j.label.clone(),
            lifecycle: j.kind.is_lifecycle(),
            stopping: matches!(j.kind, proto::JobKindName::Down | proto::JobKindName::Stop),
        }),
        services,
        commit_free_gb: s.host.as_ref().map(|h| h.commit_free_gb),
        disk_drive: disk("root").map(|d| d.drive.clone()).unwrap_or_default(),
        disk_free_gb: disk("root").map(|d| d.free_gb),
        sys_disk_free_gb: disk("system").map(|d| d.free_gb),
        ..Default::default()
    }
}

#[cfg(feature = "remote")]
fn connect_remote(id: ServerId, entry: &ServerEntry, focus: Focus, window: &mut Window, cx: &mut Context<DashApp>) -> (ServerSlot, AgentHandle) {
    let token = Token::new(entry.token.secret().map(|s| s.expose()).unwrap_or_default());
    let password = Token::new(entry.password.secret().map(|s| s.expose()).unwrap_or_default());
    let mut opts = AgentClientOptions::new(entry.name.clone(), entry.address.clone(), entry.port, token)
        .with_credentials(entry.username.clone(), password);
    opts.backoff = fleet_state::backoff;
    let client = AgentClient::new(opts);
    let handle = client.handle();
    handle.set_focus(focus);
    let mut driver: Box<dyn StackDriver> = Box::new(client);
    let (tx, rx) = async_channel::bounded(200_000);
    driver.start(tx);
    pump_server(id, rx, window, cx);
    (empty_slot(driver), handle)
}
