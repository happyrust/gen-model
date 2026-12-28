//! 面板用到的纯数据类型（不依赖 GPUI）。字段按 REVIEW.md 4.1 的 `status -Json` 约定和
//! DASHBOARD-DESIGN 第 14 节取名；真实现解析 JSON 时填同样的结构。
use std::time::{Duration, Instant, SystemTime};

#[path = "../../deploy-dash-proto/src/rs_forward_url.rs"]
mod rs_forward_url;

#[cfg_attr(not(feature = "gui"), allow(unused_imports))]
pub use rs_forward_url::{RS_FORWARD_MAJORS, RS_FORWARD_ROLES, build_rs_forward_url_parts};

/// `rs-server` `/forward` 测试人员条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RsForwardUser {
    pub code: String,
    pub name: String,
    pub forward_key: String,
}

impl RsForwardUser {
    pub fn display_label(&self) -> String {
        let name = self.name.trim();
        if !name.is_empty() && name != self.code {
            format!("{name} ({})", self.code)
        } else {
            self.code.clone()
        }
    }
}

/// 读取 `/forward` 测试人员清单的结果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RsForwardUsersRead {
    /// `"idle"` | `"ok"` | `"unsupported"` | `"error"`
    pub state: String,
    pub source: String,
    pub users: Vec<RsForwardUser>,
    pub reason: String,
}

impl RsForwardUsersRead {
    /// 兼容旧版 rs-server 返回的人员库提示，保留原始应答和人员信息。
    pub fn display_reason(&self) -> String {
        self.reason.replace("\u{666e}\u{534e}平台", "布置平台").replace("\u{666e}\u{534e}", "布置平台")
    }

    pub fn ok(source: impl Into<String>, users: Vec<RsForwardUser>, reason: impl Into<String>) -> Self {
        Self { state: "ok".into(), source: source.into(), users, reason: reason.into() }
    }

    pub fn unavailable(state: impl Into<String>, reason: impl Into<String>) -> Self {
        Self { state: state.into(), source: String::new(), users: Vec::new(), reason: reason.into() }
    }
}

/// 将 `rs-server` 地址改写为 `/forward?token=...`；未选人员或人员无效时原样返回。
pub fn build_rs_forward_url(base_url: &str, user: Option<&RsForwardUser>, major: &str, role: &str) -> String {
    build_rs_forward_url_parts(
        base_url,
        user.map(|u| (u.code.as_str(), u.forward_key.as_str())),
        major,
        role,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Svc {
    Database,
    Backend,
    RsServer,
    Frontend,
}

impl Svc {
    /// 起的顺序；停的时候倒过来（stack.ps1 的 `$AllServiceNames`）。
    pub const ALL: [Svc; 4] = [Svc::Database, Svc::Backend, Svc::RsServer, Svc::Frontend];

    pub fn index(self) -> usize {
        match self {
            Svc::Database => 0,
            Svc::Backend => 1,
            Svc::RsServer => 2,
            Svc::Frontend => 3,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Svc::Database => "数据库",
            Svc::Backend => "后端",
            Svc::RsServer => "rs-server",
            Svc::Frontend => "前端",
        }
    }

    /// 依赖它的服务（停它时要一起停的），按停的顺序。
    pub fn dependents(self) -> &'static [Svc] {
        match self {
            Svc::Database => &[Svc::Frontend, Svc::RsServer, Svc::Backend],
            Svc::Backend => &[Svc::Frontend, Svc::RsServer],
            Svc::RsServer | Svc::Frontend => &[],
        }
    }

    /// 它依赖的服务（起它之前要先起好的），按起的顺序。
    pub fn dependencies(self) -> &'static [Svc] {
        match self {
            Svc::Database => &[],
            Svc::Backend => &[Svc::Database],
            Svc::RsServer | Svc::Frontend => &[Svc::Database, Svc::Backend],
        }
    }
}

/// `status -Json` 里 `services[].state` 的五种取值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvcState {
    Ok,
    Stopped,
    Waiting,
    Bad,
    Disabled,
}

/// 原因短代号（DASHBOARD-DESIGN 7.1，待丙路在 `services[].reason_code` 里给）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasonCode {
    None,
    NotRunning,
    HealthFailed,
    PortTaken,
    #[cfg_attr(not(feature = "remote"), allow(dead_code))]
    Unreadable,
    WaitingStorageVersion,
    /// 后端有应答（回了健康检查的格式），只是连不上数据库。那一格仍是 `Bad`，队列照常取（Spec 043）。
    DbDisconnected,
}

impl ReasonCode {
    pub fn phrase(self) -> &'static str {
        match self {
            ReasonCode::None => "",
            ReasonCode::NotRunning => "进程不在",
            ReasonCode::HealthFailed => "检查没通过",
            ReasonCode::PortTaken => "端口被占",
            ReasonCode::Unreadable => "核对不了",
            ReasonCode::WaitingStorageVersion => "等库版本",
            ReasonCode::DbDisconnected => "连不上数据库",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ServiceSnap {
    pub svc: Svc,
    pub enabled: bool,
    pub state: SvcState,
    pub reason_code: ReasonCode,
    pub reason: String,
    pub checked: String,
    pub next: String,
    pub port: u16,
    pub pid: u32,
    pub ours: bool,
    pub started_at: Option<SystemTime>,
    pub version: String,
    pub log: String,
}

#[derive(Clone, Debug, Default)]
pub struct ProjectInfo {
    pub e3d_root: String,
    pub name: String,
    pub dir: String,
    pub code: String,
    pub mdb: String,
    pub e3d_version: String,
}

#[derive(Clone, Debug, Default)]
pub struct Urls {
    /// plant3d-web（nginx 端口）。
    pub frontend: String,
    /// 后端根路径：后端自带的 plant-ui 和配置向导。
    pub backend: String,
    pub ops: String,
    /// rs-server 根路径：它在这里同源提供 plant-ui 网页版。没启用 rs-server 时为空。
    pub rs_server: String,
}

#[derive(Clone, Debug, Default)]
pub struct LockInfo {
    pub held: bool,
    pub command: String,
    #[cfg_attr(not(feature = "remote"), allow(dead_code))]
    pub pid: u32,
    #[cfg_attr(not(feature = "remote"), allow(dead_code))]
    pub since: String,
}

/// 后端自报的健康（`status -Json` 的 `backend`，来自 `/api/v1/health`）。
#[derive(Clone, Debug, Default)]
pub struct BackendHealth {
    #[cfg(feature = "remote")]
    pub resources: Option<deploy_dash_proto::RuntimeResources>,
    pub status: String,
    pub degraded_sections: Vec<String>,
    pub mdb_closure_status: String,
    pub worker_alive: bool,
    pub worker_idle_secs: u64,
    /// 待接（甲路）：后端现在没有请求计数，模拟数据里有。
    pub requests_total: Option<u64>,
    /// 后端 `/api/v1/health` 的 `queue_paused`：队列暂停 = 增量同步关。
    pub queue_paused: bool,
    /// `storage_version.caught_up`：库版本记录和程序一致（rs-server 等的就是它）。
    pub storage_caught_up: bool,
    /// 房间参照模型。空串 = 健康接口没报（老后端）。取值同代理协议的 `room_status`。
    pub room_status: String,
    /// 房间模型的代号（健康接口 `room_build.resident.generation`），每换一代就变；空串 = 后端没报。
    /// 房间清单带着它所属那一代的代号，两者不等说明清单是上一代的。
    pub room_generation: String,
    pub room_phase: String,
    pub room_rooms: u32,
    pub room_panels_ready: u32,
    pub room_panels_total: u32,
    pub room_edge_recompute_in_flight: bool,
    pub room_owed_dbnums: u32,
    pub room_problems: Vec<String>,
    pub room_error: String,
    /// 当前阶段的进度：已完成 / 总数；这一阶段不报数时两格都是 0。单位随阶段（见 [`room_progress_text`]）。
    pub room_progress_done: u32,
    pub room_progress_total: u32,
    /// 房间认定的三个数与现行规则；老后端不报。
    pub room_funnel: Option<RoomFunnel>,
    pub room_rule: Option<RoomRule>,
    /// 最近一次「重新初始化房间模型」的回执摘要；没做过、或老后端不报。
    pub room_reinit: Option<RoomReinit>,
    /// 必备数据（SYST 等）启动入库的结论（健康接口 `essential_data.verdict`）：`ready` / `loading` / `failed` / `off`；
    /// 空串 = 老后端没有这一格。取值同代理协议的 `essential_verdict`。
    pub essential_verdict: String,
    /// 后端给的那句原因（最多 600 字）。
    pub essential_reason: String,
    /// 逐库的计数；后端没报是 `None`。
    pub essential_counts: Option<EssentialCounts>,
}

/// 必备数据逐库的计数（健康接口 `essential_data` 的 `total` / `reached` / `failed` / `behind`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EssentialCounts {
    pub total: u32,
    pub reached: u32,
    pub failed: u32,
    pub behind: u32,
}

impl BackendHealth {
    pub fn room_known(&self) -> bool {
        !self.room_status.is_empty()
    }

