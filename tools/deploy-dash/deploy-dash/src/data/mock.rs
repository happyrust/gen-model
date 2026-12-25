//! 模拟数据层：一个后台线程按脚本推事件，节奏和形状照真实现来——
//! 起服务按 数据库 → 后端 → rs-server → 前端 一步步来；CPU、内存、磁盘在动；四个服务各自在写日志；
//! 后端在跑队列；可以注入故障。不绑定任何端口：显示的端口是启动时从 5390–5490 里挑的、监听表里没人用的。
//! 随机数用固定种子，自检截图可重现（DASHBOARD-DESIGN 3.4）。
use std::borrow::Cow;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

use crate::data::{Command, Fault, Fixture, StackDriver};
use crate::events::{LogLine, LogSource, NoticeKind, UiEvent, guess_level};
use crate::model::*;
use crate::winsys;

pub struct MockOptions {
    pub start: Fixture,
    pub ports: [u16; 4],
    pub root: String,
}

pub struct MockDriver {
    opts: Option<MockOptions>,
    project_name: Option<String>,
    cmd_tx: Option<mpsc::Sender<Command>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MockDriver {
    pub fn new(opts: MockOptions) -> Self {
        Self { opts: Some(opts), project_name: None, cmd_tx: None, thread: None }
    }

    /// 场景自带的那个工程叫什么；不调就是样例工程的名字。一台机器上有几个站点时，各站点用自己的名字。
    #[cfg(feature = "remote")]
    pub fn with_project_name(mut self, name: impl Into<String>) -> Self {
        self.project_name = Some(name.into());
        self
    }

    /// 从 5390 起挑 4 个监听表里没有的端口（deploy-ui 的做法），避开这台机器正在用的端口。
    pub fn pick_ports() -> [u16; 4] {
        let busy = winsys::listening_ports();
        let mut out = [0u16; 4];
        let mut it = (5391..5490).filter(|p| !busy.contains(p));
        for slot in out.iter_mut() {
            *slot = it.next().unwrap_or(5399);
        }
        out
    }
}

impl StackDriver for MockDriver {
    fn start(&mut self, events: async_channel::Sender<UiEvent>) {
        let Some(opts) = self.opts.take() else { return };
        let project_name = self.project_name.take().map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
        let (tx, rx) = mpsc::channel();
        self.cmd_tx = Some(tx);
        self.thread = std::thread::Builder::new()
            .name("mock-stack".into())
            .spawn(move || {
                let mut sim = Sim::new(opts, events);
                sim.project_name = project_name;
                sim.run(rx)
            })
            .ok();
    }

    fn send(&self, cmd: Command) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(cmd);
        }
    }

    fn shutdown(&mut self, _keep_services: bool) {
        drop(self.cmd_tx.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    fn source_label(&self) -> Cow<'static, str> {
        Cow::Borrowed("模拟数据")
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn f(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[(self.next() % items.len() as u64) as usize]
    }
}

#[derive(Clone)]
struct SimSvc {
    state: SvcState,
    reason: ReasonCode,
    pid: u32,
    started_at: Option<SystemTime>,
    /// 进程刚起来、检查还没通过的那段时间
    booting_since: Option<Instant>,
    last_pid: u32,
    last_start: Option<SystemTime>,
}

impl SimSvc {
    fn stopped() -> Self {
        Self { state: SvcState::Stopped, reason: ReasonCode::None, pid: 0, started_at: None, booting_since: None, last_pid: 0, last_start: None }
    }
}

#[derive(Clone, Copy)]
enum Step {
    Start(Svc),
    Stop(Svc),
}

enum Payload {
    None,
    Doctor,
    Configure(ProjectForm),
    Init(Vec<u32>),
    Update(Vec<u32>),
    Preview(Vec<u32>),
    /// 重新初始化房间模型走到第几步（0 起）。
    Rebuild(u8),
}

struct Job {
    id: u64,
    kind: JobKind,
    steps: Vec<Step>,
    ix: usize,
    step_until: Option<Instant>,
    started: Instant,
    payload: Payload,
}

struct Sim {
    tx: async_channel::Sender<UiEvent>,
    rng: Rng,
    root: String,
    ports: [u16; 4],
    configured: bool,
    initialized_dbs: std::collections::HashSet<u32>,
    project: Option<ProjectInfo>,
    /// 场景自带的工程叫什么；`None` = 样例工程的名字。
    project_name: Option<String>,
    svcs: [SimSvc; 4],
    job: Option<Job>,
    next_job: u64,
    disk_free: f64,
    disk_slope_per_min: f64,
    commit_free: f64,
    queue: Vec<QueueRow>,
    queue_phase_at: Instant,
    /// 队列暂停 = 增量同步关。
    paused: bool,
    failures: Vec<FailureRow>,
    requests: u64,
    log_acc: [f64; 4],
    t0: Instant,
    last_tick: Instant,
    last_snapshot: Instant,
    last_metrics: Instant,
    last_jobs: Instant,
    start_fixture: Fixture,
    room_status: String,
    room_phase: String,
    room_rooms: u32,
    room_panels_ready: u32,
    room_panels_total: u32,
    room_edge: bool,
    room_owed: u32,
    room_problems: Vec<String>,
    room_error: String,
    /// 当前阶段的进度（已完成 / 总数）；这一阶段不报数是 0 / 0。
    room_done: u32,
    room_total: u32,
    room_funnel: Option<RoomFunnel>,
    room_rule: Option<RoomRule>,
    /// 最近一次「重新初始化房间模型」的回执；这个场景里还没做过是 `None`。
    room_reinit: Option<RoomReinit>,
    /// 这个场景里第几次触发重新初始化（1 起），结局按它轮（[`RoomOutcome::of_run`]）。
    room_runs: u32,
    /// 重新初始化每一步隔多久（[`mock_room_step`]）。
    room_step: Duration,
    /// 读房间清单时的答复（[`super::mock_rooms`]），跟着上面这些房间状态走。
    room_list: super::mock_rooms::MockRooms,
}

const BOOT: [f64; 4] = [1.6, 3.2, 2.0, 1.4];
const HALT: [f64; 4] = [1.2, 0.9, 0.6, 0.5];
const LOG_RATE: [f64; 4] = [0.35, 2.4, 0.5, 0.6];
const DBNUMS: [(u32, bool, &str, u64); 5] = [
    (7352, true, "/MDS/TEMPLATES/ORI", 147_456),
    (7997, true, "/1RX-ARCHHB", 23_330_816),
    (8000, false, "/1WCC-PIPEBJ", 41_222_144),
    (8012, false, "/SITE-CABLE", 2_097_152),
    (1112, true, "/SITE-STRUCTURE", 9_437_184),
];

// ───────────────────────── 重新初始化房间模型的脚本 ─────────────────────────
//
// 数字和句子照真后端的回执经面板解析之后的样子写（`json.rs` 的 `reinit_*_text`、`model.rs` 的 `room_reinit_*`），
// 和 deploy-agent `mock.rs` 里的那一份一字不差。本文件末尾的单测拿真的解析和措辞来对。

/// 带房间数据的库数、在册房间数、面板块数、候选节点数。
const ROOM_LIBS: u32 = 4;
const ROOM_ROOMS: u32 = 12;
const ROOM_PANELS: u32 = 40;
const ROOM_CANDIDATES: u64 = 96;
const ROOM_CLEAR: &str = "房间关系 1,284 行、面板关系 40 行、面板锚点 40 行、对齐标记 4 个库、缓存文件 9 个";
/// 清理还在做时的清理摘要：盘上的缓存先删完，库内清理还没提交，行数要等提交之后才有。
const ROOM_CLEAR_RUNNING: &str = "盘上的缓存文件删了 9 个，库里的房间数据正在删";
/// 被中断的一趟重启后读回来的清理摘要：库里只记了「清过」。
const ROOM_CLEAR_UNKNOWN: &str = "删掉的行数没记下";
const ROOM_GENERATE: &str = "扫了 4 / 4 个库；候选 96 → 命中 12 → 合规 12；12 间房、40 块面板（重新生成 40、无几何 0、失败 0）";
const ROOM_GENERATE_NONE: &str = "扫了 4 / 4 个库；候选 96 → 命中 0 → 合规 0；0 间房、0 块面板（重新生成 0、无几何 0、失败 0）";
const ROOM_RECOMPUTE: &str = "4 个库：成功 4、失败 0，写入 1,284 条关系";
const ROOM_FAILURE: &str = "重新生成房间模型失败：读取 7997 库的房间数据超时（模拟）";
/// 没做完时该怎么办（同 `model::room_reinit_hint`）。
const ROOM_HINT_FAILED: &str = "房间数据已经清掉、没有补齐。处理好原因后再执行一次「重新初始化房间模型」；后端重启时也会自动补齐。";
const ROOM_HINT_INTERRUPTED: &str = "房间数据已经清掉、没有补齐。后端启动时会自动补齐；没有补上就再执行一次「重新初始化房间模型」。";

/// 重新初始化的四种结局，按这个场景里第几次触发轮着来：点四次，面板上的几种样子都能看到。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RoomOutcome {
    /// 做成：12 间房、40 块面板、重算 4 个库。
    Succeeded,
    /// 清理之后、读房间数据时失败：房间数据缺着，状态落到「未通过」。
    Failed,
    /// 做成了，但名称关键字一个都没命中：0 间房。
    NoRooms,
    /// 重新生成面板时后端被停掉又起来：回执是重启后从库里读回的样子，只记到清理那一笔。
    Interrupted,
}

impl RoomOutcome {
    fn of_run(run: u32) -> Self {
        match run.saturating_sub(1) % 4 {
            0 => Self::Succeeded,
            1 => Self::Failed,
            2 => Self::NoRooms,
            _ => Self::Interrupted,
        }
    }
}

fn mock_room_rule() -> RoomRule {
    RoomRule { room_noun: "FRMW".into(), panel_depth: 2, key_words: vec!["-RM".into()], extract_rule: None, name_rule: Some(r"^[A-Z]\d{3}$".into()), name_rule_text: "房间号须为 1 位大写字母加 3 位数字，如 R972".into() }
}