    /// 房间这边此刻在忙：模型在装载、逐库重算在飞，或一趟重新初始化（含后端重启后的补齐）还没收尾。
    /// 忙的时候不管 `room_status` 写的是什么，都按「初始化中」显示、挡住生成模型。
    pub fn room_busy(&self) -> bool {
        self.room_status == "loading" || self.room_edge_recompute_in_flight || self.room_reinit.as_ref().is_some_and(RoomReinit::in_progress)
    }
}

/// 房间认定的三个数（健康接口 `room_build.resident.funnel`）：候选节点 → 名称含关键字 → 房间号合规（即在册房间）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RoomFunnel {
    pub candidates: u64,
    pub keyword_hits: u64,
    pub compliant: u64,
}

/// 现行的房间认定规则（健康接口 `room_build.resident.rule`）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoomRule {
    /// 房间节点的类型，如 `FRMW`。
    pub room_noun: String,
    /// 面板取房间节点下第几层。
    pub panel_depth: u32,
    /// 名称里要带的关键字（带任何一个就算），如 `-RM`。
    pub key_words: Vec<String>,
    /// 房间号提取正则；`None` = 默认按 `-` 分割取最后一段。
    pub extract_rule: Option<String>,
    /// 房间号命名规则的正则原文；`None` = 不校验房间号。
    pub name_rule: Option<String>,
    /// 房间号命名规则的说明。
    pub name_rule_text: String,
}

/// 最近一次「重新初始化房间模型」的回执摘要（健康接口 `room_build.reinit`）。三段摘要在解析时就写成了文字
/// （`json::RoomSnap`），桌面版、网页、任务日志看到的是同一句。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoomReinit {
    /// `running` / `succeeded` / `failed` / `interrupted` / `completed_at_startup`。
    pub state: String,
    /// 正在做或停在的阶段：`clear` → `source-snapshot` → `panel-generate` → `mesh-warm` → `edge-recompute`，做完是 `done`。
    pub stage: String,
    pub started_at: String,
    pub finished_at: String,
    /// 这一趟自己的用时；还在做的、被中断的、重启后补齐的没有。
    pub duration_ms: Option<u64>,
    pub error: String,
    /// 库里的房间数据清过（这一趟清的，或这一趟接手时就已经是清过没补齐的）。
    pub cleared: bool,
    /// 三段摘要：清理 / 重新生成 / 重算。那一段还没做到是空串。
    pub clear: String,
    pub generate: String,
    pub recompute: String,
    pub rooms: Option<u32>,
    pub panels: Option<u32>,
    /// 重算清单上的库数；还没定清单是 `None`。
    pub libraries: Option<u32>,
    /// 没算成的库数。
    pub libraries_failed: u32,
    /// 后端重启后接着做完（启动补齐）的做法：`recompute` / `recompute-fallback` / `finish-only`；没有补齐过是空串。
    pub startup_action: String,
    pub startup_duration_ms: Option<u64>,
    pub startup_error: String,
}

impl RoomReinit {
    /// 后端重启后的补齐正在做：回执还是那一次的结局，补齐那一节开了张、还没有结果。
    pub fn completing(&self) -> bool {
        matches!(self.state.as_str(), "interrupted" | "failed")
            && !self.startup_action.is_empty()
            && self.startup_error.is_empty()
            && self.startup_duration_ms.is_none()
    }

    /// 这一趟（或它的补齐）此刻在做。
    pub fn in_progress(&self) -> bool {
        self.state == "running" || self.completing()
    }

    pub fn succeeded(&self) -> bool {
        matches!(self.state.as_str(), "succeeded" | "completed_at_startup")
    }
}

/// 同协议里的房间门禁。
pub fn room_init_block(status: &str, edge: bool, allow_degraded: bool) -> Option<&'static str> {
    if status == "loading" || edge {
        Some("房间参照模型正在初始化中，请等待完成后再生成模型")
    } else if status == "blocked" {
        Some("房间参照模型初始化未通过，请先执行「重新初始化房间模型」")
    } else if status == "degraded" && !allow_degraded {
        Some("房间参照模型存在缺口，请先重新初始化房间模型或勾选确认忽略缺口继续")
    } else {
        None
    }
}

pub fn room_phase_label(phase: &str) -> String {
    match phase {
        "startup-pending" => "等待启动".into(),
        "spatial-tree" => "空间树".into(),
        "clear" => "清理旧数据".into(),
        "source-snapshot" => "读取房间数据".into(),
        "panel-generate" => "重新生成面板".into(),
        "mesh-warm" => "预热网格".into(),
        "edge-recompute" => "重算房间关系".into(),
        "" => String::new(),
        other => other.to_string(),
    }
}

/// 顶栏和详情里的一行：`就绪 N 间房` / `初始化中 · <阶段>` / `有缺口` / `未通过`。
pub fn room_headline(status: &str, phase: &str, rooms: u32) -> String {
    match status {
        "ready" => format!("就绪 {rooms} 间房"),
        "loading" => {
            let p = room_phase_label(phase);
            if p.is_empty() { "初始化中".into() } else { format!("初始化中 · {p}") }
        }
        "degraded" => "有缺口".into(),
        "blocked" => "未通过".into(),
        "unsupported" => "不支持".into(),
        "disabled" => "已关闭".into(),
        _ => "未知".into(),
    }
}

pub fn room_counts(rooms: u32, ready: u32, total: u32) -> String {
    format!("{rooms} 间房 · {ready}/{total} 块面板")
}

pub fn room_status_word(status: &str) -> &'static str {
    match status {
        "ready" => "已就绪",
        "loading" => "初始化中",
        "degraded" => "有缺口",
        "blocked" => "未通过",
        "unsupported" => "不支持",
        "disabled" => "已关闭",
        _ => "未知",
    }
}

/// 阶段后面跟的进度：`24 / 29 个库`。这一阶段不报数（或还没有总数）是空串。
pub fn room_progress_text(phase: &str, done: u32, total: u32) -> String {
    if total == 0 {
        return String::new();
    }
    let unit = match phase {
        "source-snapshot" | "edge-recompute" => "个库",
        "panel-generate" => "块",
        "mesh-warm" => "个网格",
        _ => return String::new(),
    };
    format!("{done} / {total} {unit}")
}

/// 回执里的时刻（`2026-11-18T15:01:21.489+08:00`）写成 `11-18 15:01`：按后端所在机器的钟，不换时区。认不出来就原样。
pub fn room_clock(at: &str) -> String {
    let b = at.as_bytes();
    if b.len() >= 16 && b[..16].is_ascii() && b[4] == b'-' && b[7] == b'-' && b[10] == b'T' && b[13] == b':' {
        format!("{} {}", &at[5..10], &at[11..16])
    } else {
        at.to_string()
    }
}

/// 回执里的用时：`用时 2 分 41 秒`；不到一秒写 `用时不到 1 秒`。
pub fn room_took(prefix: &str, ms: u64) -> String {
    if ms < 1000 { format!("{prefix}不到 1 秒") } else { format!("{prefix} {}", crate::ui::format::duration(Duration::from_millis(ms))) }
}

/// 任务结果和卡片里的一句：`215 间房、230 块面板、重算 29 个库、用时 2 分 41 秒`。读不到的那一项不写。
pub fn room_reinit_result(r: &RoomReinit) -> String {
    use crate::ui::format::thousands;
    let mut parts: Vec<String> = Vec::new();
    if let Some(n) = r.rooms {
        parts.push(format!("{} 间房", thousands(n as u64)));
    }
    if let Some(n) = r.panels {
        parts.push(format!("{} 块面板", thousands(n as u64)));
    }
    if r.startup_action == "finish-only" {
        parts.push("逐库重算在中断前已做完".into());
    } else if let Some(n) = r.libraries {
        parts.push(format!("重算 {n} 个库"));
    }
    match (r.state.as_str(), r.duration_ms, r.startup_duration_ms) {
        ("completed_at_startup", _, Some(ms)) => parts.push(room_took("重启后补齐用时", ms)),
        (_, Some(ms), _) => parts.push(room_took("用时", ms)),
        _ => {}
    }
    parts.join("、")
}

/// 回执的标题行。
pub fn room_reinit_headline(r: &RoomReinit) -> String {
    let with_result = |head: String| {
        let result = room_reinit_result(r);
        if result.is_empty() { head } else { format!("{head}，{result}") }
    };
    match r.state.as_str() {
        "running" => format!("重新初始化进行中（{} 开始）", room_clock(&r.started_at)),
        "succeeded" => with_result(format!("上次重新初始化：{} 完成", room_clock(&r.finished_at))),
        "completed_at_startup" => with_result(format!("上次重新初始化：中途被中断，后端重启后已补齐（{} 完成）", room_clock(&r.finished_at))),
        "failed" | "interrupted" => {
            let what = if r.state == "failed" { "失败" } else { "被中断" };
            let started = room_clock(&r.started_at);
            if r.completing() {
                return format!("上次重新初始化{what}（{started} 开始），后端重启后正在补齐");
            }
            // 被中断的那一趟停在哪一步说不准：回执是重启后从库里读回的，库里只记到清理那一笔
            let stage = room_phase_label(&r.stage);
            if r.state != "failed" || stage.is_empty() || r.stage == "done" {
                format!("上次重新初始化{what}（{started} 开始）")
            } else {
                format!("上次重新初始化{what}（{started} 开始，停在「{stage}」）")
            }
        }
        other => format!("上次重新初始化：{other}"),
    }
}

/// 回执没做完时该怎么办；做完了、还在做、正在补齐都没有要说的（空串）。
pub fn room_reinit_hint(r: &RoomReinit) -> String {
    if !matches!(r.state.as_str(), "failed" | "interrupted") || r.completing() {
        return String::new();
    }
    if !r.startup_error.is_empty() {
        return format!("后端重启后的补齐没做成：{}。房间数据还没补齐，请再执行一次「重新初始化房间模型」。", r.startup_error);
    }
    if !r.cleared {
        return "这一次在清掉旧数据之前就停了，原有的房间数据没有动。".into();
    }
    if r.state == "failed" {
        "房间数据已经清掉、没有补齐。处理好原因后再执行一次「重新初始化房间模型」；后端重启时也会自动补齐。".into()
    } else {
        "房间数据已经清掉、没有补齐。后端启动时会自动补齐；没有补上就再执行一次「重新初始化房间模型」。".into()
    }
}

/// 0 间房时的第一行：三个数。
pub fn room_funnel_text(f: &RoomFunnel, rule: Option<&RoomRule>) -> String {
    use crate::ui::format::thousands;
    let head = match rule.map(|r| r.room_noun.as_str()).filter(|s| !s.is_empty()) {
        Some(noun) => format!("候选 {noun} 节点"),
        None => "候选节点".to_string(),
    };
    format!("{head} {} 个 → 名称含关键字 {} 个 → 房间号合规 {} 个", thousands(f.candidates), thousands(f.keyword_hits), thousands(f.compliant))
}

/// 0 间房时的第二行：现行规则（节点类型、关键字、命名规则、层级）。
pub fn room_rule_text(r: &RoomRule) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !r.room_noun.is_empty() {
        parts.push(format!("节点类型 {}", r.room_noun));
    }
    if !r.key_words.is_empty() {
        parts.push(format!("名称含 {}", r.key_words.join(" 或 ")));
    }
    if !r.name_rule_text.is_empty() {
        parts.push(r.name_rule_text.clone());
    }
    if r.panel_depth > 0 {
        parts.push(format!("面板取房间节点下第 {} 层", r.panel_depth));
    }
    format!("现行规则：{}", parts.join("；"))
}

/// 房间卡片要显示的几行。网页那边的 `roomView`（web/build/c2-status.js）是同一套判断，改一边要改另一边。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoomView {
    /// 色调：`ok` / `busy` / `bad` / `warn` / `off`。
    pub tone: &'static str,
    /// 状态词：已就绪 / 初始化中 / 无房间 / 有缺口 / 未通过……
    pub badge: &'static str,
    pub headline: String,
    pub counts: String,
    /// 进行中时的「当前阶段：…」；不在进行中是空串。
    pub phase: String,
    /// 未通过 / 有缺口 / 不支持时的原因。
    pub error: String,
    /// 0 间房时的说明：三个数一行、现行规则一行。
    pub empty: Vec<String>,
    /// 最近一次回执：标题一行，清理 / 重新生成 / 重算各一行，没做成的再加一行原因。
    pub receipt: Vec<String>,
    /// 回执没做完时该怎么办；没有要说的是空串。
    pub hint: String,
    /// 提示用红色（失败）还是黄色（被中断）。
    pub hint_bad: bool,
}

pub fn room_view(b: &BackendHealth) -> RoomView {
    let status = b.room_status.as_str();
    let busy = b.room_busy();
    // 0 间房要说原因（不能只写「就绪 0 间房」）；老后端不报三个数，说不了，照原样显示
    let empty = !busy && b.room_rooms == 0 && matches!(status, "ready" | "degraded") && b.room_funnel.is_some();
    let (tone, badge) = if busy {
        ("busy", "初始化中")
    } else if empty && status == "ready" {
        ("off", "无房间")
    } else {
        let tone = match status {
            "ready" => "ok",
            "blocked" => "bad",
            "degraded" | "unsupported" => "warn",
            _ => "off",
        };
        (tone, room_status_word(status))
    };
    let phase_key = if b.room_edge_recompute_in_flight { "edge-recompute" } else { b.room_phase.as_str() };
    let phase_word = room_phase_label(phase_key);
    let progress = room_progress_text(phase_key, b.room_progress_done, b.room_progress_total);
    let headline = if busy {
        if phase_word.is_empty() {
            "初始化中".to_string()
        } else if progress.is_empty() {
            format!("初始化中 · {phase_word}")
        } else {
            format!("初始化中 · {phase_word} {} / {}", b.room_progress_done, b.room_progress_total)
        }
    } else if empty {
        "没有符合规则的房间".to_string()
    } else {
        room_headline(status, &b.room_phase, b.room_rooms)
    };
    let phase = if !busy || phase_word.is_empty() {
        String::new()
    } else if progress.is_empty() {
        format!("当前阶段：{phase_word}")
    } else {
        format!("当前阶段：{phase_word}，{progress}")
    };
    let mut error = if matches!(status, "blocked" | "degraded" | "unsupported" | "disabled") {
        if b.room_error.is_empty() { b.room_problems.first().cloned().unwrap_or_default() } else { b.room_error.clone() }
    } else {
        String::new()
    };
    let mut empty_lines = Vec::new();
    if empty && let Some(f) = b.room_funnel.as_ref() {
        empty_lines.push(room_funnel_text(f, b.room_rule.as_ref()));
        if let Some(rule) = b.room_rule.as_ref() {
            empty_lines.push(room_rule_text(rule));
        }
    }
    let mut receipt = Vec::new();
    let mut hint = String::new();
    let mut hint_bad = false;
    if let Some(r) = b.room_reinit.as_ref() {
        receipt.push(room_reinit_headline(r));
        for (label, text) in [("清理", &r.clear), ("重新生成", &r.generate), ("重算", &r.recompute)] {
            if !text.is_empty() {
                receipt.push(format!("{label}：{text}"));
            }
        }
        if matches!(r.state.as_str(), "failed" | "interrupted") && !r.error.is_empty() {
            // 未通过时的原因往往就是回执那一句的后半截：说的是一回事就只留回执那句
            if !error.is_empty() && r.error.contains(error.as_str()) {
                error.clear();
            }
            receipt.push(format!("原因：{}", r.error));
        }
        hint = room_reinit_hint(r);
        hint_bad = r.state == "failed";
    }
    RoomView {
        tone,
        badge,
        headline,
        counts: room_counts(b.room_rooms, b.room_panels_ready, b.room_panels_total),
        phase,
        error,
        empty: empty_lines,
        receipt,
        hint,
        hint_bad,
    }
}

/// 护栏线（待丙路在 `status -Json` 顶层给 `guard`）。0 = 没配。
#[derive(Clone, Copy, Debug, Default)]
pub struct Guard {
    pub min_commit_free_gb: f64,
    pub abort_commit_free_gb: f64,
    pub max_backend_gb: f64,
    pub min_disk_free_gb: f64,
}

#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "remote"), allow(dead_code))]
pub struct DriftItem {
    pub key: String,
    pub want: String,
    pub have: String,
}

/// 一次 `status -Json` 的结果。
#[derive(Clone, Debug)]
pub struct StackSnapshot {
    pub generated_at: SystemTime,
    pub elapsed_ms: u64,
    pub stack_version: String,
    pub first_run: bool,
    pub name: String,
    pub root: String,
    pub project: Option<ProjectInfo>,
    pub project_defaults: Option<ProjectInfo>,
    pub urls: Urls,
    pub lock: LockInfo,
    pub backend: Option<BackendHealth>,
    pub backend_config_generated: bool,
    #[cfg_attr(not(feature = "remote"), allow(dead_code))]
    pub drift: Vec<DriftItem>,
    pub guard: Guard,
    pub backend_exe_note: String,
    pub services: Vec<ServiceSnap>,
    /// 服务守护（规范 045）。只有报了 `watchdog.v1` 的代理给；直连、模拟数据、老代理都是 None，界面上守护的东西一样都不出：
    /// 老代理不自动重启，不能让人以为它会。
    pub watchdog: Option<Watchdog>,
}

impl StackSnapshot {
    /// 增量同步开没开：后端在跑时以它的 `queue_paused` 为准；后端不在就不知道（None）。
    pub fn increments_on(&self) -> Option<bool> {
        let up = self.svc(Svc::Backend).is_some_and(|b| b.state == SvcState::Ok);
        self.backend.as_ref().filter(|_| up).map(|b| !b.queue_paused)
    }
}

impl StackSnapshot {
    pub fn svc(&self, svc: Svc) -> Option<&ServiceSnap> {
        self.services.iter().find(|s| s.svc == svc)
    }
}

/// 快照里的 `watchdog` 一节：「自动重启」开关和每个服务的守护状态。
#[derive(Clone, Debug, Default)]
pub struct Watchdog {
    pub enabled: bool,
    pub services: Vec<SvcWatch>,
}

impl Watchdog {
    pub fn svc(&self, svc: Svc) -> Option<&SvcWatch> {
        self.services.iter().find(|w| w.svc == svc)
    }
}

/// 一个服务在守护眼里的状态。代理多出来的状态当 `Idle`：不说话总比说错强。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchState {
    Idle,
    /// 看到进程不在，还没连续够次数。
    Suspect,
    /// 要起，在等：别的任务、依赖、退避。
    Waiting,
    Restarting,
    /// 它依赖的服务是人停的：不起。
    Blocked,
    /// 窗口里自动重启的次数到顶了还是不行：不再起，等人处理。
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchResult {
    Running,
    Ok,
    Failed,
    /// 代理中途重启过，不知道。
    Unknown,
}