/// 认定的三个数：命中关键字的、房间号合规的，都是在册的那几间。
fn mock_room_funnel(rooms: u32) -> RoomFunnel {
    RoomFunnel { candidates: ROOM_CANDIDATES, keyword_hits: rooms as u64, compliant: rooms as u64 }
}

/// 重新初始化一步隔多久：环境变量 `DEPLOY_DASH_MOCK_ROOM_STEP_MS`（50 – 60000 毫秒），缺省 400。截图、要看清每个阶段时调大。
fn mock_room_step() -> Duration {
    let ms = std::env::var("DEPLOY_DASH_MOCK_ROOM_STEP_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(400);
    Duration::from_millis(ms.clamp(50, 60_000))
}

/// 任务日志里的一行（同真任务的 `json::RoomSnap::stage_line`）。
fn mock_stage_line(phase: &str, done: u32, total: u32) -> String {
    match phase {
        "source-snapshot" => format!("房间模型：source-snapshot 文件 {done}/{total}，网格 0/0"),
        "panel-generate" => format!("房间模型：panel-generate 面板 {done}/{total}"),
        "mesh-warm" => format!("房间模型：mesh-warm 网格 {done}/{total}"),
        "edge-recompute" => format!("房间模型：edge-recompute {done}/{total}"),
        other => format!("房间模型：{other}"),
    }
}

/// 回执里的用时（同 `model::room_took`）。
fn mock_took(ms: u64) -> String {
    let s = ms / 1000;
    if ms < 1000 {
        "用时不到 1 秒".into()
    } else if s >= 86_400 {
        format!("用时 {} 天 {} 小时", s / 86_400, s % 86_400 / 3600)
    } else if s >= 3600 {
        format!("用时 {} 小时 {} 分", s / 3600, s % 3600 / 60)
    } else if s >= 60 {
        format!("用时 {} 分 {} 秒", s / 60, s % 60)
    } else {
        format!("用时 {s} 秒")
    }
}

/// 任务的最后一句，也是任务结果（同真任务：做成是 `json::RoomSnap::summary_line`，没做成是 `json::reinit_failure_line`）。
fn mock_result_line(r: &RoomReinit) -> String {
    match r.state.as_str() {
        "succeeded" => {
            let mut parts: Vec<String> = Vec::new();
            if let Some(n) = r.rooms {
                parts.push(format!("{n} 间房"));
            }
            if let Some(n) = r.panels {
                parts.push(format!("{n} 块面板"));
            }
            if let Some(n) = r.libraries {
                parts.push(format!("重算 {n} 个库"));
            }
            if let Some(ms) = r.duration_ms {
                parts.push(mock_took(ms));
            }
            format!("重新初始化完成：{}", parts.join("、"))
        }
        "failed" => format!("重新初始化失败：{}。{ROOM_HINT_FAILED}", r.error),
        _ => format!("重新初始化被中断。{ROOM_HINT_INTERRUPTED}"),
    }
}

fn now_iso() -> String {
    crate::ui::format::iso(SystemTime::now())
}

/// 重扫发现、挂着等真实触发的几行（库号, 挂了几分钟）。
const HELD: [(u32, u64); 3] = [(7353, 50), (7354, 50), (8001, 180)];

/// 模拟队列的一行；`source` 用后端的取值（`manual` / `trigger` / `rescan` / `node_generate`）。
fn qrow(dbnum: u32, state: QueueState, intent: &str, phase: &str, since: SystemTime, source: &str) -> QueueRow {
    QueueRow {
        dbnum,
        state,
        intent: intent.into(),
        phase: phase.into(),
        since,
        extra: QueueRowExtra { task_id: format!("db-mock-{dbnum}"), db_type: "DESI".into(), source: source.into(), ..Default::default() },
    }
}

/// 在跑那一行的进度：跟着 `advance_queue` 的三段（每段 18 秒）编，数据条开头停在 0（整块解析完才写库）；
/// 目录依赖在数据写完之后才有总数（Spec 043）。
fn mock_progress(phase: &str, into_phase: Duration, since: SystemTime) -> RowProgress {
    let step = match phase {
        "解析" => 0.0,
        "生成模型" => 1.0,
        _ => 2.0,
    };
    let p = step + (into_phase.as_secs_f64() / 18.0).min(1.0);
    let frac = |from: f64, to: f64| ((p - from) / (to - from)).clamp(0.0, 1.0);
    let (data_total, units_total, dependency_total) = (170_086_u64, 6_772_u64, 1_068_u64);
    let stage = if p < 2.0 {
        "ingest_and_generate"
    } else if p < 2.3 {
        "dependency_write"
    } else if p < 2.6 {
        "drain_lanes"
    } else {
        "verify"
    };
    RowProgress {
        stage: stage.into(),
        started_at: Some(crate::ui::format::iso(since)),
        data_done: Some((data_total as f64 * frac(0.6, 2.0)) as u64),
        data_total: Some(data_total),
        dependency_done: (p >= 2.0).then(|| (dependency_total as f64 * frac(2.0, 2.3)) as u64),
        dependency_total: (p >= 2.0).then_some(dependency_total),
        units_done: Some((units_total as f64 * frac(0.2, 2.4)) as u64),
        units_total: Some(units_total),
        units_failed: None,
    }
}

/// 近 24 小时做完的：失败的照 `failures` 写，再加两条成功的；新的在前。
fn mock_recent(failures: &[FailureRow], now: SystemTime) -> Vec<DoneRow> {
    let ok = |dbnum: u32, intent: &str, range: (i64, i64), mins: u64, ms: u64, note: &str| DoneRow {
        task_id: String::new(),
        dbnum,
        ok: true,
        data_applied: Some(true),
        intent: intent.into(),
        start_sesno: Some(range.0),
        end_sesno: Some(range.1),
        at: Some(now - Duration::from_secs(mins * 60)),
        ms: Some(ms),
        note: note.into(),
    };
    let mut rows: Vec<DoneRow> = failures
        .iter()
        .map(|f| DoneRow { dbnum: f.dbnum, ok: false, intent: "增量".into(), at: Some(f.at), note: f.message.clone(), ..Default::default() })
        .collect();
    rows.push(ok(7352, "增量", (61, 62), 6, 12_600, "新增 1 · 修改 1 · 模型 2 根"));
    rows.push(ok(1112, "初始化", (0, 39), 95, 248_300, "保存 170,086 个元素 · 模型 6,772 根"));
    rows.sort_by(|a, b| b.at.cmp(&a.at));
    rows
}

impl Sim {
    fn new(opts: MockOptions, tx: async_channel::Sender<UiEvent>) -> Self {
        let now = Instant::now();
        Self {
            tx,
            rng: Rng(0x5EED_D45B_0A2D_2026),
            root: opts.root,
            ports: opts.ports,
            configured: false,
            initialized_dbs: Default::default(),
            project: None,
            project_name: None,
            svcs: [SimSvc::stopped(), SimSvc::stopped(), SimSvc::stopped(), SimSvc::stopped()],
            job: None,
            next_job: 1,
            disk_free: 41.3,
            disk_slope_per_min: 0.0,
            commit_free: 18.4,
            queue: Vec::new(),
            queue_phase_at: now,
            paused: false,
            failures: Vec::new(),
            requests: 182_406,
            log_acc: [0.0; 4],
            t0: now,
            last_tick: now,
            last_snapshot: now - Duration::from_secs(10),
            last_metrics: now - Duration::from_secs(10),
            last_jobs: now - Duration::from_secs(10),
            start_fixture: opts.start,
            room_status: "ready".into(),
            room_phase: String::new(),
            room_rooms: 12,
            room_panels_ready: 40,
            room_panels_total: 40,
            room_edge: false,
            room_owed: 0,
            room_problems: Vec::new(),
            room_error: String::new(),
            room_done: 0,
            room_total: 0,
            room_funnel: Some(mock_room_funnel(ROOM_ROOMS)),
            room_rule: Some(mock_room_rule()),
            room_reinit: None,
            room_runs: 0,
            room_step: mock_room_step(),
            room_list: super::mock_rooms::MockRooms::from_env(),
        }
    }

    fn run(mut self, rx: mpsc::Receiver<Command>) {
        self.apply_fixture(self.start_fixture);
        loop {
            match rx.recv_timeout(Duration::from_millis(150)) {
                Ok(cmd) => self.handle(cmd),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if self.tx.is_closed() {
                return;
            }
            let now = Instant::now();
            let dt = (now - self.last_tick).as_secs_f64();
            self.last_tick = now;
            self.advance_job(now);
            self.advance_queue(now);
            self.disk_free = (self.disk_free - self.disk_slope_per_min * dt / 60.0).max(0.5);
            self.emit_service_logs(dt);
            if self.svcs[1].state == SvcState::Ok {
                self.requests += self.rng.range(1, 6) * (dt * 2.0).ceil() as u64;
            }
            let lifecycle = self.job.as_ref().is_some_and(|j| j.kind.is_lifecycle());
            let every = if lifecycle { Duration::from_millis(1000) } else { Duration::from_millis(2000) };
            if now - self.last_snapshot >= every {
                self.push_snapshot();
            }
            if now - self.last_metrics >= Duration::from_millis(2000) {
                self.push_metrics();
            }
            if now - self.last_jobs >= Duration::from_millis(2000) {
                self.push_backend_jobs();
            }
        }
    }

    fn send(&self, ev: UiEvent) {
        let _ = self.tx.try_send(ev);
    }

    fn log(&self, source: LogSource, text: String) {
        let level = guess_level(&text);
        self.send(UiEvent::LogLines(vec![LogLine { time: winsys::local_time_hms().into(), source, level, text: text.into() }]));
    }

    fn notice(&self, kind: NoticeKind, title: &str, message: String) {
        self.send(UiEvent::Notice { kind, title: title.into(), message });
    }

    fn pid_for(&mut self, svc: Svc) -> u32 {
        [11_840, 12_316, 13_092, 13_480][svc.index()] + self.rng.range(1, 400) as u32 * 4
    }

    // ───────────────────────── 命令 ─────────────────────────

    fn handle(&mut self, cmd: Command) {
        match cmd {
            Command::RefreshNow => self.push_snapshot(),
            Command::Fixture(f) => self.apply_fixture(f),
            Command::InjectFault(f) => self.inject(f),
            Command::MarkDbnumsInitialized(dbs) => self.initialized_dbs.extend(dbs),
            Command::ListDbnums => {
                let rows = DBNUMS
                    .iter()
                    .map(|&(dbnum, initialized, name, file_size)| (dbnum, initialized || self.initialized_dbs.contains(&dbnum), name, file_size))
                    .map(|(dbnum, initialized, name, file_size)| DbnumRow {
                        dbnum,
                        initialized,
                        db_type: "DESI".into(),
                        name: name.into(),
                        file_size,
                        model_verdict: None,
                        pieces: initialized.then_some(48),
                    })
                    .collect();
                self.send(UiEvent::Dbnums(rows));
            }
            Command::ListRooms => {
                let now = super::mock_rooms::Now {
                    backend_running: self.svcs[1].state == SvcState::Ok,
                    status: &self.room_status,
                    error: &self.room_error,
                    rooms: self.room_rooms,
                    runs: self.room_runs,
                };
                let read = self.room_list.read(now);
                self.send(UiEvent::Rooms(Box::new(read)));
            }
            Command::ListRsForwardUsers => {
                let rs = &self.svcs[Svc::RsServer.index()];
                if rs.state != SvcState::Ok {
                    self.send(UiEvent::RsForwardUsers(RsForwardUsersRead::unavailable("error", "rs-server 还没起好")));
                } else {
                    self.send(UiEvent::RsForwardUsers(RsForwardUsersRead::ok(
                        "puhua",
                        vec![
                            RsForwardUser { code: "KANGWP".into(), name: "康文平".into(), forward_key: "87825147060BDAA6E940623D3EDFA2ED".into() },
                            RsForwardUser { code: "ZHANGSAN".into(), name: "张三".into(), forward_key: "1B8D6A548E24B89B5E2E2B92602F2D3A".into() },
                            RsForwardUser { code: "LISI".into(), name: "李四".into(), forward_key: "7C92796809823C7F8E8A707C0D6B8E90".into() },
                        ],
                        "",
                    )));
                }
            }
            Command::SetIncrements(on) => {
                self.paused = !on;
                self.log(LogSource::Job, format!("增量同步{}（模拟）", if on { "开：队列恢复出队" } else { "关：队列暂停出队" }));
                self.push_snapshot();
                self.push_backend_jobs();
            }
            // 模拟数据没有服务守护：快照里不带，界面上不出开关和恢复
            Command::SetWatchdog(_) | Command::ResumeWatchdog(_) => {}
            other => {
                if self.job.is_some() {
                    self.notice(NoticeKind::Warning, "另一个任务在跑", "等它结束再操作。".into());
                    return;
                }
                self.begin(other);
            }
        }
    }

    fn begin(&mut self, cmd: Command) {
        let id = self.next_job;
        self.next_job += 1;
        let now = Instant::now();
        let (kind, steps, payload) = match cmd {
            Command::Up | Command::UpLowMemoryOnce => {
                let steps: Vec<Step> = Svc::ALL.iter().filter(|s| self.svcs[s.index()].state != SvcState::Ok).map(|&s| Step::Start(s)).collect();
                (JobKind::Up, steps, Payload::None)
            }
            Command::Down { force } => {
                if !force && self.backend_busy() {
                    let reasons = self.busy_reasons();
                    self.log(LogSource::Job, format!("down：后端正在忙（{}），什么都没停；要停加 -Force", reasons.join("；")));
                    self.send(UiEvent::JobStarted { id, kind: JobKind::Down });
                    self.send(UiEvent::JobFinished { id, kind: JobKind::Down, exit_code: 6, message: "后端正在忙，什么都没停".into() });
                    self.send(UiEvent::DownBusy { reasons });
                    return;
                }
                let steps = Svc::ALL.iter().rev().filter(|s| self.svcs[s.index()].pid != 0).map(|&s| Step::Stop(s)).collect();
                (JobKind::Down, steps, Payload::None)
            }
            Command::StartService(svc) | Command::RecoverService(svc, _) => {
                let mut steps: Vec<Step> = svc.dependencies().iter().filter(|d| self.svcs[d.index()].state != SvcState::Ok).map(|&d| Step::Start(d)).collect();
                steps.push(Step::Start(svc));
                (JobKind::Start(svc), steps, Payload::None)
            }
            Command::StopService { svc, force } => {
                if !force && matches!(svc, Svc::Backend | Svc::Database) && self.backend_busy() {
                    let reasons = self.busy_reasons();
                    self.send(UiEvent::JobStarted { id, kind: JobKind::Stop(svc) });
                    self.send(UiEvent::JobFinished { id, kind: JobKind::Stop(svc), exit_code: 6, message: "后端正在忙，什么都没停".into() });
                    self.send(UiEvent::DownBusy { reasons });
                    return;
                }
                let mut steps: Vec<Step> = svc.dependents().iter().filter(|d| self.svcs[d.index()].pid != 0).map(|&d| Step::Stop(d)).collect();
                steps.push(Step::Stop(svc));
                (JobKind::Stop(svc), steps, Payload::None)
            }
            Command::RestartService(svc) => {
                let mut steps = Vec::new();
                if self.svcs[svc.index()].pid != 0 {
                    steps.push(Step::Stop(svc));
                }
                steps.push(Step::Start(svc));
                (JobKind::Restart(svc), steps, Payload::None)
            }
            Command::Doctor => (JobKind::Doctor, Vec::new(), Payload::Doctor),
            Command::Configure(form) => (JobKind::Configure, Vec::new(), Payload::Configure(form)),
            Command::Init { dbnums, allow_degraded_rooms } => {
                if let Some(msg) = room_init_block(&self.room_status, self.room_busy(), allow_degraded_rooms) {
                    self.send(UiEvent::JobStarted { id, kind: JobKind::Init });
                    self.send(UiEvent::JobFinished { id, kind: JobKind::Init, exit_code: 1, message: msg.into() });
                    return;
                }
                (JobKind::Init, Vec::new(), Payload::Init(dbnums))
            }
            Command::RebuildRooms => {
                self.room_begin();
                (JobKind::RebuildRooms, Vec::new(), Payload::Rebuild(0))
            }
            Command::ReinitMeta { dbnums } => {
                let what = match &dbnums {
                    Some(d) => format!("库 {}", d.iter().map(u32::to_string).collect::<Vec<_>>().join("、")),
                    None => "全部必备数据库".to_string(),
                };
                let message = format!("已排进数据队列：{what}按整库重建重新解析（模拟）");
                self.send(UiEvent::JobStarted { id, kind: JobKind::ReinitMeta });
                self.log(LogSource::Job, message.clone());
                self.send(UiEvent::JobFinished { id, kind: JobKind::ReinitMeta, exit_code: 0, message });
                return;
            }
            Command::PreviewUpdate(dbs) => (JobKind::Update, Vec::new(), Payload::Preview(dbs)),
            Command::IncrementalUpdate(dbs) => (JobKind::Update, Vec::new(), Payload::Update(dbs)),
            _ => return,
        };
        let step_until = match payload {
            Payload::None => None,
            Payload::Doctor => Some(now + Duration::from_millis(1600)),
            Payload::Configure(_) => Some(now + Duration::from_millis(700)),
            Payload::Init(_) | Payload::Update(_) | Payload::Preview(_) => Some(now + Duration::from_millis(600)),
            Payload::Rebuild(_) => Some(now + self.room_step),
        };
        let label = kind.label();
        self.send(UiEvent::JobStarted { id, kind });
        if matches!(payload, Payload::Rebuild(_)) {
            self.log(LogSource::Job, mock_stage_line("clear", 0, 0));
        }
        if kind.is_lifecycle() {
            let word = if kind.is_stopping() { "down" } else { "up" };
            self.log(LogSource::Job, format!("{word}：开始「{label}」（进程 {}，模拟）", std::process::id()));
        }
        self.job = Some(Job { id, kind, steps, ix: 0, step_until, started: now, payload });
        self.advance_job(now);
    }

    fn advance_job(&mut self, now: Instant) {
        let Some(mut job) = self.job.take() else { return };
        if job.kind.is_lifecycle() {
            loop {
                if let Some(until) = job.step_until {
                    if now < until {
                        break;
                    }
                    if let Some(step) = job.steps.get(job.ix).copied() {
                        self.finish_step(step, job.started);
                    }
                    job.ix += 1;
                    job.step_until = None;
                }
                let Some(step) = job.steps.get(job.ix).copied() else {
                    let secs = (now - job.started).as_secs_f64();
                    let word = if job.kind.is_stopping() { "down" } else { "up" };
                    let msg = format!("{}完成，用时 {secs:.1} 秒", job.kind.label());
                    self.log(LogSource::Job, format!("{word}：{msg}"));
                    self.send(UiEvent::JobFinished { id: job.id, kind: job.kind, exit_code: 0, message: msg });
                    self.push_snapshot();
                    return;
                };
                let dur = self.begin_step(step);
                job.step_until = Some(now + Duration::from_secs_f64(dur));
                self.push_snapshot();
            }
            self.job = Some(job);
            return;
        }
        if job.step_until.is_some_and(|u| now < u) {
            self.job = Some(job);
            return;
        }
        match std::mem::replace(&mut job.payload, Payload::None) {
            Payload::Doctor => {
                let report = self.doctor_report();
                let code = if report.can_start { 0 } else { 4 };
                self.send(UiEvent::Doctor(report));
                self.send(UiEvent::JobFinished { id: job.id, kind: job.kind, exit_code: code, message: String::new() });
            }
            Payload::Configure(form) => {
                self.configured = true;
                self.project = Some(ProjectInfo {
                    e3d_root: form.e3d_root,
                    name: form.name,
                    dir: form.dir,
                    code: form.code,
                    mdb: if form.mdb.trim().is_empty() { "ALL".into() } else { form.mdb },
                    e3d_version: form.e3d_version,
                });
                self.log(LogSource::Job, "configure：已写入 stack.toml（备份 stack.toml.bak-20261112-1532），模拟".into());
                self.send(UiEvent::JobFinished { id: job.id, kind: job.kind, exit_code: 0, message: "配置已保存".into() });
                self.push_snapshot();
            }
            Payload::Init(dbs) => {
                let now_sys = SystemTime::now();
                for (k, db) in dbs.iter().enumerate() {
                    let state = if k == 0 && !self.queue.iter().any(|r| r.state == QueueState::Running) { QueueState::Running } else { QueueState::Queued };
                    self.queue.push(qrow(*db, state, "初始化", "解析", now_sys, "manual"));
                }
                let list = dbs.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("、");
                self.log(LogSource::Job, format!("init：已请求初始化库 {list}"));
                self.notice(NoticeKind::Success, "已提交初始化", format!("库 {list}"));
                self.send(UiEvent::JobFinished { id: job.id, kind: job.kind, exit_code: 0, message: String::new() });
            }
            Payload::Preview(dbs) => {
                let rows = dbs.iter().map(|&d| (d, if d == 7997 { 12 } else if d == 1112 { 3 } else { 0 })).collect();
                self.send(UiEvent::UpdatePreview(rows));
                self.send(UiEvent::JobFinished { id: job.id, kind: job.kind, exit_code: 0, message: String::new() });
            }
            Payload::Update(dbs) => {
                let now_sys = SystemTime::now();
                for db in &dbs {
                    self.queue.push(qrow(*db, QueueState::Queued, "增量", "排队", now_sys, "trigger"));
                }
                let list = dbs.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("、");
                self.notice(NoticeKind::Success, "已提交增量更新", format!("库 {list}"));
                self.send(UiEvent::JobFinished { id: job.id, kind: job.kind, exit_code: 0, message: String::new() });
            }
            Payload::Rebuild(step) => {
                if let Some(next) = self.rebuild_tick(step, now.saturating_duration_since(job.started)) {
                    job.payload = Payload::Rebuild(next);
                    job.step_until = Some(now + self.room_step);
                    self.push_snapshot();
                    self.job = Some(job);
                } else {
                    let (exit_code, message) = self.room_result();
                    self.log(LogSource::Job, message.clone());
                    self.send(UiEvent::JobFinished { id: job.id, kind: job.kind, exit_code, message });
                    self.push_snapshot();
                }
            }
            Payload::None => {}
        }
    }

    /// 同 `BackendHealth::room_busy`：模型在装载、逐库重算在飞，或一趟重新初始化还没收尾。
    fn room_busy(&self) -> bool {
        self.room_status == "loading" || self.room_edge || self.room_reinit.as_ref().is_some_and(RoomReinit::in_progress)
    }

    /// 触发重新初始化：回执开张，进「清理旧数据」。清理提交之前，原来的房间数照旧显示（真后端也是这样）。
    fn room_begin(&mut self) {
        self.room_runs += 1;
        self.room_status = "loading".into();
        self.room_phase = "clear".into();
        self.room_done = 0;
        self.room_total = 0;
        self.room_edge = false;
        self.room_owed = 0;
        self.room_problems.clear();
        self.room_error.clear();
        self.room_reinit = Some(RoomReinit { state: "running".into(), stage: "clear".into(), started_at: now_iso(), clear: ROOM_CLEAR_RUNNING.into(), ..Default::default() });
    }

    /// 重新初始化走一步（`step` 从 0 起，每步隔 `room_step`）。返回下一步的序号；这一趟收尾了（做成、失败、被中断）返回 `None`。
    /// 阶段顺序同真后端：清理 → 读取房间数据 → 重新生成面板 → 预热网格 → 模型就绪、逐库重算在飞 → 完成。
    fn rebuild_tick(&mut self, step: u8, elapsed: Duration) -> Option<u8> {
        let outcome = RoomOutcome::of_run(self.room_runs);
        match (step, outcome) {
            (0, _) => {
                // 清理提交：从这一步起库里的房间数据是空的，直到重新生成出来
                self.room_rooms = 0;
                self.room_panels_ready = 0;
                self.room_panels_total = 0;
                self.room_funnel = None;
                if let Some(r) = self.room_reinit.as_mut() {
                    r.cleared = true;
                    r.clear = ROOM_CLEAR.into();
                }
                self.room_stage("source-snapshot", 2, ROOM_LIBS);
            }
            (1, RoomOutcome::Failed) => {
                self.room_finish(outcome, elapsed);
                return None;
            }
            (1, _) => self.room_stage("source-snapshot", ROOM_LIBS, ROOM_LIBS),
            (2, RoomOutcome::NoRooms) => {
                self.room_funnel = Some(mock_room_funnel(0));
                self.room_stage("panel-generate", 0, 0);
            }
            (2, _) => {
                self.room_rooms = ROOM_ROOMS;
                self.room_panels_total = ROOM_PANELS;
                self.room_funnel = Some(mock_room_funnel(ROOM_ROOMS));
                self.room_stage("panel-generate", 14, ROOM_PANELS);
            }
            (3, RoomOutcome::NoRooms | RoomOutcome::Interrupted) => {
                self.room_finish(outcome, elapsed);
                return None;
            }
            (3, _) => self.room_stage("panel-generate", ROOM_PANELS, ROOM_PANELS),
            (4, _) => {
                self.room_panels_ready = ROOM_PANELS / 2;
                self.room_stage("mesh-warm", ROOM_PANELS / 2, ROOM_PANELS);
            }
            (5, _) => {
                self.room_panels_ready = ROOM_PANELS;
                self.room_stage("mesh-warm", ROOM_PANELS, ROOM_PANELS);
            }
            (6, _) => {
                // 模型先就绪、逐库重算还在飞：状态写的是 ready，界面仍要按「初始化中」显示、挡住生成模型
                self.room_status = "ready".into();
                self.room_edge = true;
                if let Some(r) = self.room_reinit.as_mut() {
                    r.generate = ROOM_GENERATE.into();
                    r.rooms = Some(ROOM_ROOMS);
                    r.panels = Some(ROOM_PANELS);
                }
                self.room_stage("edge-recompute", 1, ROOM_LIBS);
            }
            (7, _) => self.room_stage("edge-recompute", ROOM_LIBS - 1, ROOM_LIBS),
            _ => {
                self.room_finish(outcome, elapsed);
                return None;
            }
        }
        Some(step + 1)
    }

    /// 进到（或推进）一个阶段：健康摘要里的阶段和进度、回执里的阶段、任务日志的一行。
    fn room_stage(&mut self, phase: &str, done: u32, total: u32) {
        self.room_phase = phase.into();
        self.room_done = done;
        self.room_total = total;
        if let Some(r) = self.room_reinit.as_mut() {
            r.stage = phase.into();
        }
        self.log(LogSource::Job, mock_stage_line(phase, done, total));
    }

    /// 这一趟收尾：回执记下结局，健康摘要落到收尾之后的样子。
    fn room_finish(&mut self, outcome: RoomOutcome, elapsed: Duration) {
        self.room_phase.clear();
        self.room_done = 0;
        self.room_total = 0;
        self.room_edge = false;
        let mut r = self.room_reinit.take().unwrap_or_default();
        r.finished_at = now_iso();
        r.duration_ms = Some(elapsed.as_millis() as u64);
        match outcome {
            RoomOutcome::Succeeded => {
                self.room_status = "ready".into();
                r.state = "succeeded".into();
                r.stage = "done".into();
                r.recompute = ROOM_RECOMPUTE.into();
                r.libraries = Some(ROOM_LIBS);
            }
            RoomOutcome::NoRooms => {
                self.room_status = "ready".into();
                r.state = "succeeded".into();
                r.stage = "done".into();
                r.generate = ROOM_GENERATE_NONE.into();
                r.rooms = Some(0);
                r.panels = Some(0);
            }
            RoomOutcome::Failed => {
                // 停在「读取房间数据」：清过了、没有重新生成出来
                self.room_status = "blocked".into();
                self.room_error = ROOM_FAILURE.into();
                r.state = "failed".into();
                r.error = ROOM_FAILURE.into();
            }
            RoomOutcome::Interrupted => {
                // 后端中途被停掉又起来：模型装回来了；回执是从库里读回的，只记到清理那一笔，没有结束时刻和用时，
                // 删掉的行数也没记下。「启动时补齐」这里不演，回执就停在被中断
                self.room_status = "ready".into();
                self.room_panels_ready = ROOM_PANELS;
                r = RoomReinit {
                    state: "interrupted".into(),
                    stage: "clear".into(),
                    started_at: std::mem::take(&mut r.started_at),
                    cleared: true,
                    clear: ROOM_CLEAR_UNKNOWN.into(),
                    ..Default::default()
                };
            }
        }
        self.room_reinit = Some(r);
    }

    /// 任务的退出码和最后一句：按回执判，同真任务。
    fn room_result(&self) -> (i32, String) {
        match self.room_reinit.as_ref() {
            Some(r) => (if r.state == "succeeded" { 0 } else { 1 }, mock_result_line(r)),
            None => (1, "重新初始化被中断".into()),
        }
    }

    fn reset_room(&mut self) {
        self.room_status = "ready".into();
        self.room_phase.clear();
        self.room_rooms = ROOM_ROOMS;
        self.room_panels_ready = ROOM_PANELS;
        self.room_panels_total = ROOM_PANELS;
        self.room_edge = false;
        self.room_owed = 0;
        self.room_problems.clear();
        self.room_error.clear();
        self.room_done = 0;
        self.room_total = 0;
        self.room_funnel = Some(mock_room_funnel(ROOM_ROOMS));
        self.room_rule = Some(mock_room_rule());
        self.room_reinit = None;
        self.room_runs = 0;
    }

    fn apply_room(&self, h: &mut BackendHealth) {
        h.room_status = self.room_status.clone();
        h.room_phase = self.room_phase.clone();
        h.room_rooms = self.room_rooms;
        h.room_panels_ready = self.room_panels_ready;
        h.room_panels_total = self.room_panels_total;
        h.room_edge_recompute_in_flight = self.room_edge;
        h.room_owed_dbnums = self.room_owed;
        h.room_problems = self.room_problems.clone();
        h.room_error = self.room_error.clone();
        h.room_progress_done = self.room_done;
        h.room_progress_total = self.room_total;
        h.room_funnel = self.room_funnel;
        h.room_rule = self.room_rule.clone();
        h.room_reinit = self.room_reinit.clone();
        // 模型就绪才有代号；网页靠它变没变来判断手上的清单是不是旧的
        h.room_generation = if self.room_status == "ready" { super::mock_rooms::generation(self.room_runs) } else { String::new() };
    }

    fn begin_step(&mut self, step: Step) -> f64 {
        match step {
            Step::Start(svc) => {
                let i = svc.index();
                let pid = self.pid_for(svc);
                let port = self.ports[i];
                self.svcs[i] = SimSvc {
                    state: SvcState::Bad,
                    reason: ReasonCode::HealthFailed,
                    pid,
                    started_at: Some(SystemTime::now()),
                    booting_since: Some(Instant::now()),
                    last_pid: pid,
                    last_start: Some(SystemTime::now()),
                };
                self.log(LogSource::Job, format!("up：起 {}（端口 {port}）…", svc.title()));
                let boot: &[&str] = match svc {
                    Svc::Database => &["SurrealDB 2.1.4 启动，数据目录 data\\surreal", "开始监听本机端口"],
                    Svc::Backend => &["aios-database 0.1.44 启动（serve）", "已连上数据库", "MDB 闭包：主项目已定位"],
                    Svc::RsServer => &["rs-server 0.3.2 启动", "后端健康、库版本一致，开始服务"],
                    Svc::Frontend => &["nginx 1.26.2 启动，工作进程 4 个"],
                };
                for line in boot {
                    self.log(LogSource::Svc(svc), (*line).to_string());
                }
                BOOT[i]
            }
            Step::Stop(svc) => {
                let i = svc.index();
                self.log(LogSource::Job, format!("down：停 {}（进程 {}）…", svc.title(), self.svcs[i].pid));
                self.log(LogSource::Svc(svc), "收到退出请求，正在关闭".into());
                HALT[i]
            }
        }
    }

    fn finish_step(&mut self, step: Step, job_started: Instant) {
        match step {
            Step::Start(svc) => {
                let i = svc.index();
                self.svcs[i].state = SvcState::Ok;
                self.svcs[i].reason = ReasonCode::None;
                self.svcs[i].booting_since = None;
                self.log(LogSource::Job, format!("up：{} 起好了（距开始 {:.1} 秒）", svc.title(), job_started.elapsed().as_secs_f64()));
                if svc == Svc::Backend {
                    self.log(LogSource::Svc(svc), format!("HTTP 服务已就绪，端口 {}", self.ports[i]));
                }
            }
            Step::Stop(svc) => {
                let i = svc.index();
                let s = &mut self.svcs[i];
                s.state = SvcState::Stopped;
                s.reason = ReasonCode::None;
                s.pid = 0;
                s.started_at = None;
                s.booting_since = None;
                self.log(LogSource::Job, format!("down：{} 已停止", svc.title()));
                if svc == Svc::Backend {
                    self.queue.clear();
                }
            }
        }
    }

    fn backend_busy(&self) -> bool {
        self.svcs[1].state == SvcState::Ok && self.queue.iter().any(|r| r.state == QueueState::Running)
    }

    fn busy_reasons(&self) -> Vec<String> {
        self.queue
            .iter()
            .filter(|r| r.state == QueueState::Running)
            .map(|r| format!("库 {} {}（{}）", r.dbnum, r.intent, r.phase))
            .collect()
    }

    fn doctor_report(&self) -> DoctorReport {
        let mut problems = Vec::new();
        let p = self.project.clone().unwrap_or_default();
        if p.e3d_root.trim().is_empty() {
            problems.push(DoctorProblem {
                what: "E3D 工程根目录不在".into(),
                checked: "配置 [project] e3d_root 指的目录在不在".into(),
                result: "没有填".into(),
                next: "填 E3D 工程根目录：它下面是各个项目的文件夹".into(),
                field: "project.e3d_root".into(),
            });
        } else if p.name.trim().is_empty() {
            problems.push(DoctorProblem {
                what: "工程根目录下没有这个项目".into(),
                checked: "配置 [project] name 在工程根目录下有没有同名文件夹".into(),
                result: "项目名没有填".into(),
                next: "核对 [project] name 和 e3d_root".into(),
                field: "project.name".into(),
            });
        }
        DoctorReport {
            can_start: problems.is_empty(),
            problems,
            notes: vec![
                "数据库程序：SurrealDB 2.1.4".into(),
                "后端程序：aios-database 0.1.44".into(),
                format!("可提交内存余量 {:.1} GB", self.commit_free),
                format!("D 盘剩余 {:.1} GB", self.disk_free),
            ],
        }
    }

    // ───────────────────────── 故障与固定场景 ─────────────────────────

    fn inject(&mut self, fault: Fault) {
        match fault {
            Fault::RsServerExit => {
                if self.svcs[2].pid == 0 {
                    return;
                }
                self.log(LogSource::Svc(Svc::RsServer), "ERROR 连接数据库失败：连接被拒绝".into());
                self.log(LogSource::Svc(Svc::RsServer), "ERROR 进程异常退出（退出码 1）".into());
                let s = &mut self.svcs[2];
                s.state = SvcState::Bad;
                s.reason = ReasonCode::NotRunning;
                s.pid = 0;
                s.started_at = None;
                self.push_snapshot();
            }
            Fault::FieldIncident => {
                self.set_running_for(Duration::from_secs(2 * 3600 + 14 * 60));
                let s = &mut self.svcs[2];
                s.state = SvcState::Bad;
                s.reason = ReasonCode::NotRunning;
                s.pid = 0;
                s.started_at = None;
                self.disk_free = 12.0;
                self.disk_slope_per_min = 0.2;
                let now = SystemTime::now();
                self.failures = vec![
                    // 不带 id 的一行：老后端那样按原因定位的路也要走得到
                    FailureRow { at: now - Duration::from_secs(12 * 60), dbnum: 7997, message: "模型生成失败：根 23736/1 网格为空".into(), id: None },
                    FailureRow { at: now - Duration::from_secs(40 * 60), dbnum: 8000, message: "解析失败：元件 0042 的属性表读不到".into(), id: Some("bf-mock-8000-1".into()) },
                ];
                self.queue = vec![
                    qrow(7997, QueueState::Running, "增量", "生成模型", now - Duration::from_secs(95), "trigger"),
                    qrow(8000, QueueState::Queued, "初始化", "排队", now - Duration::from_secs(60), "manual"),
                    qrow(7352, QueueState::Queued, "增量", "排队", now - Duration::from_secs(30), "rescan"),
                ];
                self.queue_phase_at = Instant::now();
                let seed = self.seed(true);
                self.send(UiEvent::HistorySeed(Box::new(seed)));
                self.log(LogSource::Svc(Svc::RsServer), "ERROR 连接数据库失败：连接被拒绝".into());
                self.log(LogSource::Svc(Svc::RsServer), "ERROR 进程异常退出（退出码 1）".into());
                self.log(LogSource::Svc(Svc::Backend), "WARN 库 8000 批次失败，已退避：解析失败".into());
                self.push_snapshot();
                self.push_metrics();
                self.push_backend_jobs();
            }
        }
    }

    fn set_running_for(&mut self, uptime: Duration) {
        self.configured = true;
        if self.project.is_none() {
            self.project = Some(ProjectInfo {
                e3d_root: "D:\\AVEVA\\Projects\\E3D3.1".into(),
                name: self.project_name.clone().unwrap_or_else(|| "AvevaMarineSample".into()),
                dir: String::new(),
                code: "1516".into(),
                mdb: "ALL".into(),
                e3d_version: "e3d31".into(),
            });
        }
        let start = SystemTime::now() - uptime;
        for svc in Svc::ALL {
            let pid = self.pid_for(svc);
            self.svcs[svc.index()] = SimSvc {
                state: SvcState::Ok,
                reason: ReasonCode::None,
                pid,
                started_at: Some(start + Duration::from_secs(svc.index() as u64 * 3)),
                booting_since: None,
                last_pid: pid,
                last_start: Some(start),
            };
        }
    }

    fn apply_fixture(&mut self, f: Fixture) {
        self.job = None;
        self.reset_room();
        self.paused = false;
        self.failures.clear();
        self.queue.clear();
        self.disk_slope_per_min = 0.0;
        self.disk_free = 41.3;
        self.commit_free = 18.4;
        match f {
            Fixture::Unconfigured => {
                self.configured = false;
                self.project = None;
                self.svcs = [SimSvc::stopped(), SimSvc::stopped(), SimSvc::stopped(), SimSvc::stopped()];
                self.send(UiEvent::HistorySeed(Box::new(HistorySeed::empty())));
            }
            Fixture::Stopped => {
                self.set_running_for(Duration::ZERO);
                self.svcs = [SimSvc::stopped(), SimSvc::stopped(), SimSvc::stopped(), SimSvc::stopped()];
                self.send(UiEvent::HistorySeed(Box::new(HistorySeed::empty())));
            }
            Fixture::RunningHealthy => {
                self.set_running_for(Duration::from_secs(2 * 3600 + 14 * 60));
                let now = SystemTime::now();
                let mut row = qrow(7997, QueueState::Running, "增量", "解析", now - Duration::from_secs(20), "node_generate");
                row.extra.origin_refno = "24381/535".into();
                row.extra.prerequisites = Some(PrereqProgress { total: 5, done: 5, failed: 0, running_dbnum: None });
                (row.extra.start_sesno, row.extra.end_sesno) = (Some(447), Some(448));
                self.queue = vec![row];
                self.queue_phase_at = Instant::now();
                let seed = self.seed(false);
                self.send(UiEvent::HistorySeed(Box::new(seed)));
            }
        }
        self.push_snapshot();
        self.push_metrics();
        self.push_backend_jobs();
    }

    /// 过去 15 分钟的历史，每 5 秒一点（180 点）。`incident` 为真时 rs-server 最后 90 秒不在、磁盘从 15.0 掉到 12.0。
    fn seed(&mut self, incident: bool) -> HistorySeed {
        let n = 180usize;
        let mut states: [Vec<(Duration, SvcState)>; 4] = Default::default();
        let mut cpu: [Vec<Option<f64>>; 4] = Default::default();
        let mut mem: [Vec<Option<f64>>; 4] = Default::default();
        let mut disk = Vec::with_capacity(n);
        let mut commit = Vec::with_capacity(n);
        let mut queue = Vec::with_capacity(n);
        for k in 0..n {
            let ago = Duration::from_secs(((n - 1 - k) * 5) as u64);
            let t = self.t0.elapsed().as_secs_f64() - ago.as_secs_f64();
            for svc in Svc::ALL {
                let i = svc.index();
                let dead = incident && svc == Svc::RsServer && ago < Duration::from_secs(90);
                states[i].push((ago, if dead { SvcState::Bad } else { SvcState::Ok }));
                if dead {
                    cpu[i].push(None);
                    mem[i].push(None);
                } else {
                    let (c, m) = self.proc_values(svc, t);
                    cpu[i].push(Some(c));
                    mem[i].push(Some(m));
                }
            }
            disk.push(if incident { 15.0 - 3.0 * k as f64 / (n - 1) as f64 } else { 41.3 + 0.05 * ((k as f64) / 9.0).sin() });
            commit.push(18.4 + 0.35 * ((k as f64) / 13.0).sin() + 0.1 * self.rng.f());
            queue.push(if incident { 3.0 + if k % 40 < 20 { 0.0 } else { 1.0 } } else { if k % 30 < 12 { 1.0 } else { 0.0 } });
        }
        HistorySeed { states, cpu, mem, disk, commit, queue }
    }

    // ───────────────────────── 周期推送 ─────────────────────────

    fn advance_queue(&mut self, now: Instant) {
        if self.svcs[1].state != SvcState::Ok || self.paused {
            return;
        }
        if now - self.queue_phase_at < Duration::from_secs(18) {
            return;
        }
        self.queue_phase_at = now;
        if let Some(pos) = self.queue.iter().position(|r| r.state == QueueState::Running) {
            let row = &mut self.queue[pos];
            row.phase = match row.phase.as_str() {
                "解析" => "生成模型".into(),
                "生成模型" => "写库".into(),
                _ => String::new(),
            };
            if row.phase.is_empty() {
                let done = self.queue.remove(pos);
                self.log(LogSource::Svc(Svc::Backend), format!("队列：库 {} {}完成", done.dbnum, done.intent));
            }
        }
        if !self.queue.iter().any(|r| r.state == QueueState::Running) {
            if let Some(next) = self.queue.iter_mut().find(|r| r.state == QueueState::Queued) {
                next.state = QueueState::Running;
                next.phase = "解析".into();
                next.since = SystemTime::now();
            }
        }
    }

    fn proc_values(&mut self, svc: Svc, t: f64) -> (f64, f64) {
        // 两个周期不成比例的起伏 + 一点噪声：看起来像真的负载，又不至于一团乱麻
        let noise = self.rng.f() - 0.5;
        let wave = |a: f64, p1: f64, b: f64, p2: f64| a * (t / p1).sin() + b * (t / p2 + 1.3).sin();
        match svc {
            Svc::Database => ((1.6 + wave(0.7, 131.0, 0.3, 29.0) + 0.35 * noise).max(0.1), 0.42 + 0.02 * (t / 170.0).sin()),
            Svc::Backend => {
                let saw = t.rem_euclid(150.0) / 150.0;
                ((15.0 + wave(5.0, 97.0, 2.5, 23.0) + 2.5 * noise).max(0.5), 1.92 + 0.26 * saw)
            }
            Svc::RsServer => ((0.8 + wave(0.25, 143.0, 0.1, 31.0) + 0.2 * noise).max(0.05), 0.31 + 0.01 * (t / 70.0).sin()),
            Svc::Frontend => ((0.3 + wave(0.1, 113.0, 0.05, 19.0) + 0.1 * noise).max(0.02), 0.12),
        }
    }

    fn push_metrics(&mut self) {
        self.last_metrics = Instant::now();
        let t = self.t0.elapsed().as_secs_f64();
        let mut per_svc: [Option<ProcMetric>; 4] = [None; 4];
        for svc in Svc::ALL {
            let i = svc.index();
            if self.svcs[i].pid == 0 {
                continue;
            }
            let (mut c, mut m) = self.proc_values(svc, t);
            if let Some(b) = self.svcs[i].booting_since {
                let ramp = (b.elapsed().as_secs_f64() / BOOT[i]).clamp(0.1, 1.0);
                m *= ramp;
                c = c * 2.0 * ramp;
            }
            per_svc[i] = Some(ProcMetric { cpu_pct: c, mem_gb: m });
        }
        self.commit_free = (18.4 + 0.35 * (t / 26.0).sin() + 0.1 * self.rng.f()).max(1.0);
        let sample = MetricSample {
            at: Instant::now(),
            per_svc,
            disk: DiskInfo { drive: "D:".into(), free_gb: self.disk_free, total_gb: 476.0 },
            sys_disk: DiskInfo { drive: "C:".into(), free_gb: 15.3, total_gb: 237.0 },
            commit_free_gb: self.commit_free,
            mem_total_gb: 64.0,
            cores: 32,
        };
        self.send(UiEvent::Metrics(Box::new(sample)));
    }

    fn push_backend_jobs(&mut self) {
        self.last_jobs = Instant::now();
        if self.svcs[1].state != SvcState::Ok {
            return;
        }
        let now = SystemTime::now();
        let mut rows = self.queue.clone();
        for r in rows.iter_mut().filter(|r| r.state == QueueState::Running) {
            r.extra.progress = Some(mock_progress(&r.phase, self.queue_phase_at.elapsed(), r.since));
        }
        rows.extend(HELD.iter().map(|&(dbnum, mins)| qrow(dbnum, QueueState::Held, "增量", "挂起", now - Duration::from_secs(mins * 60), "rescan")));
        let jobs = BackendJobs {
            at: Instant::now(),
            paused: self.paused,
            rows,
            held: HELD.len() as u32,
            failures_24h: self.failures.clone(),
            upgrade: None,
            recent: mock_recent(&self.failures, now),
            done_24h: Some((18, self.failures.len() as u32)),
        };
        self.send(UiEvent::BackendJobs(Box::new(jobs)));
    }

    fn push_snapshot(&mut self) {
        self.last_snapshot = Instant::now();
        let mut services = Vec::with_capacity(4);
        for svc in Svc::ALL {
            let i = svc.index();
            let s = &self.svcs[i];
            let key = ["database", "backend", "rs_server", "frontend"][i];
            let (reason, checked, next) = match s.reason {
                ReasonCode::NotRunning => (
                    format!(
                        "本套记下的那个进程（进程号 {}，起于 {}）已经不在了",
                        s.last_pid,
                        s.last_start.map(crate::ui::format::clock).unwrap_or_default()
                    ),
                    "本套记下的那个进程还在不在、是不是原来那一个".to_string(),
                    "运行 stack up：它会把这一个重新起起来，别的服务不动".to_string(),
                ),
                ReasonCode::HealthFailed => (
                    "进程在，但检查没通过：没有应答（连接被拒绝）".to_string(),
                    health_checked(svc).to_string(),
                    "如果是刚起来，过一会儿再看；一直不好就重启它".to_string(),
                ),
                _ => (String::new(), health_checked(svc).to_string(), String::new()),
            };
            services.push(ServiceSnap {
                svc,
                enabled: true,
                state: s.state,
                reason_code: s.reason,
                reason,
                checked,
                next,
                port: self.ports[i],
                pid: s.pid,
                ours: s.pid != 0,
                started_at: s.started_at,
                version: ["SurrealDB 2.1.4", "0.1.44（r5）", "rs-server 0.3.2", "plant3d-web 1.8.0（nginx）"][i].into(),
                log: format!("{}\\logs\\{key}\\{key}-20261112-131802.log", self.root),
            });
        }
        let lifecycle = self.job.as_ref().filter(|j| j.kind.is_lifecycle());
        let backend = (self.svcs[1].state == SvcState::Ok).then(|| {
            let mut health = BackendHealth {
                status: "ok".into(),
                degraded_sections: Vec::new(),
                mdb_closure_status: "ok".into(),
                worker_alive: true,
                worker_idle_secs: if self.queue.is_empty() { 4 } else { 0 },
                requests_total: Some(self.requests),
                queue_paused: self.paused,
                storage_caught_up: true,
                // 必备数据（SYST 等）：模拟的站点起来就是入好了的。
                essential_verdict: "ready".into(),
                essential_counts: Some(EssentialCounts { total: 9, reached: 9, failed: 0, behind: 0 }),
                ..Default::default()
            };
            self.apply_room(&mut health);
            health
        });
        let snap = StackSnapshot {
            generated_at: SystemTime::now(),
            elapsed_ms: 640 + self.rng.range(0, 300),
            stack_version: "0.4.0".into(),
            first_run: !self.configured,
            name: "plant-stack".into(),
            root: self.root.clone(),
            project: if self.configured { self.project.clone() } else { None },
            project_defaults: None,
            urls: Urls {
                frontend: format!("http://127.0.0.1:{}/", self.ports[3]),
                backend: format!("http://127.0.0.1:{}/", self.ports[1]),
                ops: format!("http://127.0.0.1:{}/ops.html", self.ports[1]),
                rs_server: format!("http://127.0.0.1:{}/", self.ports[2]),
            },
            lock: match lifecycle {
                Some(j) => LockInfo {
                    held: true,
                    command: if j.kind.is_stopping() { "down".into() } else { "up".into() },
                    pid: std::process::id(),
                    since: winsys::local_time_hms(),
                },
                None => LockInfo::default(),
            },
            backend,
            backend_config_generated: self.configured && self.svcs.iter().any(|s| s.last_pid != 0),
            drift: Vec::new(),
            guard: Guard { min_commit_free_gb: 16.0, abort_commit_free_gb: 12.0, max_backend_gb: 3.0, min_disk_free_gb: 2.0 },
            backend_exe_note: "0.1.44（子进程）".into(),
            services,
            watchdog: None,
        };
        self.send(UiEvent::Snapshot(Box::new(snap)));
    }

    fn emit_service_logs(&mut self, dt: f64) {
        for svc in Svc::ALL {
            let i = svc.index();
            if self.svcs[i].state != SvcState::Ok {
                self.log_acc[i] = 0.0;
                continue;
            }
            self.log_acc[i] += LOG_RATE[i] * dt;
            while self.log_acc[i] >= 1.0 {
                self.log_acc[i] -= 1.0;
                let text = self.service_line(svc);
                let level = guess_level(&text);
                let line = LogLine { time: winsys::local_time_hms().into(), source: LogSource::Svc(svc), level, text: text.into() };
                self.send(UiEvent::LogLines(vec![line]));
            }
        }
    }

    fn service_line(&mut self, svc: Svc) -> String {
        let r = self.rng.f();
        let db = [7352u32, 7997, 8000, 1112][self.rng.range(0, 3) as usize];
        match svc {
            Svc::Database => {
                if r < 0.06 {
                    format!("WARN 慢查询 {} ms：SELECT * FROM pe WHERE dbnum = {db}", self.rng.range(800, 2400))
                } else if r < 0.5 {
                    format!("会话：本机新连接，当前 {} 个", self.rng.range(6, 14))
                } else {
                    format!("检查点完成，写入 {} MB，用时 {} ms", self.rng.range(2, 48), self.rng.range(20, 160))
                }
            }
            Svc::Backend => {
                if r < 0.05 {
                    let attr = self.rng.pick(&["SPRE", "CATR", "LSTU", "DESP"]);
                    format!("WARN 库 {db} 解析告警 {} 处：属性 {attr} 缺失", self.rng.range(1, 6))
                } else if r < 0.6 {
                    format!(
                        "增量解析「库 {db}/元件-{:04}」完成，写入 {} 条，用时 {} ms",
                        self.rng.range(1, 9999),
                        self.rng.range(3, 120),
                        self.rng.range(4, 90)
                    )
                } else if r < 0.85 {
                    format!("模型生成：库 {db} 第 {} 个根完成，网格 {} 个", self.rng.range(1, 400), self.rng.range(2, 60))
                } else {
                    format!("GET /api/v1/tree/children 200 {} ms", self.rng.range(2, 40))
                }
            }
            Svc::RsServer => {
                if r < 0.7 {
                    format!("GET /api/metadata/meta 200 {} ms", self.rng.range(3, 30))
                } else {
                    format!("元数据缓存刷新：{} 项，用时 {} ms", self.rng.range(200, 900), self.rng.range(10, 80))
                }
            }
            Svc::Frontend => {
                let path = self.rng.pick(&["/assets/index-4f2a9c.js", "/gm/api/v1/tree/roots", "/gm/api/v1/health", "/assets/viewer-81d0.wasm"]);
                format!("\"GET {path} HTTP/1.1\" 200 {}", self.rng.range(300, 90_000))
            }
        }
    }
}

fn health_checked(svc: Svc) -> &'static str {
    match svc {
        Svc::Database => "GET /version 要回 2.1.x 的版本号",
        Svc::Backend => "GET /api/v1/health 要有应答、来自本套的后端、并且已经连上数据库",
        Svc::RsServer => "GET /api/metadata/meta 要有应答，并且它连的是本套的数据库",
        Svc::Frontend => "GET / 要回前端首页，并且经它转发的 /api/v1/health 来自本套的后端",
    }
}

#[cfg(test)]
mod room_tests {
    use super::*;
    use crate::json::{Json, RoomSnap};

    fn sim() -> (Sim, async_channel::Receiver<UiEvent>) {
        let (tx, rx) = async_channel::unbounded();
        let mut sim = Sim::new(MockOptions { start: Fixture::RunningHealthy, ports: [5391, 5392, 5393, 5394], root: "D:\\<根>".into() }, tx);
        sim.apply_fixture(Fixture::RunningHealthy);
        (sim, rx)
    }

    fn health(sim: &Sim) -> BackendHealth {
        let mut h = BackendHealth::default();
        sim.apply_room(&mut h);
        h
    }

    /// 一趟重新初始化，从触发到收尾。
    struct Run {
        /// 触发之后、以及每走一步之后的健康摘要。
        seen: Vec<BackendHealth>,
        /// 任务日志。
        lines: Vec<String>,
        exit_code: i32,
        message: String,
    }

    impl Run {
        fn last(&self) -> &BackendHealth {
            self.seen.last().expect("至少有触发之后那一眼")
        }

        fn receipt(&self) -> &RoomReinit {
            self.last().room_reinit.as_ref().expect("回执")
        }

        /// 每一眼写成 `状态|阶段|逐库重算在飞|已完成/总数`。
        fn stages(&self) -> Vec<String> {
            self.seen
                .iter()
                .map(|h| format!("{}|{}|{}|{}/{}", h.room_status, h.room_phase, h.room_edge_recompute_in_flight, h.room_progress_done, h.room_progress_total))
                .collect()
        }
    }

    /// 触发一次并走完。每一步把钟拨快一分钟，不真等。
    fn run_once(sim: &mut Sim, rx: &async_channel::Receiver<UiEvent>) -> Run {
        while rx.try_recv().is_ok() {}
        sim.handle(Command::RebuildRooms);
        let mut seen = vec![health(sim)];
        let mut at = Instant::now();
        for _ in 0..40 {
            if sim.job.is_none() {
                break;
            }
            at += Duration::from_secs(60);
            sim.advance_job(at);
            seen.push(health(sim));
        }
        assert!(sim.job.is_none(), "40 步之内应当收尾");
        let (mut lines, mut done) = (Vec::new(), None);
        while let Ok(ev) = rx.try_recv() {
            match ev {
                UiEvent::LogLines(batch) => lines.extend(batch.iter().filter(|l| matches!(l.source, LogSource::Job)).map(|l| l.text.to_string())),
                UiEvent::JobFinished { kind: JobKind::RebuildRooms, exit_code, message, .. } => done = Some((exit_code, message)),
                _ => {}
            }
        }
        let (exit_code, message) = done.expect("任务应当有结果");
        Run { seen, lines, exit_code, message }
    }

    const CLEAR: &str = r#","clear_committed":true,"clear":{"room_relate":1284,"room_panel_relate":40,"room_panel_anchor":40,"alignment_rows":4,"cache_files":9}"#;
    const CLEAR_RUNNING: &str = r#","clear_committed":false,"cleared_before":false,"clear":{"room_relate":null,"room_panel_relate":null,"room_panel_anchor":null,"alignment_rows":null,"cache_files":9}"#;
    const GENERATE: &str = r#","generate":{"libraries_scanned":4,"libraries_declared":4,"libraries_missing":[],"funnel":{"candidates":96,"keyword_hits":12,"compliant":12},"rooms":12,"panels":40,"panels_regenerated":40,"panels_from_cache":0,"panels_without_geometry":0,"panels_failed":0}"#;
    const GENERATE_NONE: &str = r#","generate":{"libraries_scanned":4,"libraries_declared":4,"libraries_missing":[],"funnel":{"candidates":96,"keyword_hits":0,"compliant":0},"rooms":0,"panels":0,"panels_regenerated":0,"panels_from_cache":0,"panels_without_geometry":0,"panels_failed":0}"#;
    const RECOMPUTE: &str = r#","recompute":{"targets":4,"succeeded":4,"failed":0,"relations":1284,"libraries":[]}"#;
    const RECOMPUTE_NONE: &str = r#","recompute":{"targets":0,"succeeded":0,"failed":0,"relations":0,"libraries":[]}"#;

    /// 真后端的健康接口报出同样一趟时，面板解析出来的房间摘要。时刻和用时照模拟回执的填，其余几节是 `rest`。
    fn real(r: &RoomReinit, state: &str, stage: &str, rest: &[&str]) -> RoomSnap {
        let mut reinit = format!(r#"{{"state":"{state}","stage":"{stage}","started_at":"{}""#, r.started_at);
        if !r.finished_at.is_empty() {
            reinit.push_str(&format!(r#","finished_at":"{}""#, r.finished_at));
        }
        if let Some(ms) = r.duration_ms {
            reinit.push_str(&format!(r#","duration_ms":{ms}"#));
        }
        reinit.push_str(&rest.concat());
        reinit.push('}');
        let raw = format!(r#"{{"room_build":{{"resident":{{"status":"ready"}},"reinit":{reinit}}}}}"#);
        RoomSnap::from_health(&Json::parse(&raw).unwrap_or_else(|e| panic!("样例不是合法的 JSON（{e}）：{raw}")))
    }

    #[test]
    fn outcomes_rotate_with_the_run_number() {
        use RoomOutcome::*;
        assert_eq!([0, 1, 2, 3, 4, 5, 8].map(RoomOutcome::of_run), [Succeeded, Succeeded, Failed, NoRooms, Interrupted, Succeeded, Interrupted]);
    }

    #[test]
    fn durations_read_like_the_real_receipt() {
        for ms in [0, 999, 1000, 4_100, 59_999, 60_000, 161_000, 3_600_000, 90_000_000] {
            assert_eq!(mock_took(ms), room_took("用时", ms), "{ms}");
        }
    }

    #[test]
    fn first_run_succeeds_through_every_stage() {
        let (mut sim, rx) = sim();
        let before = health(&sim);
        assert!(!before.room_busy() && before.room_reinit.is_none());
        assert_eq!((before.room_rooms, before.room_funnel), (12, Some(RoomFunnel { candidates: 96, keyword_hits: 12, compliant: 12 })));

        let run = run_once(&mut sim, &rx);
        assert_eq!(
            run.stages(),
            [
                "loading|clear|false|0/0",
                "loading|source-snapshot|false|2/4",
                "loading|source-snapshot|false|4/4",
                "loading|panel-generate|false|14/40",
                "loading|panel-generate|false|40/40",
                "loading|mesh-warm|false|20/40",
                "loading|mesh-warm|false|40/40",
                "ready|edge-recompute|true|1/4",
                "ready|edge-recompute|true|3/4",
                "ready||false|0/0",
            ]
        );
        // 收尾之前每一眼都算忙、挡着生成模型，哪怕状态已经写着 ready；卡片按「初始化中」画
        let (last, earlier) = run.seen.split_last().unwrap();
        for h in earlier {
            assert!(h.room_busy() && room_init_block(&h.room_status, h.room_busy(), true).is_some(), "{}|{}", h.room_status, h.room_phase);
            assert_eq!(room_view(h).tone, "busy");
        }
        assert!(!last.room_busy() && room_init_block(&last.room_status, last.room_busy(), false).is_none());
        // 清理提交之前原来的房间数还在，提交之后归零，重新生成出来再回到 12 间
        assert_eq!(run.seen.iter().map(|h| h.room_rooms).collect::<Vec<_>>(), [12, 0, 0, 12, 12, 12, 12, 12, 12, 12]);
        assert_eq!(
            run.lines,
            [
                "房间模型：clear",
                "房间模型：source-snapshot 文件 2/4，网格 0/0",
                "房间模型：source-snapshot 文件 4/4，网格 0/0",
                "房间模型：panel-generate 面板 14/40",
                "房间模型：panel-generate 面板 40/40",
                "房间模型：mesh-warm 网格 20/40",
                "房间模型：mesh-warm 网格 40/40",
                "房间模型：edge-recompute 1/4",
                "房间模型：edge-recompute 3/4",
                run.message.as_str(),
            ]
        );
        // 清理这一步（盘上的缓存删完了，库内清理还没提交）的回执：和真后端那一刻报的解析出来一字不差
        let first = run.seen[0].room_reinit.as_ref().expect("清理这一步就有回执");
        assert_eq!(real(first, "running", "clear", &[CLEAR_RUNNING]).reinit.as_ref(), Some(first));
        assert_eq!(first.clear, ROOM_CLEAR_RUNNING);
        // 回执和结果那一句：和真后端报同样一趟时面板解析、写出来的一字不差
        let r = run.receipt();
        let snap = real(r, "succeeded", "done", &[CLEAR, GENERATE, RECOMPUTE]);
        assert_eq!(snap.reinit.as_ref(), Some(r));
        assert_eq!((run.exit_code, run.message.as_str()), (0, snap.summary_line().as_str()));
        assert!(run.message.starts_with("重新初始化完成：12 间房、40 块面板、重算 4 个库、用时 9 分 "), "{}", run.message);
    }

    #[test]
    fn second_run_fails_after_the_clear() {
        let (mut sim, rx) = sim();
        run_once(&mut sim, &rx);
        let run = run_once(&mut sim, &rx);
        assert_eq!(run.stages(), ["loading|clear|false|0/0", "loading|source-snapshot|false|2/4", "blocked||false|0/0"]);
        let (last, r) = (run.last(), run.receipt());
        assert_eq!((last.room_rooms, last.room_error.as_str()), (0, ROOM_FAILURE));
        assert!(!last.room_busy());
        assert_eq!(room_init_block(&last.room_status, last.room_busy(), true), Some("房间参照模型初始化未通过，请先执行「重新初始化房间模型」"));
        let snap = real(r, "failed", "source-snapshot", &[r#","error":"重新生成房间模型失败：读取 7997 库的房间数据超时（模拟）""#, CLEAR]);
        assert_eq!(snap.reinit.as_ref(), Some(r));
        assert_eq!(room_reinit_hint(r), ROOM_HINT_FAILED);
        assert_eq!((run.exit_code, run.message.as_str()), (1, crate::json::reinit_failure_line(r).as_str()));
        assert_eq!(
            run.message,
            "重新初始化失败：重新生成房间模型失败：读取 7997 库的房间数据超时（模拟）。房间数据已经清掉、没有补齐。处理好原因后再执行一次「重新初始化房间模型」；后端重启时也会自动补齐。"
        );
        assert_eq!(run.lines.last(), Some(&run.message));
    }

    #[test]
    fn third_run_finds_no_rooms() {
        let (mut sim, rx) = sim();
        run_once(&mut sim, &rx);
        run_once(&mut sim, &rx);
        let run = run_once(&mut sim, &rx);
        assert_eq!(
            run.stages(),
            ["loading|clear|false|0/0", "loading|source-snapshot|false|2/4", "loading|source-snapshot|false|4/4", "loading|panel-generate|false|0/0", "ready||false|0/0"]
        );
        let (last, r) = (run.last(), run.receipt());
        assert_eq!((last.room_rooms, last.room_panels_ready, last.room_panels_total), (0, 0, 0));
        assert_eq!(last.room_funnel, Some(RoomFunnel { candidates: 96, keyword_hits: 0, compliant: 0 }));
        assert!(last.room_rule.is_some() && !last.room_busy());
        // 卡片上有「0 间房」的说明：三个数和现行规则
        assert!(!room_view(last).empty.is_empty());
        let snap = real(r, "succeeded", "done", &[CLEAR, GENERATE_NONE, RECOMPUTE_NONE]);
        assert_eq!(snap.reinit.as_ref(), Some(r));
        assert_eq!((run.exit_code, run.message.as_str()), (0, snap.summary_line().as_str()));
        assert!(run.message.starts_with("重新初始化完成：0 间房、0 块面板、用时 "), "{}", run.message);
    }

    #[test]
    fn fourth_run_is_interrupted_and_the_fifth_succeeds_again() {
        let (mut sim, rx) = sim();
        for _ in 0..3 {
            run_once(&mut sim, &rx);
        }
        let run = run_once(&mut sim, &rx);
        assert_eq!(
            run.stages(),
            ["loading|clear|false|0/0", "loading|source-snapshot|false|2/4", "loading|source-snapshot|false|4/4", "loading|panel-generate|false|14/40", "ready||false|0/0"]
        );
        let (last, r) = (run.last(), run.receipt());
        assert_eq!((last.room_rooms, last.room_panels_ready, last.room_panels_total), (12, 40, 40));
        // 回执停在「被中断」、补齐没开张：不算忙
        assert!(!r.completing() && !last.room_busy());
        let snap = real(r, "interrupted", "clear", &[r#","clear_committed":true,"clear":{"room_relate":null,"room_panel_relate":null,"room_panel_anchor":null}"#]);
        assert_eq!(snap.reinit.as_ref(), Some(r));
        assert_eq!(room_reinit_hint(r), ROOM_HINT_INTERRUPTED);
        assert_eq!((run.exit_code, run.message.as_str()), (1, crate::json::reinit_failure_line(r).as_str()));
        assert_eq!(run.message, "重新初始化被中断。房间数据已经清掉、没有补齐。后端启动时会自动补齐；没有补上就再执行一次「重新初始化房间模型」。");

        let again = run_once(&mut sim, &rx);
        assert_eq!((again.exit_code, again.receipt().state.as_str(), again.seen.len()), (0, "succeeded", 10));
    }

    #[test]
    fn a_fixture_starts_the_rotation_over() {
        let (mut sim, rx) = sim();
        run_once(&mut sim, &rx);
        sim.apply_fixture(Fixture::RunningHealthy);
        let h = health(&sim);
        assert!(h.room_reinit.is_none() && h.room_rooms == 12 && !h.room_busy());
        assert_eq!(run_once(&mut sim, &rx).exit_code, 0);
    }

    // ───────── 房间清单：跟着上面那套房间脚本走（清单本身的单测在 `mock_rooms.rs`） ─────────

    /// 读一次房间清单。
    fn list(sim: &mut Sim, rx: &async_channel::Receiver<UiEvent>) -> crate::room_list::RoomsRead {
        while rx.try_recv().is_ok() {}
        sim.handle(Command::ListRooms);
        while let Ok(ev) = rx.try_recv() {
            if let UiEvent::Rooms(read) = ev {
                return *read;
            }
        }
        panic!("读清单应当有答复");
    }

    #[test]
    fn the_room_list_follows_the_room_script() {
        use crate::room_list::state;
        let (mut sim, rx) = sim();

        // 就绪：清单和卡片上的数对得上，代号就是状态里那一个
        let (first, h) = (list(&mut sim, &rx), health(&sim));
        assert_eq!(first.state, state::OK);
        assert_eq!((first.rooms.len() as u32, first.rooms.iter().map(|r| r.panel_count).sum::<u32>()), (h.room_rooms, h.room_panels_total));
        assert!(!h.room_generation.is_empty());
        assert_eq!(first.generation, h.room_generation);

        // 重新初始化一触发，模型就在装载：清单答「正在初始化」，状态里不带代号
        sim.handle(Command::RebuildRooms);
        let (busy, h) = (list(&mut sim, &rx), health(&sim));
        assert_eq!((busy.state.as_str(), busy.reason.as_str(), busy.rooms.len()), (state::INITIALIZING, "房间模型正在初始化", 0));
        assert_eq!(h.room_generation, "");

        // 这一趟走完（做成）：还是那 12 间，代号换了
        let mut at = Instant::now();
        for _ in 0..40 {
            if sim.job.is_none() {
                break;
            }
            at += Duration::from_secs(60);
            sim.advance_job(at);
        }
        assert!(sim.job.is_none(), "40 步之内应当收尾");
        let (second, h) = (list(&mut sim, &rx), health(&sim));
        assert_eq!((second.state.as_str(), second.rooms.len()), (state::OK, 12));
        assert_eq!(second.generation, h.room_generation);
        assert_ne!(second.generation, first.generation);

        // 第 2 趟失败：答「未通过」，原因就是卡片上那一句
        run_once(&mut sim, &rx);
        let (blocked, h) = (list(&mut sim, &rx), health(&sim));
        assert!(!h.room_error.is_empty() && h.room_generation.is_empty());
        assert_eq!((blocked.state.as_str(), blocked.reason.as_str(), blocked.rooms.len()), (state::BLOCKED, h.room_error.as_str(), 0));

        // 第 3 趟做成但一间房也没有：空清单，不是出错
        run_once(&mut sim, &rx);
        let (none, h) = (list(&mut sim, &rx), health(&sim));
        assert_eq!((none.state.as_str(), none.rooms.len(), h.room_rooms), (state::OK, 0, 0));
        assert_eq!(none.generation, h.room_generation);

        // 服务都停着：答「后端没有运行」
        sim.apply_fixture(Fixture::Stopped);
        let down = list(&mut sim, &rx);
        assert_eq!((down.state.as_str(), down.reason.as_str(), down.rooms.len()), (state::BACKEND_DOWN, "后端没有运行", 0));
    }
}