/// 守护的一次自动重启。
#[derive(Clone, Debug)]
pub struct WatchRestart {
    /// 交任务的时刻；认不出来是 None。
    pub at: Option<SystemTime>,
    /// 被关掉的那个进程号；守护没见过它有进程是 None。
    pub pid: Option<u32>,
    pub job_id: u64,
    pub result: WatchResult,
    /// 代理给的结果原话（「已起好」「退出码 1：…」）；任务还没结束是空串。
    pub result_text: String,
}

#[derive(Clone, Debug)]
pub struct SvcWatch {
    pub svc: Svc,
    pub state: WatchState,
    /// 代理说的原因（「进程不在（连续第 2 次）」「数据库停着，不自动重启后端」）；没什么好说的是空串。
    pub reason: String,
    pub paused: bool,
    pub paused_reason: String,
    pub last: Option<WatchRestart>,
}

/// 服务状态下面守护的那一句。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchLine {
    pub text: String,
    pub warn: bool,
    /// 悬停提示；空串就不挂。
    pub tip: String,
}

/// 规则和字同网页面板的 `watchdogLine`，只有说位置的话按桌面的样子写（开关在服务表右上角、菜单是 ⋮）。
/// `w` 是这个服务的守护状态，`enabled` 是开关，`s` 是这个服务的状态（看进程在不在、现在好没好）。None 就不出这一句。
/// 句子要短：状态格是定宽的，放不下就省略；原因、任务号、进程号、结果原话都在提示里。
pub fn watch_line(w: Option<&SvcWatch>, enabled: bool, s: Option<&ServiceSnap>) -> Option<WatchLine> {
    use crate::ui::format::{clock, date_clock};
    let line = |text: &str, warn: bool, tip: String| Some(WatchLine { text: text.to_string(), warn, tip });
    if !enabled {
        let gone = s.is_some_and(|s| {
            s.enabled && s.state == SvcState::Bad && if s.reason_code == ReasonCode::None { s.pid == 0 } else { s.reason_code == ReasonCode::NotRunning }
        });
        return if gone { line("自动重启关着", false, "自动重启关着，进程没了也不会自动起。手动启动它，或者打开服务表右上角的「自动重启」".into()) } else { None };
    }
    let w = w?;
    let word = |l: &WatchRestart| match l.result {
        WatchResult::Running => "进行中",
        WatchResult::Ok => "已起好",
        WatchResult::Failed => "没起来",
        WatchResult::Unknown => "结果不明",
    };
    let last_tip = w.last.as_ref().map(|l| {
        let full = if !l.result_text.is_empty() {
            l.result_text.as_str()
        } else if l.result == WatchResult::Unknown {
            "结果不明（代理中途重启过）"
        } else {
            word(l)
        };
        let at = l.at.map(|t| date_clock(t) + " ").unwrap_or_default();
        let pid = l.pid.map(|p| format!("进程 {p} 不在了，")).unwrap_or_default();
        format!("{at}{pid}自动重启（任务 #{}）：{full}", l.job_id)
    });
    if w.paused {
        let why = if w.paused_reason.is_empty() { "重启了几次还是不行" } else { w.paused_reason.as_str() };
        let then = last_tip.map(|t| format!("。最近一次：{t}")).unwrap_or_default();
        return line("自动重启已暂停", true, format!("{why}，不再替它自动重启。在右边的 ⋮ 菜单里点「恢复自动重启」，或者手动把它启动成功，就接着自动重启{then}"));
    }
    if w.state == WatchState::Blocked {
        // 代理的原话「数据库停着，不自动重启后端」：这一句写到「不自动重启」为止，整句放提示
        const CUT: &str = "不自动重启";
        let head = w.reason.find(CUT).map_or(w.reason.as_str(), |i| &w.reason[..i + CUT.len()]);
        let why = if w.reason.is_empty() { String::new() } else { format!("{}。", w.reason) };
        return line(if head.is_empty() { "依赖停着，不自动重启" } else { head }, true, format!("{why}它依赖的服务是手动停的，不替你起；先把那个服务启动起来"));
    }
    let doing = match w.state {
        WatchState::Suspect => "确认中",
        WatchState::Waiting => "等待中",
        WatchState::Restarting => "正在起",
        _ => "",
    };
    if !doing.is_empty() {
        return line(&format!("自动重启：{doing}"), false, w.reason.clone());
    }
    let l = w.last.as_ref()?;
    let at = l.at.map(|t| clock(t)[..5].to_string() + " ").unwrap_or_default();
    // 没起来只在服务还没好时标黄；后来手动起好了，这句就只是历史，正常下面挂黄字像是还有问题
    let warn = l.result == WatchResult::Failed && !s.is_some_and(|s| s.state == SvcState::Ok);
    line(&format!("{at}自动重启：{}", word(l)), warn, last_tip.unwrap_or_default())
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ProcMetric {
    pub cpu_pct: f64,
    pub mem_gb: f64,
}

#[derive(Clone, Debug, Default)]
pub struct DiskInfo {
    pub drive: String,
    pub free_gb: f64,
    pub total_gb: f64,
}

/// 面板自采的指标（真实现：GetProcessTimes / K32GetProcessMemoryInfo / GetDiskFreeSpaceExW / GlobalMemoryStatusEx）。
#[derive(Clone, Debug)]
pub struct MetricSample {
    pub at: Instant,
    pub per_svc: [Option<ProcMetric>; 4],
    pub disk: DiskInfo,
    pub sys_disk: DiskInfo,
    pub commit_free_gb: f64,
    pub mem_total_gb: f64,
    pub cores: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueState {
    Running,
    Queued,
    /// 重扫发现、等真实触发或空闲时消化的行；只有「增量任务」页的队列表列它，其余地方看 `BackendJobs::held`。
    Held,
}

#[derive(Clone, Debug)]
pub struct QueueRow {
    pub dbnum: u32,
    pub state: QueueState,
    pub intent: String,
    pub phase: String,
    pub since: SystemTime,
    pub extra: QueueRowExtra,
}

/// 队列一行里 Spec 041 加的格子，取值照后端 `GET /api/v1/queue` 的同名格子；后端没报的是空串 / `None` / 空表。
/// 字段与协议的 `QueueRowExtra` 一一对上（不带代理的旧面板不依赖协议 crate，所以这里另写一份）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueueRowExtra {
    /// 后端的任务号（协议里是 `QueueRow::task_id`）；不知道是空串。
    pub task_id: String,
    pub db_type: String,
    pub start_sesno: Option<i64>,
    pub end_sesno: Option<i64>,
    pub model_start_sesno: Option<i64>,
    /// `node_generate` / `manual` / `rollback` / `rescan` / `trigger`。
    pub source: String,
    pub waiting_on: Vec<u32>,
    /// `waiting_on` 里已经失败或停跑（出现在队列顶层 `blockers` 里）的库号。
    pub waiting_on_blocked: Vec<u32>,
    pub origin_refno: String,
    /// `node_generate` / `essential`（Meta 库首载）/ `prerequisite`：队列暂停时照样出队。
    pub pause_release: String,
    pub prerequisites: Option<PrereqProgress>,
    pub progress: Option<RowProgress>,
    /// 排着的行在等库连接（Spec 043）：后端的派发门关着；被暂停挡着的没有。
    pub waiting_on_link: Option<LinkWaitRow>,
}

/// 排着的行在等库连接的哪一步（Spec 043）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkWaitRow {
    /// `unknown`（启动后还没探到）/ `down`（断着）/ `settling`（刚恢复，等落定）。
    pub reason: String,
    /// 断开或恢复的时刻（RFC 3339）。
    pub since: Option<String>,
    /// 落定的时刻，只有 `settling` 有。
    pub until: Option<String>,
}

/// 在跑那一行的入库进度。总数还没出来时只有已完成的数。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowProgress {
    /// 后端的步骤名（`ingest_and_generate` …）。
    pub stage: String,
    pub started_at: Option<String>,
    pub data_done: Option<u64>,
    pub data_total: Option<u64>,
    /// 目录依赖已写成 / 总数（事务笔数），后端只在总数定下后报。
    pub dependency_done: Option<u64>,
    pub dependency_total: Option<u64>,
    pub units_done: Option<u64>,
    pub units_total: Option<u64>,
    pub units_failed: Option<u64>,
}

/// 节点带出的库带上的系统库走到哪了。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrereqProgress {
    pub total: u32,
    pub done: u32,
    pub failed: u32,
    pub running_dbnum: Option<u32>,
}

/// 后端 `DataPhase`：库的数据阶段，不是任务步骤名。桌面任务行不拿它当步骤展示。
pub fn is_data_phase(s: &str) -> bool {
    matches!(s, "system" | "catalog" | "design")
}

/// 后端步骤名 → 中文，对齐网页 `qStageWord`。认不出的原样返回。
pub fn stage_word(stage: &str) -> &str {
    match stage {
        "data_parse" | "write_marker" => "开始",
        "model_plan" => "排模型",
        "identity_check" => "复核",
        "wipe_reinit" => "清库",
        "initial_load" | "ingest_and_generate" => "解析保存与模型生成",
        "dependency_index" | "dependency_closure" | "dependency_write" => "目录依赖",
        "drain_lanes" | "durable_pending" => "等待写入完成",
        "verify" => "核对",
        "task_end" => "收尾提交",
        "rooms" | "rooms_after" | "room_reference" | "room_calculator" | "room_alignment" => "算房间",
        "resolve_window" => "定会话窗口",
        "collect_window" => "收集变更",
        "stage_apply" => "暂存应用",
        "commit_reconcile" => "提交对账",
        "model_increment" => "模型增量",
        "model_generate" | "units" | "generation" => "生成模型",
        "side_actions" => "位姿 / 删除 / 级联",
        "pre_generation" => "准备生成模型",
        "post_generation_aabb" => "更新包围盒",
        "equip_derived" => "算设备派生量",
        "mdb_reload" => "重读 MDB 声明",
        "commit" => "写回",
        other => other,
    }
}

impl QueueState {
    /// 桌面版任务行上的状态字（挂起的在桌面版叫「积压」，与磁贴、任务单的口径一致）。
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "在跑",
            Self::Queued => "排队",
            Self::Held => "积压",
        }
    }
}

impl QueueRow {
    /// 桌面版任务行在阶段名那一格写什么。
    ///
    /// 前置库已经失败停跑优先；其次是等库连接、进度摘要、非数据阶段的阶段名（模拟数据里的
    /// 「解析」「生成模型」仍原样）、等着的系统库；都没有就写状态字。`system` / `catalog` / `design`
    /// 是数据阶段，不当步骤名。
    pub fn status_text(&self) -> String {
        if !self.extra.waiting_on_blocked.is_empty() {
            return format!("前置库 {} 失败停跑", join_dbnums(&self.extra.waiting_on_blocked));
        }
        if let Some(wait) = &self.extra.waiting_on_link {
            return wait.text();
        }
        if let Some(s) = self.extra.progress.as_ref().map(RowProgress::brief).filter(|s| !s.is_empty()) {
            return s;
        }
        if !self.phase.is_empty() && !is_data_phase(&self.phase) {
            return self.phase.clone();
        }
        if !self.extra.waiting_on.is_empty() {
            return format!("等系统库 {}", join_dbnums(&self.extra.waiting_on));
        }
        self.state.label().to_string()
    }
}

fn join_dbnums(ids: &[u32]) -> String {
    ids.iter().map(|n| n.to_string()).collect::<Vec<_>>().join("、")
}

impl LinkWaitRow {
    /// 「等库连接恢复（自 10:02:13）」/「库连接刚恢复，10:05:13 落定后开工」/「等库连接（还没探到）」。
    /// 时刻读不出来就不写时刻。
    pub fn text(&self) -> String {
        let at = |s: &Option<String>| s.as_deref().and_then(crate::data::parse_iso).map(crate::ui::format::clock);
        match self.reason.as_str() {
            "down" => match at(&self.since) {
                Some(t) => format!("等库连接恢复（自 {t}）"),
                None => "等库连接恢复".into(),
            },
            "settling" => match at(&self.until) {
                Some(t) => format!("库连接刚恢复，{t} 落定后开工"),
                None => "库连接刚恢复，等落定".into(),
            },
            _ => "等库连接（还没探到）".into(),
        }
    }
}

impl RowProgress {
    /// 一句话的进度：「解析保存 75% · 目录依赖 3 / 68 笔 · 模型 61% · 失败 2」。没有总数的只写已完成的数
    /// （「已存 12,000」），数据还是 0 而步骤在解析保存时写「解析中」；目录依赖没有总数就不写；百分比向下取整、
    /// 不超过 100%。什么数都没有、但有步骤名时写中文步骤（「收集变更」）；步骤名也空才是空串。
    pub fn brief(&self) -> String {
        use crate::ui::format::thousands;
        let pct = |done: u64, total: u64| format!("{}%", done.min(total) * 100 / total);
        let mut parts = Vec::new();
        match (self.data_done, self.data_total) {
            (Some(0) | None, _) if self.stage == "ingest_and_generate" => parts.push("解析中".to_string()),
            (Some(d), Some(t)) if t > 0 => parts.push(format!("解析保存 {}", pct(d, t))),
            (Some(d), _) => parts.push(format!("已存 {}", thousands(d))),
            _ => {}
        }
        if let (Some(d), Some(t)) = (self.dependency_done, self.dependency_total.filter(|t| *t > 0)) {
            parts.push(format!("目录依赖 {} / {} 笔", thousands(d.min(t)), thousands(t)));
        }
        match (self.units_done, self.units_total) {
            (Some(d), Some(t)) if t > 0 => parts.push(format!("模型 {}", pct(d, t))),
            (Some(d), _) => parts.push(format!("模型 {}", thousands(d))),
            _ => {}
        }
        if let Some(n) = self.units_failed.filter(|n| *n > 0) {
            parts.push(format!("失败 {n}"));
        }
        let text = parts.join(" · ");
        if text.is_empty() && !self.stage.is_empty() { stage_word(&self.stage).to_string() } else { text }
    }
}

/// 近 24 小时做完的一个数据任务。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DoneRow {
    pub task_id: String,
    pub dbnum: u32,
    pub ok: bool,
    pub data_applied: Option<bool>,
    pub intent: String,
    pub start_sesno: Option<i64>,
    pub end_sesno: Option<i64>,
    pub at: Option<SystemTime>,
    pub ms: Option<u64>,
    pub note: String,
}

#[derive(Clone, Debug)]
pub struct FailureRow {
    pub at: SystemTime,
    pub dbnum: u32,
    pub message: String,
    /// 后端失败记录的 `id`，二进制 Hex 排查按它打开那一条；老记录和队列停滞没有。
    pub id: Option<String>,
}

/// 后端任务的摘要（真实现：/api/v1/queue、/api/v1/tasks、/api/v1/batch-failures、/api/v1/health）。
#[derive(Clone, Debug)]
pub struct BackendJobs {
    pub at: Instant,
    pub paused: bool,
    pub rows: Vec<QueueRow>,
    pub held: u32,
    /// 新的在前（后端 `/api/v1/batch-failures` 的次序）。
    pub failures_24h: Vec<FailureRow>,
    #[cfg_attr(not(feature = "remote"), allow(dead_code))]
    pub upgrade: Option<(u32, u32)>,
    /// 近 24 小时做完的数据任务与件数（Spec 041）。没读到任务列表时是空 / `None`。
    pub recent: Vec<DoneRow>,
    /// （没失败的, 失败的）
    pub done_24h: Option<(u32, u32)>,
}

impl BackendJobs {
    pub fn running(&self) -> usize {
        self.rows.iter().filter(|r| r.state == QueueState::Running).count()
    }
    pub fn queued(&self) -> usize {
        self.rows.iter().filter(|r| r.state == QueueState::Queued).count()
    }

    /// 近 24 小时失败条数：落盘失败账和任务列表里的失败数取较大的那个。
    /// 后端重启后 `done_24h` 的失败数会变小，落盘账还在，两边用同一个数才不会打架。
    pub fn failure_count_24h(&self) -> usize {
        self.failures_24h.len().max(self.done_24h.map_or(0, |(_, f)| f as usize))
    }
}

#[derive(Clone, Debug)]
pub struct DoctorProblem {
    pub what: String,
    pub checked: String,
    pub result: String,
    pub next: String,
    /// 对应 stack.toml 的键，如 `project.e3d_root`；没有就是空串。
    pub field: String,
}

#[derive(Clone, Debug)]
pub struct DoctorReport {
    pub can_start: bool,
    pub problems: Vec<DoctorProblem>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ProjectForm {
    pub e3d_root: String,
    pub name: String,
    pub dir: String,
    pub code: String,
    pub e3d_version: String,
    pub mdb: String,
}

#[derive(Clone, Debug, Default)]
pub struct DbnumRow {
    pub dbnum: u32,
    pub initialized: bool,
    /// DESI / ISOD …
    pub db_type: String,
    /// 这个库 WORLD 下的根（SITE / APPLDW）的名字，取前两个；没有就是空串。
    pub name: String,
    pub file_size: u64,
    /// 已生成的件数（库里 `inst_relate` 按库号数）；数不出来是 None。
    pub pieces: Option<u64>,
    pub model_verdict: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    Up,
    Down,
    Start(Svc),
    Stop(Svc),
    Restart(Svc),
    Init,
    Doctor,
    Configure,
    Update,
    /// 自动升级（设计 4.6）：把会话里传好的文件换上去。
    #[cfg_attr(not(feature = "remote"), allow(dead_code))]
    Upgrade,
    /// 回到上一版。
    #[cfg_attr(not(feature = "remote"), allow(dead_code))]
    Rollback,
    /// 换代理自己的 exe。
    #[cfg_attr(not(feature = "remote"), allow(dead_code))]
    UpgradeAgent,
    /// 重新初始化房间参照模型。
    RebuildRooms,
    /// 重新初始化必备数据（Meta 库，ADR-108）。
    ReinitMeta,
}

impl JobKind {
    pub fn label(self) -> String {
        match self {
            JobKind::Up => "一键启动".into(),
            JobKind::Down => "全部停止".into(),
            JobKind::Start(s) => format!("启动{}", s.title()),
            JobKind::Stop(s) => format!("停止{}", s.title()),
            JobKind::Restart(s) => format!("重启{}", s.title()),
            JobKind::Init => "生成模型".into(),
            JobKind::Doctor => "自检".into(),
            JobKind::Configure => "保存配置".into(),
            JobKind::Update => "增量更新".into(),
            JobKind::Upgrade => "升级".into(),
            JobKind::Rollback => "回到上一版".into(),
            JobKind::UpgradeAgent => "升级代理".into(),
            JobKind::RebuildRooms => "重新初始化房间模型".into(),
            JobKind::ReinitMeta => "重新初始化必备数据".into(),
        }
    }

    /// 起停类任务：期间顶栏显示进度。
    pub fn is_lifecycle(self) -> bool {
        matches!(self, JobKind::Up | JobKind::Down | JobKind::Start(_) | JobKind::Stop(_) | JobKind::Restart(_))
    }

    pub fn is_stopping(self) -> bool {
        matches!(self, JobKind::Down | JobKind::Stop(_))
    }
}

/// 「重新初始化房间模型」结束时弹的提示：`(做成了没有, 标题, 正文)`。
/// 结果句自己就是完整的一句（「重新初始化完成：…」「重新初始化失败：…」「重新初始化被中断。…」），原样当正文；
/// 这个任务不是一个进程，退出码只是成败的记号，有结果句时不写进提示。做成了（含 0 间房）按成功弹，和网页面板一致。
pub fn rebuild_rooms_notice(code: i32, message: &str) -> (bool, String, String) {
    let label = JobKind::RebuildRooms.label();
    let message = message.trim();
    if code == 0 {
        (true, label, if message.is_empty() { "重新初始化完成".to_string() } else { message.to_string() })
    } else {
        (false, format!("{label}没完成"), if message.is_empty() { format!("退出码 {code}") } else { message.to_string() })
    }
}

/// 只有模拟实现会发：一次性灌入过去 15 分钟的历史（真实现的历史从面板打开时开始攒）。
#[derive(Clone, Debug)]
pub struct HistorySeed {
    /// 每个服务按时间先后的（多久以前, 状态）。
    pub states: [Vec<(Duration, SvcState)>; 4],
    /// 每 5 秒一点、从 15 分钟前到现在；None = 当时没有进程。
    pub cpu: [Vec<Option<f64>>; 4],
    pub mem: [Vec<Option<f64>>; 4],
    pub disk: Vec<f64>,
    pub commit: Vec<f64>,
    pub queue: Vec<f64>,
}

impl HistorySeed {
    /// 清空历史（切到「未配置」「已停止」这类场景时用，免得上一个场景的刻度留在屏幕上）。
    pub fn empty() -> Self {
        Self { states: Default::default(), cpu: Default::default(), mem: Default::default(), disk: Vec::new(), commit: Vec::new(), queue: Vec::new() }
    }
}

#[test]
fn rs_forward_display_reason_keeps_fallback_details() {
    let read = RsForwardUsersRead::ok("pdms", vec![], "未连接\u{666e}\u{534e}人员库，已回退 PDMS 用户列表");
    assert_eq!(read.display_reason(), "未连接布置平台人员库，已回退 PDMS 用户列表");
    let err = RsForwardUsersRead::unavailable("error", "\u{666e}\u{534e}平台连接超时");
    assert_eq!(err.display_reason(), "布置平台连接超时");
}

#[cfg(test)]
mod room_tests {
    use super::*;

    fn ready(rooms: u32, panels: u32) -> BackendHealth {
        BackendHealth { room_status: "ready".into(), room_rooms: rooms, room_panels_ready: panels, room_panels_total: panels, ..Default::default() }
    }

    fn receipt(state: &str) -> RoomReinit {
        RoomReinit {
            state: state.into(),
            stage: "done".into(),
            started_at: "2026-11-18T14:58:39.647022500+08:00".into(),
            finished_at: "2026-11-18T15:01:21.489487900+08:00".into(),
            duration_ms: Some(161_842),
            cleared: true,
            clear: "房间关系 63,632 行".into(),
            generate: "215 间房、230 块面板".into(),
            recompute: "29 个库：成功 29、失败 0".into(),
            rooms: Some(215),
            panels: Some(230),
            libraries: Some(29),
            ..Default::default()
        }
    }

    #[test]
    fn receipt_clock_and_duration_texts() {
        assert_eq!(room_clock("2026-11-18T15:01:21.489487900+08:00"), "11-18 15:01");
        assert_eq!(room_clock("不是时刻"), "不是时刻");
        assert_eq!(room_clock(""), "");
        assert_eq!(room_took("用时", 348), "用时不到 1 秒");
        assert_eq!(room_took("用时", 161_842), "用时 2 分 41 秒");
        assert_eq!(room_progress_text("edge-recompute", 24, 29), "24 / 29 个库");
        assert_eq!(room_progress_text("panel-generate", 3, 230), "3 / 230 块");
        assert_eq!(room_progress_text("clear", 1, 2), "", "清理阶段不报数");
        assert_eq!(room_progress_text("edge-recompute", 0, 0), "", "还没有总数");
        assert_eq!(room_phase_label("clear"), "清理旧数据");
        assert_eq!(room_phase_label("panel-generate"), "重新生成面板");
    }

    #[test]
    fn receipt_headline_and_hint_follow_the_outcome() {
        let ok = receipt("succeeded");
        assert_eq!(room_reinit_result(&ok), "215 间房、230 块面板、重算 29 个库、用时 2 分 41 秒");
        assert_eq!(room_reinit_headline(&ok), "上次重新初始化：11-18 15:01 完成，215 间房、230 块面板、重算 29 个库、用时 2 分 41 秒");
        assert_eq!(room_reinit_hint(&ok), "");

        // 重启后补齐：用时取补齐那一节的；只补收尾的不写「重算 0 个库」
        let mut done = receipt("completed_at_startup");
        done.duration_ms = None;
        done.startup_action = "recompute".into();
        done.startup_duration_ms = Some(155_479);
        assert_eq!(room_reinit_result(&done), "215 间房、230 块面板、重算 29 个库、重启后补齐用时 2 分 35 秒");
        assert!(room_reinit_headline(&done).starts_with("上次重新初始化：中途被中断，后端重启后已补齐（11-18 15:01 完成）"));
        done.startup_action = "finish-only".into();
        done.startup_duration_ms = Some(348);
        done.libraries = Some(0);
        assert_eq!(room_reinit_result(&done), "215 间房、230 块面板、逐库重算在中断前已做完、重启后补齐用时不到 1 秒");

        let mut failed = receipt("failed");
        failed.stage = "source-snapshot".into();
        failed.error = "读文件侧房间分组失败".into();
        assert_eq!(room_reinit_headline(&failed), "上次重新初始化失败（11-18 14:58 开始，停在「读取房间数据」）");
        assert!(room_reinit_hint(&failed).contains("已经清掉、没有补齐") && room_reinit_hint(&failed).contains("处理好原因"));
        failed.cleared = false;
        assert_eq!(room_reinit_hint(&failed), "这一次在清掉旧数据之前就停了，原有的房间数据没有动。");

        let mut cut = receipt("interrupted");
        cut.stage = "clear".into();
        cut.duration_ms = None;
        assert_eq!(room_reinit_headline(&cut), "上次重新初始化被中断（11-18 14:58 开始）", "被中断的不写停在哪一步");
        assert!(room_reinit_hint(&cut).contains("后端启动时会自动补齐"));
        assert!(!cut.in_progress());
        // 补齐开了张、还没结果：算进行中，不再提示「再执行一次」
        cut.startup_action = "recompute".into();
        assert!(cut.completing() && cut.in_progress());
        assert_eq!(room_reinit_headline(&cut), "上次重新初始化被中断（11-18 14:58 开始），后端重启后正在补齐");
        assert_eq!(room_reinit_hint(&cut), "");
        // 补齐没做成：不算进行中，点名原因
        cut.startup_error = "7997 没算成".into();
        cut.startup_duration_ms = Some(900);
        assert!(!cut.completing());
        assert!(room_reinit_hint(&cut).starts_with("后端重启后的补齐没做成：7997 没算成"));
    }

    #[test]
    fn busy_wins_over_ready_in_the_room_view() {
        // 逐库重算在飞：状态写着 ready 也按初始化中显示，带 x / y
        let mut b = ready(215, 230);
        b.room_edge_recompute_in_flight = true;
        b.room_phase = "edge-recompute".into();
        b.room_progress_done = 24;
        b.room_progress_total = 29;
        let v = room_view(&b);
        assert_eq!((v.tone, v.badge), ("busy", "初始化中"));
        assert_eq!(v.headline, "初始化中 · 重算房间关系 24 / 29");
        assert_eq!(v.phase, "当前阶段：重算房间关系，24 / 29 个库");

        // 回执还在进行中：模型刚装好、重算还没开始的那一下，也不能显示已就绪
        let mut b = ready(215, 230);
        b.room_phase = "mesh-warm".into();
        b.room_reinit = Some(RoomReinit { state: "running".into(), stage: "mesh-warm".into(), started_at: "2026-11-18T15:59:28.867+08:00".into(), ..Default::default() });
        let v = room_view(&b);
        assert_eq!((v.tone, v.badge, v.headline.as_str()), ("busy", "初始化中", "初始化中 · 预热网格"));
        assert_eq!(v.receipt, vec!["重新初始化进行中（11-18 15:59 开始）".to_string()]);
        assert!(b.room_busy());

        // 清理阶段：没有数
        let mut b = ready(0, 0);
        b.room_status = "loading".into();
        b.room_phase = "clear".into();
        let v = room_view(&b);
        assert_eq!((v.headline.as_str(), v.phase.as_str()), ("初始化中 · 清理旧数据", "当前阶段：清理旧数据"));

        // 重启后补齐中
        let mut b = ready(215, 230);
        let mut cut = receipt("interrupted");
        cut.startup_action = "recompute".into();
        cut.duration_ms = None;
        b.room_reinit = Some(cut);
        let v = room_view(&b);
        assert_eq!((v.tone, v.hint.as_str()), ("busy", ""));
        assert!(v.receipt[0].ends_with("后端重启后正在补齐"));
    }

    #[test]
    fn zero_rooms_are_explained_and_old_backends_look_as_before() {
        let mut b = ready(0, 0);
        b.room_funnel = Some(RoomFunnel { candidates: 7339, keyword_hits: 0, compliant: 0 });
        b.room_rule = Some(RoomRule { room_noun: "FRMW".into(), panel_depth: 2, key_words: vec!["-ZZ".into()], extract_rule: None, name_rule: Some(r"^[A-Z]\d{3}$".into()), name_rule_text: "房间号须为 1 位大写字母加 3 位数字，如 R972".into() });
        let v = room_view(&b);
        assert_eq!((v.tone, v.badge, v.headline.as_str()), ("off", "无房间", "没有符合规则的房间"));
        assert_eq!(
            v.empty,
            vec![
                "候选 FRMW 节点 7,339 个 → 名称含关键字 0 个 → 房间号合规 0 个".to_string(),
                "现行规则：节点类型 FRMW；名称含 -ZZ；房间号须为 1 位大写字母加 3 位数字，如 R972；面板取房间节点下第 2 层".to_string(),
            ]
        );

        // 老后端：没有三个数、没有回执，显示和以前一样
        let v = room_view(&ready(0, 0));
        assert_eq!((v.tone, v.badge, v.headline.as_str(), v.counts.as_str()), ("ok", "已就绪", "就绪 0 间房", "0 间房 · 0/0 块面板"));
        assert!(v.empty.is_empty() && v.receipt.is_empty() && v.hint.is_empty() && v.phase.is_empty());
        let v = room_view(&ready(12, 40));
        assert_eq!((v.tone, v.headline.as_str()), ("ok", "就绪 12 间房"));
    }

    #[test]
    fn failed_receipt_shows_reason_once_and_a_hint() {
        let mut b = BackendHealth { room_status: "blocked".into(), room_error: "读文件侧房间分组失败".into(), ..Default::default() };
        let mut failed = receipt("failed");
        failed.stage = "source-snapshot".into();
        failed.generate.clear();
        failed.recompute.clear();
        failed.error = "重新生成房间模型失败：读文件侧房间分组失败".into();
        b.room_reinit = Some(failed);
        let v = room_view(&b);
        assert_eq!((v.tone, v.badge), ("bad", "未通过"));
        assert_eq!(v.error, "", "回执那句已经含着这个原因，不重复");
        assert_eq!(
            v.receipt,
            vec![
                "上次重新初始化失败（11-18 14:58 开始，停在「读取房间数据」）".to_string(),
                "清理：房间关系 63,632 行".to_string(),
                "原因：重新生成房间模型失败：读文件侧房间分组失败".to_string(),
            ]
        );
        assert!(v.hint_bad && v.hint.contains("再执行一次"));

        // 原因不是一回事：两句都留
        b.room_error = "空间树写失败".into();
        assert_eq!(room_view(&b).error, "空间树写失败");
    }

    #[test]
    fn rebuild_notice_reports_a_finished_run_as_success() {
        let done = "重新初始化完成：215 间房、230 块面板、重算 29 个库、用时 2 分 41 秒";
        assert_eq!(rebuild_rooms_notice(0, done), (true, "重新初始化房间模型".to_string(), done.to_string()));
        // 0 间房也是做成了：为什么是 0 间在详情的房间一节里说
        let none = "重新初始化完成：0 间房、0 块面板、用时 12 秒";
        assert_eq!(rebuild_rooms_notice(0, none), (true, "重新初始化房间模型".to_string(), none.to_string()));
        // 没有结果句（老后端）：给一句平的
        assert_eq!(rebuild_rooms_notice(0, "  "), (true, "重新初始化房间模型".to_string(), "重新初始化完成".to_string()));
    }

    #[test]
    fn rebuild_notice_keeps_the_failure_sentence_without_exit_code() {
        let title = "重新初始化房间模型没完成".to_string();
        let failed = "重新初始化失败：重新生成房间模型失败：读文件侧房间分组失败。房间数据已经清掉、没有补齐。";
        assert_eq!(rebuild_rooms_notice(1, failed), (false, title.clone(), failed.to_string()));
        let refused = "后端没在跑，先一键启动。";
        assert_eq!(rebuild_rooms_notice(1, refused), (false, title.clone(), refused.to_string()));
        // 什么话都没有时才报退出码
        assert_eq!(rebuild_rooms_notice(1, ""), (false, title, "退出码 1".to_string()));
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    fn row(progress: Option<RowProgress>) -> QueueRow {
        let extra = QueueRowExtra { progress, ..Default::default() };
        QueueRow { dbnum: 7997, state: QueueState::Running, intent: "初始化".into(), phase: "design".into(), since: SystemTime::now(), extra }
    }

    /// 桌面版任务行的进度文字：两组数、只有一组、没有总数、解析中、没有格子；百分比不超过 100%。
    #[test]
    fn progress_brief_covers_the_shapes() {
        let both = RowProgress {
            stage: "ingest_and_generate".into(),
            data_done: Some(127_564),
            data_total: Some(170_086),
            units_done: Some(4_131),
            units_total: Some(6_772),
            units_failed: Some(2),
            ..Default::default()
        };
        assert_eq!(row(Some(both.clone())).status_text(), "解析保存 74% · 模型 61% · 失败 2", "74.9997% 向下取整");
        let units_only = RowProgress { stage: "model_generate".into(), units_done: Some(37), units_total: Some(412), ..Default::default() };
        assert_eq!(units_only.brief(), "模型 8%");
        let no_totals = RowProgress { stage: "drain_lanes".into(), data_done: Some(12_000), units_done: Some(40), ..Default::default() };
        assert_eq!(no_totals.brief(), "已存 12,000 · 模型 40");
        let parsing = RowProgress { data_done: Some(0), data_total: Some(170_086), units_done: Some(900), units_total: Some(6_772), ..both.clone() };
        assert_eq!(parsing.brief(), "解析中 · 模型 13% · 失败 2");
        let over = RowProgress { data_done: Some(171_000), units_done: Some(7_000), units_failed: None, ..both };
        assert_eq!(over.brief(), "解析保存 100% · 模型 100%");
        assert_eq!(row(None).status_text(), "在跑", "design 是数据阶段，不当步骤名");
        assert_eq!(row(Some(RowProgress::default())).status_text(), "在跑");
        assert_eq!(RowProgress { stage: "collect_window".into(), ..Default::default() }.brief(), "收集变更");
        assert_eq!(RowProgress { stage: "stage_apply".into(), ..Default::default() }.brief(), "暂存应用");
        assert_eq!(RowProgress { stage: "commit_reconcile".into(), ..Default::default() }.brief(), "提交对账");
        assert_eq!(stage_word("not_a_stage"), "not_a_stage");
        let mut named = row(None);
        named.phase = "解析".into();
        assert_eq!(named.status_text(), "解析", "模拟数据里的中文阶段名照旧");
        named.phase = "生成模型".into();
        assert_eq!(named.status_text(), "生成模型");
        let mut blocked = row(None);
        blocked.extra.waiting_on_blocked = vec![1112, 8000];
        assert_eq!(blocked.status_text(), "前置库 1112、8000 失败停跑");
        let mut waiting = row(None);
        waiting.phase = "catalog".into();
        waiting.extra.waiting_on = vec![24381];
        assert_eq!(waiting.status_text(), "等系统库 24381");
        assert_eq!([QueueState::Running, QueueState::Queued, QueueState::Held].map(QueueState::label), ["在跑", "排队", "积压"]);
    }

    /// Spec 043：目录依赖有总数才写「a / b 笔」，放在解析保存与模型之间，分子不超过分母；只有分子时不写。
    #[test]
    fn the_dependency_segment_reads_as_transactions() {
        let dep = RowProgress {
            stage: "dependency_write".into(),
            data_done: Some(42_252),
            data_total: Some(42_252),
            dependency_done: Some(3),
            dependency_total: Some(1_068),
            units_done: Some(2_784),
            units_total: Some(6_217),
            ..Default::default()
        };
        assert_eq!(dep.brief(), "解析保存 100% · 目录依赖 3 / 1,068 笔 · 模型 44%");
        let over = RowProgress { dependency_done: Some(1_070), ..dep.clone() };
        assert!(over.brief().contains("目录依赖 1,068 / 1,068 笔"), "{}", over.brief());
        let no_total = RowProgress { dependency_total: None, ..dep };
        assert_eq!(no_total.brief(), "解析保存 100% · 模型 44%");
        let zero = RowProgress { dependency_done: Some(0), dependency_total: Some(0), ..no_total };
        assert_eq!(zero.brief(), "解析保存 100% · 模型 44%", "总数为 0：不写");
    }

    /// Spec 043：排着的行在等库连接时，任务行那一格写在等什么；时刻读不出来就不写时刻。
    #[test]
    fn a_row_waiting_on_the_link_says_what_it_waits_for() {
        use crate::ui::format::{clock, iso};
        let down_at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_795_140_000);
        let settled_at = down_at + std::time::Duration::from_secs(180);
        let waiting = |reason: &str, since: Option<String>, until: Option<String>| {
            let mut queued = row(None);
            queued.state = QueueState::Queued;
            queued.extra.waiting_on_link = Some(LinkWaitRow { reason: reason.into(), since, until });
            queued.status_text()
        };
        assert_eq!(waiting("down", Some(iso(down_at)), None), format!("等库连接恢复（自 {}）", clock(down_at)));
        assert_eq!(waiting("down", None, None), "等库连接恢复");
        assert_eq!(
            waiting("settling", Some(iso(down_at)), Some(iso(settled_at))),
            format!("库连接刚恢复，{} 落定后开工", clock(settled_at))
        );
        assert_eq!(waiting("settling", None, Some("不是时刻".into())), "库连接刚恢复，等落定");
        assert_eq!(waiting("unknown", None, None), "等库连接（还没探到）");
    }
}

#[cfg(test)]
mod watch_tests {
    use super::*;
    use crate::ui::format::{clock, date_clock};

    fn at() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_795_255_923)
    }

    fn svc(state: SvcState, reason_code: ReasonCode, pid: u32) -> ServiceSnap {
        ServiceSnap {
            svc: Svc::RsServer,
            enabled: true,
            state,
            reason_code,
            reason: String::new(),
            checked: String::new(),
            next: String::new(),
            port: 9098,
            pid,
            ours: pid != 0,
            started_at: None,
            version: String::new(),
            log: String::new(),
        }
    }

    fn watch(state: WatchState, reason: &str, last: Option<WatchRestart>) -> SvcWatch {
        SvcWatch { svc: Svc::RsServer, state, reason: reason.into(), paused: false, paused_reason: String::new(), last }
    }

    fn restart(result: WatchResult, text: &str) -> Option<WatchRestart> {
        Some(WatchRestart { at: Some(at()), pid: Some(12347), job_id: 61, result, result_text: text.into() })
    }

    fn shown(l: Option<WatchLine>) -> String {
        l.map(|l| format!("{}|{}", l.text, if l.warn { "warn" } else { "" })).unwrap_or_default()
    }

    fn tip(l: Option<WatchLine>) -> String {
        l.map(|l| l.tip).unwrap_or_default()
    }

    #[test]
    fn switch_off_only_speaks_when_the_process_is_gone() {
        let gone = svc(SvcState::Bad, ReasonCode::NotRunning, 0);
        assert_eq!(shown(watch_line(None, false, Some(&gone))), "自动重启关着|");
        assert_eq!(tip(watch_line(None, false, Some(&gone))), "自动重启关着，进程没了也不会自动起。手动启动它，或者打开服务表右上角的「自动重启」");
        assert_eq!(shown(watch_line(None, false, Some(&svc(SvcState::Bad, ReasonCode::None, 0)))), "自动重启关着|", "没有原因代号时看进程号");
        assert_eq!(shown(watch_line(None, false, Some(&svc(SvcState::Bad, ReasonCode::None, 4242)))), "", "进程在、只是检查没过：守护本来就不管");
        assert_eq!(shown(watch_line(None, false, Some(&svc(SvcState::Bad, ReasonCode::HealthFailed, 0)))), "");
        assert_eq!(shown(watch_line(None, false, Some(&svc(SvcState::Ok, ReasonCode::None, 4242)))), "");
        let off = ServiceSnap { enabled: false, ..gone.clone() };
        assert_eq!(shown(watch_line(None, false, Some(&off))), "", "没启用的服务不说");
        let paused = SvcWatch { paused: true, ..watch(WatchState::Paused, "", None) };
        assert_eq!(shown(watch_line(Some(&paused), false, Some(&svc(SvcState::Ok, ReasonCode::None, 4242)))), "", "开关关着时不说暂停");
    }

    #[test]
    fn paused_is_short_and_amber_with_the_details_in_the_tip() {
        let gone = svc(SvcState::Bad, ReasonCode::NotRunning, 0);
        let paused = SvcWatch {
            paused: true,
            paused_reason: "10 分钟里自动重启了 3 次还是不行".into(),
            ..watch(WatchState::Paused, "", restart(WatchResult::Failed, "退出码 1：没起来"))
        };
        assert_eq!(shown(watch_line(Some(&paused), true, Some(&gone))), "自动重启已暂停|warn");
        assert_eq!(
            tip(watch_line(Some(&paused), true, Some(&gone))),
            format!(
                "10 分钟里自动重启了 3 次还是不行，不再替它自动重启。在右边的 ⋮ 菜单里点「恢复自动重启」，或者手动把它启动成功，就接着自动重启。最近一次：{} 进程 12347 不在了，自动重启（任务 #61）：退出码 1：没起来",
                date_clock(at())
            )
        );
        let bare = SvcWatch { paused: true, ..watch(WatchState::Paused, "", None) };
        assert_eq!(
            tip(watch_line(Some(&bare), true, Some(&gone))),
            "重启了几次还是不行，不再替它自动重启。在右边的 ⋮ 菜单里点「恢复自动重启」，或者手动把它启动成功，就接着自动重启",
            "没有原因、没有最近一次：只说怎么办"
        );
    }

    #[test]
    fn blocked_keeps_the_head_of_the_agents_sentence() {
        let db = watch(WatchState::Blocked, "数据库停着，不自动重启后端", None);
        assert_eq!(shown(watch_line(Some(&db), true, None)), "数据库停着，不自动重启|warn");
        assert_eq!(tip(watch_line(Some(&db), true, None)), "数据库停着，不自动重启后端。它依赖的服务是手动停的，不替你起；先把那个服务启动起来");
        let bare = watch(WatchState::Blocked, "", None);
        assert_eq!(shown(watch_line(Some(&bare), true, None)), "依赖停着，不自动重启|warn");
        assert_eq!(tip(watch_line(Some(&bare), true, None)), "它依赖的服务是手动停的，不替你起；先把那个服务启动起来");
    }

    #[test]
    fn work_in_progress_and_the_last_restart() {
        let gone = svc(SvcState::Bad, ReasonCode::NotRunning, 0);
        let suspect = watch(WatchState::Suspect, "进程不在（连续第 2 次）", restart(WatchResult::Ok, "已起好"));
        assert_eq!(shown(watch_line(Some(&suspect), true, Some(&gone))), "自动重启：确认中|");
        assert_eq!(tip(watch_line(Some(&suspect), true, Some(&gone))), "进程不在（连续第 2 次）");
        assert_eq!(shown(watch_line(Some(&watch(WatchState::Waiting, "", None)), true, Some(&gone))), "自动重启：等待中|");
        assert_eq!(shown(watch_line(Some(&watch(WatchState::Restarting, "", None)), true, Some(&gone))), "自动重启：正在起|");

        let hm = clock(at())[..5].to_string();
        let ok = svc(SvcState::Ok, ReasonCode::None, 12350);
        let done = watch(WatchState::Idle, "", restart(WatchResult::Ok, "已起好"));
        assert_eq!(shown(watch_line(Some(&done), true, Some(&ok))), format!("{hm} 自动重启：已起好|"));
        assert_eq!(tip(watch_line(Some(&done), true, Some(&ok))), format!("{} 进程 12347 不在了，自动重启（任务 #61）：已起好", date_clock(at())));

        let failed = watch(WatchState::Idle, "", restart(WatchResult::Failed, "退出码 1：没起来"));
        let sick = svc(SvcState::Bad, ReasonCode::HealthFailed, 12350);
        assert_eq!(shown(watch_line(Some(&failed), true, Some(&sick))), format!("{hm} 自动重启：没起来|warn"));
        assert_eq!(shown(watch_line(Some(&failed), true, Some(&ok))), format!("{hm} 自动重启：没起来|"), "后来手动起好了：只是历史，不标黄");

        let running = watch(WatchState::Idle, "", restart(WatchResult::Running, ""));
        assert_eq!(shown(watch_line(Some(&running), true, Some(&gone))), format!("{hm} 自动重启：进行中|"));
        assert!(tip(watch_line(Some(&running), true, Some(&gone))).ends_with("（任务 #61）：进行中"));
        let unknown = watch(WatchState::Idle, "", restart(WatchResult::Unknown, ""));
        assert_eq!(shown(watch_line(Some(&unknown), true, Some(&ok))), format!("{hm} 自动重启：结果不明|"));
        assert!(tip(watch_line(Some(&unknown), true, Some(&ok))).ends_with("：结果不明（代理中途重启过）"));

        let vague = watch(WatchState::Idle, "", Some(WatchRestart { at: None, pid: None, job_id: 7, result: WatchResult::Ok, result_text: String::new() }));
        assert_eq!(shown(watch_line(Some(&vague), true, Some(&ok))), "自动重启：已起好|", "时刻认不出来就不写时刻");
        assert_eq!(tip(watch_line(Some(&vague), true, Some(&ok))), "自动重启（任务 #7）：已起好");

        assert_eq!(shown(watch_line(Some(&watch(WatchState::Idle, "", None)), true, Some(&ok))), "", "没自动重启过：不说");
        assert_eq!(shown(watch_line(None, true, Some(&gone))), "", "快照里没有这个服务的守护状态：不说");
    }
}
