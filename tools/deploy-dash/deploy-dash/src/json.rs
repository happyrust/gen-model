//! 极简 JSON 读取：面板读后端接口和 stack 的状态文件用。
//! 不引 serde_json：给 deploy-dash 加依赖有让已编好的依赖跟着重编的风险。
#![cfg_attr(feature = "headless-agent", allow(dead_code))]

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

static NULL: Json = Json::Null;

impl Json {
    pub fn parse(text: &str) -> Result<Json, String> {
        let text = text.trim_start_matches('\u{feff}');
        let mut p = Parser { s: text.as_bytes(), i: 0, depth: 0 };
        p.ws();
        let v = p.value()?;
        p.ws();
        if p.i != p.s.len() {
            return Err(format!("第 {} 字节之后还有多余的内容", p.i));
        }
        Ok(v)
    }

    /// 取对象里的一格；没有这一格（或者不是对象）就是 Null。
    pub fn get(&self, key: &str) -> &Json {
        match self {
            Json::Obj(items) => items.iter().find(|(k, _)| k == key).map(|(_, v)| v).unwrap_or(&NULL),
            _ => &NULL,
        }
    }

    pub fn at(&self, path: &[&str]) -> &Json {
        path.iter().fold(self, |v, k| v.get(k))
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    pub fn str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    /// 字符串原样；数字、布尔转成文字；其余是空串。
    pub fn text(&self) -> String {
        match self {
            Json::Str(s) => s.clone(),
            Json::Num(n) if n.fract() == 0.0 && n.abs() < 1e15 => format!("{}", *n as i64),
            Json::Num(n) => n.to_string(),
            Json::Bool(b) => b.to_string(),
            _ => String::new(),
        }
    }

    pub fn f64(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            Json::Str(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn u64(&self) -> Option<u64> {
        self.f64().filter(|v| *v >= 0.0).map(|v| v as u64)
    }

    pub fn bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn arr(&self) -> &[Json] {
        match self {
            Json::Arr(items) => items,
            _ => &[],
        }
    }

    pub fn entries(&self) -> &[(String, Json)] {
        match self {
            Json::Obj(items) => items,
            _ => &[],
        }
    }
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    depth: u32,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn expect(&mut self, lit: &str) -> Result<(), String> {
        if self.s[self.i..].starts_with(lit.as_bytes()) {
            self.i += lit.len();
            Ok(())
        } else {
            Err(format!("第 {} 字节处应为 {lit}", self.i))
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.depth += 1;
        if self.depth > 256 {
            return Err("嵌套太深".into());
        }
        let v = match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => self.string().map(Json::Str),
            Some(b't') => self.expect("true").map(|_| Json::Bool(true)),
            Some(b'f') => self.expect("false").map(|_| Json::Bool(false)),
            Some(b'n') => self.expect("null").map(|_| Json::Null),
            Some(c) if c == b'-' || c.is_ascii_digit() => self.number(),
            Some(c) => Err(format!("第 {} 字节处是意外的字符 {:?}", self.i, c as char)),
            None => Err("内容提前结束".into()),
        };
        self.depth -= 1;
        v
    }

    fn object(&mut self) -> Result<Json, String> {
        self.i += 1;
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Ok(Json::Obj(items));
        }
        loop {
            self.ws();
            let key = self.string()?;
            self.ws();
            self.expect(":")?;
            self.ws();
            let v = self.value()?;
            items.push((key, v));
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Ok(Json::Obj(items));
                }
                _ => return Err(format!("第 {} 字节处对象没有正确结束", self.i)),
            }
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        self.i += 1;
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            self.ws();
            items.push(self.value()?);
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err(format!("第 {} 字节处数组没有正确结束", self.i)),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let end = self.i + 4;
        let digits = self.s.get(self.i..end).ok_or("\\u 后面不足 4 位")?;
        let text = std::str::from_utf8(digits).map_err(|_| "\\u 后面不是十六进制")?;
        let v = u32::from_str_radix(text, 16).map_err(|_| "\\u 后面不是十六进制")?;
        self.i = end;
        Ok(v)
    }

    fn string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("第 {} 字节处应为字符串", self.i));
        }
        self.i += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(c) = self.peek() else { return Err("字符串没有结束".into()) };
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let Some(e) = self.peek() else { return Err("转义没有结束".into()) };
                    self.i += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let hi = self.hex4()?;
                            let code = if (0xD800..0xDC00).contains(&hi) && self.s[self.i..].starts_with(b"\\u") {
                                self.i += 2;
                                let lo = self.hex4()?;
                                0x10000 + ((hi - 0xD800) << 10) + (lo.wrapping_sub(0xDC00) & 0x3FF)
                            } else {
                                hi
                            };
                            char::from_u32(code).unwrap_or('\u{FFFD}')
                        }
                        other => return Err(format!("认不出的转义 \\{}", other as char)),
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                _ => out.push(c),
            }
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.i;
        while self.i < self.s.len() && matches!(self.s[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
            self.i += 1;
        }
        let text = std::str::from_utf8(&self.s[start..self.i]).map_err(|_| "数字不是 ASCII")?;
        text.parse::<f64>().map(Json::Num).map_err(|_| format!("认不出的数字 {text}"))
    }
}

/// `/api/v1/health` 里必备数据那一格（`essential_data`，ADR-110）：后端每次启动都要把 SYST 等库入到文件的最新会话，
/// 这一格说入完了没有。老后端没有这一格：三样都是空的。面板和只看驱动共用这一份解析。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EssentialSnap {
    /// `ready` / `loading` / `failed` / `off`；空串 = 后端没报。
    pub verdict: String,
    /// 后端给的那句原因，最多留 600 字。
    pub reason: String,
    /// 逐库的计数；这种形态不入库（`off`）时后端不报数。
    pub counts: Option<crate::model::EssentialCounts>,
}

#[cfg(feature = "remote")]
pub fn runtime_resources(j: &Json) -> Option<deploy_dash_proto::RuntimeResources> {
    let budget = j.at(&["model_cache","memory_budget"]);
    let db = budget.at(&["surrealdb","sample"]);
    let model = j.get("model_concurrency");
    let geometry = j.get("geometry_concurrency");
    let out = deploy_dash_proto::RuntimeResources {
        budget_bytes: budget.get("limit_bytes").u64(),
        enforce: budget.get("enforce").bool(),
        level: budget.get("level").u64(),
        database_budget_bytes: db.get("limit_bytes").u64(),
        database_level: db.get("level").u64(),
        model_active_limit: model.get("effective_root_inflight").u64(),
        model_max: model.get("root_inflight_max").u64(),
        geometry_active: geometry.get("active").u64(),
        geometry_max: geometry.get("quota").u64(),
    };
    (out != Default::default()).then_some(out)
}

impl EssentialSnap {
    /// 原因最多留多少字：后端会把十几个库逐个点名，全留着状态快照太胖。
    pub const REASON_MAX_CHARS: usize = 600;

    pub fn from_health(j: &Json) -> Self {
        let ed = j.get("essential_data");
        if ed.is_null() {
            return Self::default();
        }
        let num = |key: &str| ed.get(key).u64().map(|n| n as u32);
        let counts = num("total").map(|total| crate::model::EssentialCounts {
            total,
            reached: num("reached").unwrap_or(0),
            failed: num("failed").unwrap_or(0),
            behind: num("behind").unwrap_or(0),
        });
        Self { verdict: ed.get("verdict").text(), reason: ed.get("reason").text().chars().take(Self::REASON_MAX_CHARS).collect(), counts }
    }

    pub fn apply(&self, h: &mut crate::model::BackendHealth) {
        h.essential_verdict = self.verdict.clone();
        h.essential_reason = self.reason.clone();
        h.essential_counts = self.counts;
    }
}

/// `/api/v1/health` 里房间参照模型那一节。面板和只看驱动共用这一份解析。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoomSnap {
    pub status: String,
    pub phase: String,
    pub generation: String,
    pub rooms: u32,
    pub panels_ready: u32,
    pub panels_total: u32,
    pub edge: bool,
    pub owed: u32,
    pub problems: Vec<String>,
    pub error: String,
    pub files_done: u32,
    pub files_total: u32,
    pub meshes_done: u32,
    pub meshes_total: u32,
    pub dbnums_done: u32,
    pub dbnums_total: u32,
    /// `panel-generate` 的进度：已重新生成 / 要重新生成的面板块数。
    pub gen_done: u32,
    pub gen_total: u32,
    /// 房间认定的三个数与现行规则；老后端不报。
    pub funnel: Option<crate::model::RoomFunnel>,
    pub rule: Option<crate::model::RoomRule>,
    /// 最近一次重新初始化的回执（`room_build.reinit`）；没做过、或老后端不报。
    pub reinit: Option<crate::model::RoomReinit>,
    /// 健康接口里有回执那一格（一次都没做过时它是 null）：是会写回执的后端。老后端没有这一格。
    pub reinit_known: bool,
}

impl RoomSnap {
    pub fn from_health(j: &Json) -> Self {
        let resident = j.at(&["room_build", "resident"]);
        if resident.is_null() {
            return Self::default();
        }
        let progress = resident.get("progress");
        let mut status = resident.get("status").text();
        let mut phase = progress.get("phase").text();
        if phase.is_empty() {
            phase = resident.get("phase").text();
        }
        let edge = progress.get("edge_recompute_in_flight").bool().unwrap_or(false);
        if edge {
            phase = "edge-recompute".into();
        }
        let pending = j.at(&["initialization", "startup_rooms_pending"]).bool().unwrap_or(false);
        if status == "disabled" && pending {
            status = "loading".into();
            if phase.is_empty() {
                phase = "startup-pending".into();
            }
        }
        let problems: Vec<String> = resident.get("problems").arr().iter().map(|v| v.text()).filter(|s| !s.is_empty()).take(16).collect();
        let fail = resident.get("last_failure");
        let fail_reason = if fail.is_null() { String::new() } else { fail.get("reason").text() };
        let mut error = fail_reason;
        if error.is_empty() && status == "unsupported" {
            error = resident.get("reason").text();
        }
        // 站点自己关了房间：`source` 是后端写的原因。还没轮到房间那一步时的 `startup-not-evaluated` 不是原因。
        if error.is_empty() && status == "disabled" {
            let source = resident.get("source").text();
            if source != "startup-not-evaluated" {
                error = source;
            }
        }
        if error.is_empty() && status == "blocked" {
            error = problems.first().cloned().unwrap_or_default();
        }
        let debt = j.at(&["room_build", "alignment_debt"]);
        let owed = if debt.is_null() { 0 } else { debt.get("owed_dbnums").arr().len() as u32 };
        let num = |v: &Json| v.u64().unwrap_or(0) as u32;
        Self {
            status,
            phase,
            generation: resident.get("generation").text(),
            rooms: num(resident.get("rooms")),
            panels_ready: num(resident.get("panels_ready")),
            panels_total: num(resident.get("registered_panels")),
            edge,
            owed,
            problems,
            error,
            files_done: num(progress.get("files_done")),
            files_total: num(progress.get("files_total")),
            meshes_done: num(progress.get("meshes_done")),
            meshes_total: num(progress.get("meshes_total")),
            dbnums_done: num(progress.get("dbnums_done")),
            dbnums_total: num(progress.get("dbnums_total")),
            gen_done: num(progress.get("panels_done")),
            gen_total: num(progress.get("panels_total")),
            funnel: parse_room_funnel(resident.get("funnel")),
            rule: parse_room_rule(resident.get("rule")),
            reinit: parse_room_reinit(j.at(&["room_build", "reinit"])),
            reinit_known: j.get("room_build").entries().iter().any(|(key, _)| key == "reinit"),
        }
    }

    /// 当前阶段的进度（已完成, 总数）；这一阶段不报数是 (0, 0)。单位见 `model::room_progress_text`。
    pub fn progress(&self) -> (u32, u32) {
        match self.phase.as_str() {
            "source-snapshot" => (self.files_done, self.files_total),
            "panel-generate" => (self.gen_done, self.gen_total),
            "mesh-warm" => (self.meshes_done, self.meshes_total),
            "edge-recompute" => (self.dbnums_done, self.dbnums_total),
            _ => (0, 0),
        }
    }

    /// 房间这边此刻在忙（同 `model::BackendHealth::room_busy`）：模型在装载、逐库重算在飞，或一趟重新初始化（含重启后的补齐）没收尾。
    pub fn busy(&self) -> bool {
        self.status == "loading" || self.edge || self.reinit.as_ref().is_some_and(|r| r.in_progress())
    }

    pub fn apply(&self, h: &mut crate::model::BackendHealth) {
        h.room_status = self.status.clone();
        h.room_generation = self.generation.clone();
        h.room_phase = self.phase.clone();
        h.room_rooms = self.rooms;
        h.room_panels_ready = self.panels_ready;
        h.room_panels_total = self.panels_total;
        h.room_edge_recompute_in_flight = self.edge;
        h.room_owed_dbnums = self.owed;
        h.room_problems = self.problems.clone();
        h.room_error = self.error.clone();
        let (done, total) = self.progress();
        h.room_progress_done = done;
        h.room_progress_total = total;
        h.room_funnel = self.funnel;
        h.room_rule = self.rule.clone();
        h.room_reinit = self.reinit.clone();
    }

    /// 任务日志里的一行。阶段名用健康接口的原词，方便对上 `clear` → `source-snapshot` → `panel-generate` → `mesh-warm` →
    /// `edge-recompute`（前两个老后端没有；`clear` 不报数，走最后那一支）。
    pub fn stage_line(&self) -> String {
        match self.phase.as_str() {
            "source-snapshot" => format!("房间模型：source-snapshot 文件 {}/{}，网格 {}/{}", self.files_done, self.files_total, self.meshes_done, self.meshes_total),
            "panel-generate" => format!("房间模型：panel-generate 面板 {}/{}", self.gen_done, self.gen_total),
            "mesh-warm" => format!("房间模型：mesh-warm 网格 {}/{}", self.meshes_done, self.meshes_total),
            "edge-recompute" => format!("房间模型：edge-recompute {}/{}", self.dbnums_done, self.dbnums_total),
            other if !other.is_empty() => format!("房间模型：{other}"),
            _ => {
                if self.status.is_empty() { "房间模型：等待健康接口".into() } else { format!("房间模型：{}", self.status) }
            }
        }
    }

    /// 任务日志的最后一句。这一眼带着做成了的回执，就用回执的摘要（`重新初始化完成：215 间房、230 块面板、重算 29 个库、
    /// 用时 2 分 41 秒`）；读不到回执（老后端）还是原来那一句（[`RoomSnap::status_line`]）。
    pub fn summary_line(&self) -> String {
        let Some(r) = self.reinit.as_ref().filter(|r| r.succeeded()) else {
            return self.status_line();
        };
        let result = crate::model::room_reinit_result(r);
        let head = if result.is_empty() { "重新初始化完成".to_string() } else { format!("重新初始化完成：{result}") };
        match (self.status.as_str(), self.problems.first()) {
            ("ready", _) => head,
            ("degraded", Some(p)) => format!("{head}（房间模型有缺口：{p}）"),
            ("degraded", None) => format!("{head}（房间模型有缺口）"),
            (other, _) => format!("{head}（房间模型：{other}）"),
        }
    }

    /// 不看回执的那一句：`房间模型已就绪：215 间房 · 230/230 块面板`。
    pub fn status_line(&self) -> String {
        let word = match self.status.as_str() {
            "ready" => "已就绪",
            "degraded" => "有缺口",
            other => other,
        };
        format!("房间模型{word}：{} 间房 · {}/{} 块面板", self.rooms, self.panels_ready, self.panels_total)
    }

    pub fn init_block(&self, allow_degraded: bool) -> Option<&'static str> {
        crate::model::room_init_block(&self.status, self.busy(), allow_degraded)
    }
}

// ───────────────────────── 后端队列与任务列表（Spec 041）─────────────────────────

/// 「最近完成」至多几条，与协议的 `RECENT_MAX` 同数。
const RECENT_MAX: usize = 20;

/// 后端的 `intent` → 面板上的说法（队列行与最近完成同一本）。
pub fn intent_label(intent: &str) -> String {
    match intent {
        "initialize" => "初始化".into(),
        "apply_window" => "增量".into(),
        "reinitialize" => "重新解析".into(),
        "model_only" => "补模型".into(),
        other => other.to_string(),
    }
}

/// `/api/v1/queue` 一行里 Spec 041 / 043 加的格子与任务号 → 面板模型。节点带出的库的系统库进度在顶层
/// `node_generate_ingest.active[]`，按任务号（行上没有就按库号）对上。老后端没有这些格子，读出来全是空的。
pub fn queue_row_extra(r: &Json, active: &[Json]) -> crate::model::QueueRowExtra {
    queue_row_extra_with_blockers(r, active, &[])
}

/// 同 [`queue_row_extra`]，另外用队列顶层 `blockers` 标出 `waiting_on` 里已经失败或停跑的库号。
pub fn queue_row_extra_with_blockers(r: &Json, active: &[Json], blockers: &[Json]) -> crate::model::QueueRowExtra {
    use crate::model::{LinkWaitRow, PrereqProgress, QueueRowExtra, RowProgress};
    let task_id = r.get("task_id").text();
    let dbnum = r.get("dbnum").u64();
    let sesno = |key: &str| r.get(key).f64().map(|v| v as i64);
    let count = |v: &Json| v.u64().unwrap_or(0) as u32;
    let prerequisites = active
        .iter()
        .find(|a| if task_id.is_empty() { a.get("dbnum").u64() == dbnum } else { a.get("task_id").text() == task_id })
        .map(|a| a.get("prerequisites"))
        .filter(|p| !p.is_null())
        .map(|p| PrereqProgress {
            total: count(p.get("total")),
            done: count(p.get("done")),
            failed: count(p.get("failed")),
            running_dbnum: opt_u64(p.get("running_dbnum")).map(|v| v as u32),
        });
    let data = r.get("data_progress");
    let dependency = r.get("dependency_write_progress");
    let progress = RowProgress {
        stage: r.get("stage").text(),
        started_at: r.get("started_at").str().map(str::to_owned),
        data_done: opt_u64(data.get("done")),
        data_total: opt_u64(data.get("total")),
        dependency_done: opt_u64(dependency.get("done")),
        dependency_total: opt_u64(dependency.get("total")),
        units_done: opt_u64(r.get("units_done")),
        units_total: opt_u64(r.get("total_units")),
        units_failed: opt_u64(r.get("units_failed")),
    };
    let link = r.get("waiting_on_link");
    let waiting_on_link = (!link.is_null()).then(|| LinkWaitRow {
        reason: link.get("reason").text(),
        since: link.get("since").str().map(str::to_owned),
        until: link.get("until").str().map(str::to_owned),
    });
    let waiting_on: Vec<u32> = r.get("waiting_on").arr().iter().filter_map(Json::u64).map(|v| v as u32).collect();
    let blocked: Vec<u32> = blockers.iter().filter_map(|b| b.get("dbnum").u64().map(|v| v as u32)).collect();
    let waiting_on_blocked: Vec<u32> = waiting_on.iter().copied().filter(|d| blocked.contains(d)).collect();
    QueueRowExtra {
        task_id,
        db_type: r.get("db_type").text(),
        start_sesno: sesno("start_sesno"),
        end_sesno: sesno("end_sesno"),
        model_start_sesno: sesno("model_start_sesno"),
        source: r.get("source").text(),
        waiting_on: waiting_on.clone(),
        waiting_on_blocked,
        origin_refno: r.get("origin_refno").text(),
        pause_release: r.get("pause_release").text(),
        prerequisites,
        progress: (progress != RowProgress::default()).then_some(progress),
        waiting_on_link,
    }
}

/// `/api/v1/tasks?kind=data_batch`（一页或几页拼起来）→ 近 24 小时做完的数据任务（按完成时刻新的在前，
/// 至多 [`RECENT_MAX`] 条）与（没失败的, 失败的）件数。`partial`（部分模型根生成失败）算失败，
/// 和落盘失败账同一口径；`yielded`（初始化门中途关了，没跑的行原样留着）不算做完。同一任务号只算一次。
pub fn recent_tasks(list: &[Json], now: std::time::SystemTime) -> (Vec<crate::model::DoneRow>, (u32, u32)) {
    let day = std::time::Duration::from_secs(24 * 3600);
    let mut seen = std::collections::HashSet::new();
    let mut done: Vec<crate::model::DoneRow> = list
        .iter()
        .filter(|t| matches!(t.get("kind").str(), None | Some("data_batch")))
        .filter(|t| matches!(t.get("state").str(), Some("succeeded" | "partial" | "failed")))
        .filter(|t| {
            let id = t.get("task_id").text();
            id.is_empty() || seen.insert(id)
        })
        .filter_map(|t| {
            let at = t.get("finished_at").str().and_then(crate::data::parse_iso)?;
            if now.duration_since(at).unwrap_or_default() >= day {
                return None;
            }
            let started = t.get("started_at").str().and_then(crate::data::parse_iso);
            let ok = t.get("state").str() == Some("succeeded");
            let sesno = |key: &str| t.get(key).f64().map(|v| v as i64);
            Some(crate::model::DoneRow {
                task_id: t.get("task_id").text(),
                dbnum: t.get("dbnum").u64().unwrap_or(0) as u32,
                ok,
                data_applied: Some(data_window_applied(t)),
                intent: intent_label(&t.at(&["detail", "intent"]).text()),
                start_sesno: sesno("start_sesno"),
                end_sesno: sesno("end_sesno"),
                at: Some(at),
                ms: started.and_then(|s| at.duration_since(s).ok()).map(|d| d.as_millis() as u64),
                note: finish_note(t, ok),
            })
        })
        .collect();
    done.sort_by(|a, b| b.at.cmp(&a.at));
    let failed = done.iter().filter(|d| !d.ok).count() as u32;
    let counts = (done.len() as u32 - failed, failed);
    done.truncate(RECENT_MAX);
    (done, counts)
}

/// 入库回执与任务的窗口必须一致。部分模型失败不撤销已应用的数据。
fn data_window_applied(task: &Json) -> bool {
    let result = task.get("result");
    let batch = result.get("batch");
    matches!(task.get("state").str(), Some("succeeded" | "partial"))
        && result.get("absorbed").bool() != Some(true)
        && result.get("status").str() != Some("absorbed_by_running")
        && batch.get("status").str() == Some("applied")
        && ["dbnum", "start_sesno", "end_sesno"].iter().all(|key| {
            let value = task.get(key).u64();
            value.is_some() && value == batch.get(key).u64()
        })
}

/// 失败走 [`failure_note`]。`partial` 常常没有 `result` 里的失败句，但进度上有「失败 N 根」：
/// 给不出原因时留这句，避免和落盘失败账对得上、备注却是空的。
fn finish_note(t: &Json, ok: bool) -> String {
    if ok {
        return done_note(t);
    }
    let reason = failure_note(t);
    if t.get("state").str() == Some("partial") && reason == "后端没有给出原因" {
        let progress = done_note(t);
        if progress != "没有变化" {
            return progress;
        }
    }
    reason
}

/// 做完的那条一句话：数据改了几条（初始化没有分项就写存了几个元素）、模型几根，0 的不写；都没有是「没有变化」。
fn done_note(t: &Json) -> String {
    use crate::ui::format::thousands;
    let batch = t.at(&["result", "batch"]);
    let positive = |v: &Json| v.u64().filter(|n| *n > 0);
    let mut parts: Vec<String> = [("新增", "added_elements"), ("修改", "modified_elements"), ("删除", "deleted_elements")]
        .iter()
        .filter_map(|(label, key)| positive(batch.get(key)).map(|n| format!("{label} {}", thousands(n))))
        .collect();
    if parts.is_empty()
        && let Some(n) = positive(t.at(&["data_progress", "done"]))
    {
        parts.push(format!("保存 {} 个元素", thousands(n)));
    }
    if let Some(n) = positive(t.get("units_done")) {
        parts.push(format!("模型 {} 根", thousands(n)));
    }
    if let Some(n) = positive(t.get("units_failed")) {
        parts.push(format!("失败 {} 根", thousands(n)));
    }
    if parts.is_empty() { "没有变化".into() } else { parts.join(" · ") }
}

/// 失败的那条：后端写的原因，太长截断。取法跟后端自己记失败的那句话一样（`batch_worker::failure_reason`）：
/// 批次的 `message`、没生成成的根、告警的最后一条；解析前就失败的批次没有 `batch`，原因只在告警里。
/// panic 隔离的是 `error`。
fn failure_note(t: &Json) -> String {
    let result = t.get("result");
    let failed: Vec<&Json> = result.get("units").arr().iter().filter(|u| u.get("status").str() == Some("failed")).collect();
    let roots = failed.first().map(|u| {
        let head = format!("{} 根没生成成：{}（{}）", failed.len(), u.get("root_refno").text(), u.get("noun").text());
        let message = u.get("message").text();
        if message.trim().is_empty() { head } else { format!("{head}：{}", message.trim()) }
    });
    let reason = [result.at(&["batch", "message"]).text(), result.get("error").text()]
        .into_iter()
        .chain(roots)
        .chain(result.get("warnings").arr().last().map(Json::text))
        .find(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "后端没有给出原因".into());
    clip(reason.trim(), 80)
}

fn opt_u64(v: &Json) -> Option<u64> {
    if v.is_null() { None } else { v.u64() }
}

/// 取前 `max` 个字，截掉了就补省略号：回执里的原因带着整串路径，卡片上放不下那么长。
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

fn parse_room_funnel(f: &Json) -> Option<crate::model::RoomFunnel> {
    if f.is_null() {
        return None;
    }
    let n = |k: &str| f.get(k).u64().unwrap_or(0);
    Some(crate::model::RoomFunnel { candidates: n("candidates"), keyword_hits: n("keyword_hits"), compliant: n("compliant") })
}

fn parse_room_rule(r: &Json) -> Option<crate::model::RoomRule> {
    if r.is_null() {
        return None;
    }
    let extract_rule = {
        let s = r.get("extract_rule").text();
        if s.is_empty() { None } else { Some(s) }
    };
    let name_rule = {
        let s = r.get("name_rule").text();
        if s.is_empty() { None } else { Some(s) }
    };
    Some(crate::model::RoomRule {
        room_noun: r.get("room_noun").text(),
        panel_depth: r.get("panel_depth").u64().unwrap_or(0) as u32,
        key_words: r.get("key_words").arr().iter().map(|v| v.text()).filter(|s| !s.is_empty()).take(16).collect(),
        extract_rule,
        name_rule,
        name_rule_text: r.get("name_rule_text").text(),
    })
}

/// 回执（`room_build.reinit`）→ 摘要。三段的文字在这里一次写好，桌面版、网页、任务日志用同一句。
fn parse_room_reinit(r: &Json) -> Option<crate::model::RoomReinit> {
    let state = r.get("state").text();
    if state.is_empty() {
        return None;
    }
    let (generate, recompute, startup) = (r.get("generate"), r.get("recompute"), r.get("startup"));
    let startup_action = startup.get("action").text();
    let count = |v: &Json| opt_u64(v).map(|n| n as u32);
    Some(crate::model::RoomReinit {
        stage: r.get("stage").text(),
        started_at: r.get("started_at").text(),
        finished_at: r.get("finished_at").text(),
        duration_ms: opt_u64(r.get("duration_ms")),
        error: clip(&r.get("error").text(), 600),
        cleared: r.get("clear_committed").bool().unwrap_or(false) || r.get("cleared_before").bool().unwrap_or(false),
        clear: reinit_clear_text(r.get("clear"), r.get("clear_committed").bool(), state == "running"),
        generate: reinit_generate_text(generate),
        recompute: reinit_recompute_text(recompute, &startup_action),
        rooms: count(generate.get("rooms")),
        panels: count(generate.get("panels")),
        // 清单在开始逐库重算时才定，之前那一格是 0：不当成「重算 0 个库」
        libraries: count(recompute.get("targets")).filter(|n| *n > 0),
        libraries_failed: recompute.get("failed").u64().unwrap_or(0) as u32,
        startup_duration_ms: opt_u64(startup.get("duration_ms")),
        startup_error: clip(&startup.get("error").text(), 600),
        startup_action,
        state,
    })
}

/// 清理那一段：三张表各删多少行、作废多少个库的对齐标记、删多少个缓存文件。
///
/// 行数那几格要到库内清理提交之后才记（盘上的缓存先删）。空着有三种情形，各说各的：
/// - 提交了、没记下（`committed` 是 `Some(true)`）：被杀掉的一趟重启后读回来就是这样。早于 `clear_committed`
///   这一格的回执（`None`）分不出提交了没有，也按这个说；
/// - 没提交、这一趟还在做：库里的正在删；
/// - 没提交、这一趟已经结束（清缓存卡住，或库内清理回滚）：库里的这一次没有删。
fn reinit_clear_text(c: &Json, committed: Option<bool>, running: bool) -> String {
    use crate::ui::format::thousands;
    if c.is_null() {
        return String::new();
    }
    let n = |k: &str| opt_u64(c.get(k));
    let rows = (n("room_relate"), n("room_panel_relate"), n("room_panel_anchor"));
    let cache = n("cache_files");
    if rows == (None, None, None) && committed == Some(false) {
        let db = if running { "库里的房间数据正在删" } else { "库里的房间数据这一次没有删" };
        return match cache {
            Some(v) => format!("盘上的缓存文件删了 {} 个，{db}", thousands(v)),
            None => db.to_string(),
        };
    }
    let mut parts: Vec<String> = Vec::new();
    match rows {
        (None, None, None) => parts.push("删掉的行数没记下".into()),
        (relate, panel, anchor) => {
            let cell = |v: Option<u64>| v.map(thousands).unwrap_or_else(|| "—".into());
            parts.push(format!("房间关系 {} 行、面板关系 {} 行、面板锚点 {} 行", cell(relate), cell(panel), cell(anchor)));
        }
    }
    if let Some(v) = n("alignment_rows") {
        parts.push(format!("对齐标记 {} 个库", thousands(v)));
    }
    if let Some(v) = cache {
        parts.push(format!("缓存文件 {} 个", thousands(v)));
    }
    parts.join("、")
}

/// 重新生成那一段：扫了多少个库（缺哪几个）、认定的三个数、面板重新生成 / 无几何 / 失败各多少。
fn reinit_generate_text(g: &Json) -> String {
    use crate::ui::format::thousands;
    if g.is_null() {
        return String::new();
    }
    let n = |k: &str| opt_u64(g.get(k));
    let mut parts: Vec<String> = Vec::new();
    if let (Some(scanned), Some(declared)) = (n("libraries_scanned"), n("libraries_declared")) {
        let missing: Vec<String> = g.get("libraries_missing").arr().iter().map(|v| v.text()).filter(|s| !s.is_empty()).collect();
        let mut text = format!("扫了 {scanned} / {declared} 个库");
        if !missing.is_empty() {
            let more = if missing.len() > 5 { format!(" 等 {} 个", missing.len()) } else { String::new() };
            text.push_str(&format!("（缺 {}{more}）", missing.iter().take(5).cloned().collect::<Vec<_>>().join("、")));
        }
        parts.push(text);
    }
    let funnel = g.get("funnel");
    if !funnel.is_null() {
        let f = |k: &str| thousands(funnel.get(k).u64().unwrap_or(0));
        parts.push(format!("候选 {} → 命中 {} → 合规 {}", f("candidates"), f("keyword_hits"), f("compliant")));
    }
    if let (Some(rooms), Some(panels)) = (n("rooms"), n("panels")) {
        let mut detail: Vec<String> = Vec::new();
        if let Some(v) = n("panels_regenerated") {
            detail.push(format!("重新生成 {}", thousands(v)));
        }
        if let Some(v) = n("panels_from_cache").filter(|v| *v > 0) {
            detail.push(format!("读缓存 {}", thousands(v)));
        }
        if let Some(v) = n("panels_without_geometry") {
            detail.push(format!("无几何 {}", thousands(v)));
        }
        if let Some(v) = n("panels_failed") {
            detail.push(format!("失败 {}", thousands(v)));
        }
        let mut text = format!("{} 间房、{} 块面板", thousands(rooms), thousands(panels));
        if !detail.is_empty() {
            text.push_str(&format!("（{}）", detail.join("、")));
        }
        parts.push(text);
    }
    if !g.at(&["anchors", "error"]).is_null() {
        parts.push("面板锚点没回填上".into());
    }
    parts.join("；")
}

/// 重算那一段：多少个库、成功失败各多少、写入多少条关系，没算成的点名（最多三个）。清单还没定时是空串。
fn reinit_recompute_text(c: &Json, startup_action: &str) -> String {
    use crate::ui::format::thousands;
    if c.is_null() {
        return String::new();
    }
    if startup_action == "finish-only" {
        return "逐库重算在中断前已经做完，这次只补了收尾".into();
    }
    let n = |k: &str| opt_u64(c.get(k));
    let Some(targets) = n("targets").filter(|t| *t > 0) else {
        return String::new();
    };
    let mut text = format!("{targets} 个库：成功 {}、失败 {}", n("succeeded").unwrap_or(0), n("failed").unwrap_or(0));
    if let Some(v) = n("relations") {
        text.push_str(&format!("，写入 {} 条关系", thousands(v)));
    }
    let failed: Vec<String> = c
        .get("libraries")
        .arr()
        .iter()
        .filter(|l| l.get("stamped").bool() == Some(false))
        .take(3)
        .map(|l| {
            let detail = clip(&l.get("detail").text(), 80);
            if detail.is_empty() { l.get("dbnum").text() } else { format!("{}（{detail}）", l.get("dbnum").text()) }
        })
        .collect();
    if !failed.is_empty() {
        text.push_str(&format!("；没算成：{}", failed.join("、")));
    }
    text
}

/// 「重新初始化房间模型」任务每看一眼健康接口之后的判定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoomWatch {
    /// 还没完，接着等。
    Wait,
    /// 完了：做成没有，以及任务日志的最后一句（也就是任务结果）。
    Done { ok: bool, line: String },
}

/// 任务盯着健康接口时带着走的几样，判定全在 [`RoomWatcher::step`] 里（不碰网络、不看钟，单测直接喂快照）。
///
/// 新后端在答 202 之前就把这一趟的回执开了张，所以「回执的开始时刻与触发之前不同」就是这一趟的回执，成败按它判，
/// 认准之后只认它。同一个后端进程里回执不会自己消失：这一趟的回执读不到（见过又没了，或者会写回执的后端从头
/// 就没报出它），就是后端中途重启过、或者被另一趟顶掉了，不当成做完（[`RoomWatcher::lost`]）。
/// 健康接口里没有回执那一格的（老后端）按原来的判据：状态落到就绪 / 有缺口，并且看到过它忙、或模型换了代号。
#[derive(Clone, Debug, Default)]
pub struct RoomWatcher {
    /// 触发之前房间模型的代号。
    before_gen: String,
    /// 触发之前回执的开始时刻；那时没有回执是空串。
    before_receipt: String,
    /// 触发之前健康接口里就有回执那一格：是会写回执的后端，这一趟的成败只认它自己的回执。
    expects_receipt: bool,
    /// 这一趟回执的开始时刻；还没见到是空串。
    mine: String,
    /// 这一趟的回执最后一次读到的样子。
    mine_last: Option<crate::model::RoomReinit>,
    seen_busy: bool,
    polls: u32,
    /// 连续几眼看到「被中断、清过、补齐没开张、模型也不在装载」。
    stalled: u32,
    /// 模型落定之后，连续几眼读不到这一趟的回执。
    lost_looks: u32,
}

impl RoomWatcher {
    /// `before` 是触发之前那一眼。
    pub fn new(before: &RoomSnap) -> Self {
        Self {
            before_gen: before.generation.clone(),
            before_receipt: before.reinit.as_ref().map(|r| r.started_at.clone()).unwrap_or_default(),
            expects_receipt: before.reinit_known || before.reinit.is_some(),
            ..Default::default()
        }
    }

    pub fn step(&mut self, room: &RoomSnap) -> RoomWatch {
        self.polls += 1;
        let busy = room.status == "loading" || room.edge;
        if busy {
            self.seen_busy = true;
        }
        let now = room.reinit.as_ref().filter(|r| !r.started_at.is_empty());
        if self.mine.is_empty() {
            if let Some(r) = now.filter(|r| r.started_at != self.before_receipt) {
                self.mine = r.started_at.clone();
            }
        }
        if let Some(r) = now.filter(|r| r.started_at == self.mine) {
            self.mine_last = Some(r.clone());
            self.lost_looks = 0;
            return self.by_receipt(room, r, busy);
        }
        if self.mine.is_empty() && !self.expects_receipt {
            return self.by_status(room);
        }
        // 这一趟已经做完之后才读不到的不算丢：结局不会再变，照最后读到的那一份算
        if let Some(last) = self.mine_last.clone().filter(|r| r.succeeded()) {
            let mut kept = room.clone();
            kept.reinit = Some(last.clone());
            return self.by_receipt(&kept, &last, busy);
        }
        self.lost(room, now.map(|r| r.started_at.as_str()))
    }

    /// 没有回执可看（老后端）时的判据。
    fn by_status(&self, room: &RoomSnap) -> RoomWatch {
        if room.status == "blocked" || room.status == "unsupported" {
            let why = if room.error.is_empty() { room.stage_line() } else { room.error.clone() };
            return RoomWatch::Done { ok: false, line: why };
        }
        let settled = matches!(room.status.as_str(), "ready" | "degraded") && !room.edge;
        let moved = self.seen_busy || (!self.before_gen.is_empty() && room.generation != self.before_gen) || (self.before_gen.is_empty() && self.polls >= 6);
        if settled && moved { RoomWatch::Done { ok: true, line: room.status_line() } } else { RoomWatch::Wait }
    }

    /// 这一趟的回执读不到时的结论。`other` 是这一眼读到的那份回执（不是这一趟的）的开始时刻，没有回执是 `None`。
    ///
    /// 等模型落定再下结论（后端刚起来的那一会儿健康接口还读不全；落库的回执是在装载模型之前读回来的），落定之后
    /// 还要连着三眼都读不到：多等几秒不碍事，误报一次「被中断」却会让人以为这一趟没在做。
    ///
    /// 话按手里的证据说。报的是没见过的另一趟：结局说不准。最后一次读到这一趟时它已经清过库：不能说「没有动」。
    /// 报回了触发之前那一趟的回执：进行中的回执和库内清理是同一笔提交的，库里还是上一趟的回执，就是清理没有提交。
    /// 干脆没有回执：多半也是清理没提交，但后端启动时没读出回执也是这个样子，所以直接让再做一次。
    fn lost(&mut self, room: &RoomSnap, other: Option<&str>) -> RoomWatch {
        if room.status == "blocked" || room.status == "unsupported" {
            let why = if room.error.is_empty() { room.stage_line() } else { room.error.clone() };
            return RoomWatch::Done { ok: false, line: why };
        }
        if !matches!(room.status.as_str(), "ready" | "degraded") || room.edge {
            self.lost_looks = 0;
            return RoomWatch::Wait;
        }
        self.lost_looks += 1;
        if self.lost_looks < 3 {
            return RoomWatch::Wait;
        }
        let cleared = self.mine_last.as_ref().is_some_and(|r| r.cleared);
        let line = match other {
            Some(at) if at != self.before_receipt => LOST_REPLACED,
            _ if cleared => LOST_AFTER_CLEAR,
            Some(_) => LOST_BEFORE_CLEAR,
            None => LOST_NO_RECEIPT,
        };
        RoomWatch::Done { ok: false, line: line.into() }
    }

    fn by_receipt(&mut self, room: &RoomSnap, r: &crate::model::RoomReinit, busy: bool) -> RoomWatch {
        match r.state.as_str() {
            "succeeded" | "completed_at_startup" => {
                // 回执先收尾、「在飞」的旗稍后才放：等它放下再报完成，免得紧接着点生成被挡
                if busy {
                    RoomWatch::Wait
                } else if r.libraries_failed > 0 {
                    RoomWatch::Done { ok: false, line: reinit_failure_line(r) }
                } else if matches!(room.status.as_str(), "blocked" | "unsupported") {
                    let why = if room.error.is_empty() { room.status_line() } else { room.error.clone() };
                    RoomWatch::Done { ok: false, line: format!("重新初始化做完了，但房间模型现在不可用：{why}") }
                } else {
                    RoomWatch::Done { ok: true, line: room.summary_line() }
                }
            }
            "failed" | "interrupted" => {
                // 后端中途重启了：模型装载、启动补齐都算还在做，补齐完回执会改记「启动时补齐」
                if r.completing() || (r.state == "interrupted" && room.status == "loading") {
                    self.stalled = 0;
                    return RoomWatch::Wait;
                }
                // 模型刚装好、补齐还没开张的那一下：多看几眼再下结论
                if r.state == "interrupted" && r.cleared && r.startup_action.is_empty() {
                    self.stalled += 1;
                    if self.stalled < 4 {
                        return RoomWatch::Wait;
                    }
                }
                RoomWatch::Done { ok: false, line: reinit_failure_line(r) }
            }
            // `running`，或以后新加的状态：接着等，等待上限由调用方管
            _ => RoomWatch::Wait,
        }
    }
}

// 这一趟的回执读不到时的四句话（`RoomWatcher::lost`）。说法同运维脚本的 `stack rooms-rebuild`，命令名换成了按钮名。
const LOST_BEFORE_CLEAR: &str = "重新初始化被中断：后端中途重启了，这一趟停在清掉旧数据之前（重启之后后端报的还是之前那一趟的回执），库里原有的房间数据没有动。要重做就再执行一次「重新初始化房间模型」。";
const LOST_NO_RECEIPT: &str = "重新初始化被中断：后端中途重启了，重启之后查不到这一趟的回执。回执是和清理旧数据一起写进库的，查不到通常说明清理没有提交、库里原有的房间数据没有动；后端启动时没读出回执也会这样，所以请再执行一次「重新初始化房间模型」把它做完。";
const LOST_AFTER_CLEAR: &str = "重新初始化被中断：后端中途重启了。这一趟已经清掉了旧的房间数据、还没有重新生成完，重启之后后端却报不出它的回执，补没补齐没法确认。请再执行一次「重新初始化房间模型」把它做完。";
const LOST_REPLACED: &str = "重新初始化的结局没法确认：后端现在报的是另一趟重新初始化的回执，这一趟的读不到了（后端中途重启过，或者别处又触发了一次）。现在的结果看房间卡片，要重做就再执行一次「重新初始化房间模型」。";

/// 没做成的那一句：原因、没算成的库、接下来该怎么办。模拟数据照抄了这一句，它的单测拿这里对。
pub(crate) fn reinit_failure_line(r: &crate::model::RoomReinit) -> String {
    let mut line = match (r.state.as_str(), r.error.is_empty()) {
        ("interrupted", true) => "重新初始化被中断".to_string(),
        ("interrupted", false) => format!("重新初始化被中断：{}", r.error),
        ("failed", false) => format!("重新初始化失败：{}", r.error),
        ("failed", true) => "重新初始化失败".to_string(),
        _ => format!("重新初始化没有做全：{} 个库的房间关系没算成", r.libraries_failed),
    };
    if r.libraries_failed > 0 && !r.recompute.is_empty() {
        push_sentence(&mut line, &format!("重算：{}", r.recompute));
    }
    push_sentence(&mut line, &crate::model::room_reinit_hint(r));
    line
}

/// 接一句话：前一句末尾已经有句号就不再补。
fn push_sentence(line: &mut String, next: &str) {
    if next.is_empty() {
        return;
    }
    if !line.is_empty() && !line.ends_with('。') {
        line.push('。');
    }
    line.push_str(next);
}

/// `409 { code, message }` 给人看的那一句。
pub fn conflict_message(body: &str) -> String {
    Json::parse(body)
        .ok()
        .map(|j| {
            let code = j.get("code").text();
            let message = j.get("message").text();
            if !message.is_empty() && !code.is_empty() {
                format!("{message}（{code}）")
            } else if !message.is_empty() {
                message
            } else {
                code
            }
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| body.chars().take(200).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_backend_shapes() {
        let v = Json::parse(r#"{"paused":true,"rows":[{"dbnum":7352,"state":"running","phase":"解析"}],"x":-1.5e2,"s":"a\"b\u4e2d"}"#).unwrap();
        assert_eq!(v.get("paused").bool(), Some(true));
        assert_eq!(v.get("rows").arr()[0].get("dbnum").u64(), Some(7352));
        assert_eq!(v.get("rows").arr()[0].get("phase").str(), Some("解析"));
        assert_eq!(v.get("x").f64(), Some(-150.0));
        assert_eq!(v.get("s").str(), Some("a\"b中"));
        assert!(v.get("missing").is_null());
    }

    /// Spec 041 的队列行：两组数都有的在跑行、只有已完成数的、老后端的行；系统库进度按任务号对上。
    #[test]
    fn queue_rows_read_the_spec_041_cells() {
        let q = Json::parse(
            r#"{
            "rows": [
                {"task_id":"db-1","dbnum":7997,"db_type":"DESI","state":"running","intent":"initialize","start_sesno":0,"end_sesno":448,
                 "model_start_sesno":null,"stage":"ingest_and_generate","started_at":"2026-11-19T15:46:26+08:00",
                 "data_progress":{"done":127564,"total":170086,"unit":"elements"},"units_done":4131,"total_units":6772,"units_failed":2,
                 "source":"node_generate","origin":"node_generate","origin_refno":"24381/535","pause_release":"node_generate"},
                {"task_id":"db-2","dbnum":7998,"state":"held","intent":"apply_window","start_sesno":88,"end_sesno":90,
                 "data_progress":{"done":12,"total":null,"unit":"elements"},"source":"rescan","waiting_on":[7333]},
                {"dbnum":8000,"state":"queued","phase":"解析"}
            ],
            "node_generate_ingest":{"active":[
                {"dbnum":7997,"task_id":"db-1","origin_refno":"24381/535","state":"running",
                 "prerequisites":{"total":5,"done":4,"failed":0,"running_dbnum":7333}}
            ]}
        }"#,
        )
        .unwrap();
        let active = q.at(&["node_generate_ingest", "active"]).arr();
        let rows = q.get("rows").arr();
        let run = queue_row_extra(&rows[0], active);
        let notes = (run.task_id.as_str(), run.db_type.as_str(), run.source.as_str(), run.origin_refno.as_str(), run.pause_release.as_str());
        assert_eq!(notes, ("db-1", "DESI", "node_generate", "24381/535", "node_generate"));
        assert_eq!((run.start_sesno, run.end_sesno, run.model_start_sesno), (Some(0), Some(448), None));
        assert_eq!(run.prerequisites, Some(crate::model::PrereqProgress { total: 5, done: 4, failed: 0, running_dbnum: Some(7333) }));
        let p = run.progress.unwrap();
        assert_eq!((p.stage.as_str(), p.started_at.as_deref()), ("ingest_and_generate", Some("2026-11-19T15:46:26+08:00")));
        assert_eq!((p.data_done, p.data_total, p.units_done, p.units_total, p.units_failed), (Some(127_564), Some(170_086), Some(4_131), Some(6_772), Some(2)));
        let held = queue_row_extra(&rows[1], active);
        assert_eq!((held.waiting_on.as_slice(), held.prerequisites), (&[7333_u32][..], None));
        let p = held.progress.unwrap();
        assert_eq!((p.data_done, p.data_total, p.units_total), (Some(12), None, None), "总数还没出来：只有已完成的数");
        assert_eq!(queue_row_extra(&rows[2], active), crate::model::QueueRowExtra::default(), "老后端的行：新格子全空");
    }

    /// `waiting_on` 里已经出现在队列顶层 `blockers` 的库号记入 `waiting_on_blocked`；不传 blockers 时为空。
    #[test]
    fn waiting_on_blocked_marks_dbnums_that_already_failed() {
        let row = Json::parse(r#"{"dbnum":8000,"waiting_on":[1112,24381,7997]}"#).unwrap();
        let blockers = Json::parse(r#"[{"dbnum":1112},{"dbnum":7997,"state":"failed"}]"#).unwrap();
        let extra = queue_row_extra_with_blockers(&row, &[], blockers.arr());
        assert_eq!(extra.waiting_on, vec![1112, 24381, 7997]);
        assert_eq!(extra.waiting_on_blocked, vec![1112, 7997]);
        assert!(queue_row_extra(&row, &[]).waiting_on_blocked.is_empty());
    }

    /// Spec 043 的队列行：派发门关着时排着的行带 `waiting_on_link`，三种原因原样读进来；没有这格的行是 `None`。
    #[test]
    fn queue_rows_read_the_spec_043_link_wait() {
        let q = Json::parse(
            r#"{"rows": [
                {"task_id":"db-3","dbnum":7997,"state":"queued","waiting_on_link":{"reason":"down","since":"2026-11-20T10:02:13+08:00"}},
                {"task_id":"db-4","dbnum":7998,"state":"queued",
                 "waiting_on_link":{"reason":"settling","since":"2026-11-20T10:02:13+08:00","until":"2026-11-20T10:05:13+08:00"}},
                {"task_id":"db-5","dbnum":7999,"state":"queued","waiting_on_link":{"reason":"unknown"}},
                {"task_id":"db-6","dbnum":8000,"state":"queued"}
            ]}"#,
        )
        .unwrap();
        let rows = q.get("rows").arr();
        let wait = |i: usize| queue_row_extra(&rows[i], &[]).waiting_on_link;
        let row = |reason: &str, since: Option<&str>, until: Option<&str>| {
            Some(crate::model::LinkWaitRow { reason: reason.into(), since: since.map(str::to_owned), until: until.map(str::to_owned) })
        };
        assert_eq!(wait(0), row("down", Some("2026-11-20T10:02:13+08:00"), None));
        assert_eq!(wait(1), row("settling", Some("2026-11-20T10:02:13+08:00"), Some("2026-11-20T10:05:13+08:00")));
        assert_eq!(wait(2), row("unknown", None, None));
        assert_eq!(wait(3), None, "门开着或老后端：没有这格");
    }

    /// Spec 043 的目录依赖一格：在跑的行带 `dependency_write_progress` 时读进两个数，数据那一格不受影响；没有这格是空。
    #[test]
    fn queue_rows_read_the_spec_043_dependency_cell() {
        let q = Json::parse(
            r#"{"rows": [
                {"task_id":"db-7","dbnum":7997,"state":"running","stage":"dependency_write",
                 "data_progress":{"done":42252,"total":42252,"unit":"elements"},
                 "dependency_write_progress":{"done":3,"total":1068,"unit":"transactions"}},
                {"task_id":"db-8","dbnum":7998,"state":"running","stage":"ingest_and_generate",
                 "data_progress":{"done":12,"total":null,"unit":"elements"}}
            ]}"#,
        )
        .unwrap();
        let rows = q.get("rows").arr();
        let p = queue_row_extra(&rows[0], &[]).progress.unwrap();
        assert_eq!((p.data_done, p.data_total, p.dependency_done, p.dependency_total), (Some(42_252), Some(42_252), Some(3), Some(1_068)));
        let p = queue_row_extra(&rows[1], &[]).progress.unwrap();
        assert_eq!((p.dependency_done, p.dependency_total), (None, None));
    }

    /// 任务列表 → 最近完成：只算 24 小时内做完的，失败的写原因，`yielded` 与还在跑的不算，新的在前。
    #[test]
    fn recent_tasks_count_the_last_day() {
        let now = crate::data::parse_iso("2026-11-19T16:00:00+08:00").unwrap();
        let t = Json::parse(
            r#"{"tasks":[
            {"task_id":"a","kind":"data_batch","state":"running","dbnum":7997,"started_at":"2026-11-19T15:46:26+08:00"},
            {"task_id":"b","kind":"data_batch","state":"succeeded","dbnum":7997,"start_sesno":447,"end_sesno":448,
             "started_at":"2026-11-19T15:30:47.400+08:00","finished_at":"2026-11-19T15:31:00+08:00","units_done":2,
             "detail":{"intent":"apply_window"},"result":{"batch":{"added_elements":1,"modified_elements":1,"deleted_elements":0}}},
            {"task_id":"c","kind":"data_batch","state":"failed","dbnum":8000,"end_sesno":39,
             "started_at":"2026-11-19T14:01:55+08:00","finished_at":"2026-11-19T14:02:00+08:00",
             "detail":{"intent":"model_only"},"result":{"batch":{"message":"2 根元素生成失败"}}},
            {"task_id":"d","kind":"data_batch","state":"partial","dbnum":1112,
             "started_at":"2026-11-19T10:00:00+08:00","finished_at":"2026-11-19T10:04:08+08:00","detail":{"intent":"initialize"},
             "data_progress":{"done":170086,"total":170086,"unit":"elements"},"units_done":6772,"units_failed":3},
            {"task_id":"e","kind":"data_batch","state":"yielded","dbnum":7352,"finished_at":"2026-11-19T12:00:00+08:00"},
            {"task_id":"f","kind":"data_batch","state":"failed","dbnum":7352,"finished_at":"2026-11-18T15:59:00+08:00","result":{"error":"panic"}},
            {"task_id":"g","kind":"data_batch","state":"succeeded","dbnum":7352,"finished_at":"2026-11-19T13:00:00+08:00"},
            {"task_id":"g","kind":"data_batch","state":"succeeded","dbnum":7352,"finished_at":"2026-11-19T13:00:00+08:00"}
        ],"has_more":false}"#,
        )
        .unwrap();
        let (rows, counts) = recent_tasks(t.get("tasks").arr(), now);
        assert_eq!(counts, (2, 2), "partial 计入失败");
        let brief: Vec<(&str, u32, bool, &str)> = rows.iter().map(|r| (r.note.as_str(), r.dbnum, r.ok, r.intent.as_str())).collect();
        assert_eq!(
            brief,
            [
                ("新增 1 · 修改 1 · 模型 2 根", 7997, true, "增量"),
                ("2 根元素生成失败", 8000, false, "补模型"),
                ("没有变化", 7352, true, ""),
                ("保存 170,086 个元素 · 模型 6,772 根 · 失败 3 根", 1112, false, "初始化"),
            ]
        );
        assert!(!rows.iter().find(|r| r.dbnum == 1112).unwrap().ok, "partial 计入失败");
        assert_eq!((rows[0].ms, rows[0].start_sesno, rows[0].end_sesno), (Some(12_600), Some(447), Some(448)));
        assert_eq!(rows[2].ms, None, "没有开跑时刻就不写用时");

        let rooted = Json::parse(
            r#"{"tasks":[
            {"task_id":"p","kind":"data_batch","state":"partial","dbnum":9001,
             "finished_at":"2026-11-19T11:00:00+08:00","units_failed":1,
             "result":{"units":[{"root_refno":"24381/9","noun":"EQUI","status":"failed","message":"网格为空"}]}}
        ]}"#,
        )
        .unwrap();
        let (rows, counts) = recent_tasks(rooted.get("tasks").arr(), now);
        assert_eq!(counts, (0, 1));
        assert!(!rows[0].ok);
        assert_eq!(rows[0].note, "1 根没生成成：24381/9（EQUI）：网格为空");

        // 缺少 task_id 的老记录不会被误去重折叠成一条
        let no_id = Json::parse(
            r#"{"tasks":[
            {"kind":"data_batch","state":"succeeded","dbnum":7997,"finished_at":"2026-11-19T15:00:00+08:00"},
            {"kind":"data_batch","state":"succeeded","dbnum":8000,"finished_at":"2026-11-19T14:00:00+08:00"}
        ]}"#,
        )
        .unwrap();
        let (rows, counts) = recent_tasks(no_id.get("tasks").arr(), now);
        assert_eq!(counts, (2, 0));
        assert_eq!(rows.iter().map(|r| r.dbnum).collect::<Vec<_>>(), vec![7997, 8000]);
    }

    #[test]
    fn recent_tasks_preserve_applied_windows_without_changing_partial_failures() {
        let now = crate::data::parse_iso("2026-12-01T16:00:00+08:00").unwrap();
        let body = r#"{"kind":"data_batch","state":"partial","dbnum":7352,"start_sesno":58,"end_sesno":59,
            "finished_at":"2026-12-01T15:59:00+08:00","detail":{"intent":"apply_window"},
            "result":{"status":"partial","batch":{"status":"applied","dbnum":7352,"start_sesno":58,"end_sesno":59}}}"#;
        let (rows, counts) = recent_tasks(&[Json::parse(body).unwrap()], now);
        assert_eq!(counts, (0, 1));
        assert!(!rows[0].ok);
        assert_eq!(rows[0].data_applied, Some(true));
        for bad in [
            body.replace("applied", "skipped"),
            body.replace("partial", "failed"),
            body.replace("partial", "absorbed_by_running"),
            body.replace(r#""result":{"#, r#""result":{"absorbed":true,"#),
            body.replacen("7352", "7333", 1),
            body.replacen(":58", ":57", 1),
            body.replacen(":59,", ":60,", 1),
            body.replace(r#""batch":"#, r#""other":"#),
        ] {
            assert!(!data_window_applied(&Json::parse(&bad).unwrap()), "{bad}");
        }
    }

    /// 失败原因的取法与后端一致：没有批次消息时先看没生成成的根，再看告警的最后一条。
    #[test]
    fn failure_note_follows_the_backend_order() {
        let note = |result: &str| failure_note(&Json::parse(&format!(r#"{{"state":"failed","result":{result}}}"#)).unwrap());
        assert_eq!(note(r#"{"batch":null,"units":[],"warnings":["AIOS_TEST_FAIL_DATA_ENDS"]}"#), "AIOS_TEST_FAIL_DATA_ENDS");
        assert_eq!(
            note(r#"{"units":[{"root_refno":"24384/2541","noun":"EQUI","status":"generated"},{"root_refno":"24384/2529","noun":"EQUI","status":"failed","message":"AIOS_TEST_FAIL_ROOTS"}],"warnings":["别的根未产管"]}"#),
            "1 根没生成成：24384/2529（EQUI）：AIOS_TEST_FAIL_ROOTS"
        );
        assert_eq!(note(r#"{"batch":{"message":"收集失败"},"warnings":["w"]}"#), "收集失败");
        assert_eq!(note(r#"{"batch":null,"warnings":[]}"#), "后端没有给出原因");
    }

    /// 必备数据那一格（ADR-110）：结论、原因、计数三样都读得出来；老后端没有这一格时三样都是空的；这种形态不入库（off）时
    /// 后端不报数；太长的原因只留前 600 字；后端多给的格子（逐库清单、读不出头的文件）不碍事。
    #[test]
    fn parses_essential_data_and_tolerates_backends_without_it() {
        let failed = r#"{"status":"degraded","blocking_conditions":["essential_data"],"essential_data":{
            "verdict":"failed","reason":"DICT 5100：入库失败 3 次，已停止自动重试：文件被占用",
            "settled_at":"2026-11-26T21:30:00+08:00","waited_ms":70635,
            "total":17,"reached":16,"failed":1,"behind":0,
            "libraries":[{"dbnum":5100,"db_type":"DICT","state":"failed","attempts":3}],"unreadable_files":[]}}"#;
        let snap = EssentialSnap::from_health(&Json::parse(failed).unwrap());
        assert_eq!(snap.verdict, "failed");
        assert!(snap.reason.contains("DICT 5100") && snap.reason.contains("已停止自动重试"));
        assert_eq!(snap.counts, Some(crate::model::EssentialCounts { total: 17, reached: 16, failed: 1, behind: 0 }));
        let mut health = crate::model::BackendHealth::default();
        snap.apply(&mut health);
        assert_eq!((health.essential_verdict.as_str(), health.essential_counts.map(|c| c.reached)), ("failed", Some(16)));
        assert_eq!(health.essential_reason, snap.reason);

        let loading = r#"{"essential_data":{"verdict":"loading","reason":"还在入库：SYST 8191（running）","settled_at":null,"waited_ms":null,"total":17,"reached":3,"failed":0,"behind":0,"libraries":[]}}"#;
        let snap = EssentialSnap::from_health(&Json::parse(loading).unwrap());
        assert_eq!((snap.verdict.as_str(), snap.counts.map(|c| (c.total, c.reached))), ("loading", Some((17, 3))));

        // 老后端：健康接口里没有这一格。
        let old = EssentialSnap::from_health(&Json::parse(r#"{"status":"ok","queue_paused":false}"#).unwrap());
        assert_eq!(old, EssentialSnap::default());
        assert!(old.verdict.is_empty() && old.reason.is_empty() && old.counts.is_none());

        // 读透形态不入库：只有结论和一句缘由，没有数。
        let off = EssentialSnap::from_health(&Json::parse(r#"{"essential_data":{"verdict":"off","reason":"读透形态不入库，必备数据直接读库文件"}}"#).unwrap());
        assert_eq!((off.verdict.as_str(), off.counts), ("off", None));

        // 原因太长：只留前 600 字（按字数，不按字节）。
        let long = format!(r#"{{"essential_data":{{"verdict":"failed","reason":"{}","total":1,"reached":0}}}}"#, "库".repeat(900));
        let snap = EssentialSnap::from_health(&Json::parse(&long).unwrap());
        assert_eq!(snap.reason.chars().count(), EssentialSnap::REASON_MAX_CHARS);
        assert_eq!(snap.counts, Some(crate::model::EssentialCounts { total: 1, reached: 0, failed: 0, behind: 0 }));
    }

    #[test]
    fn parses_room_build_and_normalizes_startup_pending() {
        let raw = r#"{
            "room_build": {
                "resident": {
                    "status": "loading",
                    "phase": "source-snapshot",
                    "generation": "g1",
                    "rooms": 3,
                    "registered_panels": 10,
                    "panels_ready": 4,
                    "problems": ["a", "b"],
                    "last_failure": null,
                    "progress": {
                        "phase": "source-snapshot",
                        "files_done": 1, "files_total": 2,
                        "meshes_done": 0, "meshes_total": 9,
                        "dbnums_done": 0, "dbnums_total": 5,
                        "edge_recompute_in_flight": false
                    }
                },
                "alignment_debt": { "owed_dbnums": [1112, 7997] }
            }
        }"#;
        let room = RoomSnap::from_health(&Json::parse(raw).unwrap());
        assert_eq!(room.status, "loading");
        assert_eq!(room.phase, "source-snapshot");
        assert_eq!((room.rooms, room.panels_ready, room.panels_total, room.owed), (3, 4, 10, 2));
        assert!(room.stage_line().contains("source-snapshot"));
        assert!(room.init_block(false).unwrap().contains("正在初始化"));

        let edge = r#"{"room_build":{"resident":{"status":"loading","phase":"mesh-warm","progress":{"edge_recompute_in_flight":true,"dbnums_done":2,"dbnums_total":8}}}}"#;
        let room = RoomSnap::from_health(&Json::parse(edge).unwrap());
        assert!(room.edge);
        assert_eq!(room.phase, "edge-recompute");
        assert_eq!(room.stage_line(), "房间模型：edge-recompute 2/8");

        let blocked = r#"{"room_build":{"resident":{"status":"blocked","problems":["缺房间树"],"last_failure":{"reason":"空间树写失败","at":"t"}}}}"#;
        let room = RoomSnap::from_health(&Json::parse(blocked).unwrap());
        assert_eq!(room.error, "空间树写失败");
        assert!(room.init_block(false).unwrap().contains("未通过"));

        let unsupported = r#"{"room_build":{"resident":{"status":"unsupported","reason":"project_hd/project_hh feature is absent"}}}"#;
        assert_eq!(
            RoomSnap::from_health(&Json::parse(unsupported).unwrap()).error,
            "project_hd/project_hh feature is absent"
        );

        let site_off = r#"{"room_build":{"resident":{"status":"disabled","enabled":false,"source":"本进程算不了房间（本站点关了房间：DbOption.toml 里 room_enabled = false，常驻房间模型不建）"}}}"#;
        let room = RoomSnap::from_health(&Json::parse(site_off).unwrap());
        assert_eq!(room.status, "disabled");
        assert!(room.error.contains("room_enabled = false"), "{}", room.error);
        assert!(room.init_block(false).is_none(), "关了房间不挡生成模型");
        let not_yet = r#"{"room_build":{"resident":{"status":"disabled","source":"startup-not-evaluated"}}}"#;
        assert_eq!(RoomSnap::from_health(&Json::parse(not_yet).unwrap()).error, "");

        let pending = r#"{"room_build":{"resident":{"status":"disabled","phase":""}},"initialization":{"startup_rooms_pending":true}}"#;
        let room = RoomSnap::from_health(&Json::parse(pending).unwrap());
        assert_eq!((room.status.as_str(), room.phase.as_str()), ("loading", "startup-pending"));

        let many: String = (0..20).map(|i| format!("\"p{i}\"")).collect::<Vec<_>>().join(",");
        let capped = format!(r#"{{"room_build":{{"resident":{{"status":"degraded","problems":[{many}]}}}}}}"#);
        assert_eq!(RoomSnap::from_health(&Json::parse(&capped).unwrap()).problems.len(), 16);
        assert!(RoomSnap::from_health(&Json::parse(r#"{"status":"ok"}"#).unwrap()).status.is_empty());
    }

    /// 房间代号进面板的健康信息：健康接口报了就带上、换了一代跟着变；没报（老后端、没有房间那一节）是空串，不留着上一次的值。
    #[test]
    #[cfg(feature = "remote")]
    fn runtime_exposes_only_supported_metrics() {
        let raw = r#"{"model_cache":{"memory_budget":{"limit_bytes":1234,"level":2,"enforce":true,"surrealdb":{"sample":{"limit_bytes":2222,"level":3}}}},"model_concurrency":{"effective_root_inflight":2,"root_inflight_max":4},"geometry_concurrency":{"active":1,"quota":3}}"#;
        let out = runtime_resources(&Json::parse(raw).unwrap()).unwrap();
        assert_eq!(out.budget_bytes,Some(1234));
        assert_eq!(out.database_level,Some(3));
        assert_eq!(out.enforce,Some(true));
        assert_eq!(out.model_active_limit,Some(2));
        assert_eq!(out.geometry_max,Some(3));
        assert_eq!(runtime_resources(&Json::parse("{}").unwrap()),None);
    }

    #[test]
    fn room_generation_reaches_the_backend_health() {
        let read = |raw: &str| RoomSnap::from_health(&Json::parse(raw).unwrap());
        let mut h = crate::model::BackendHealth::default();
        read(r#"{"room_build":{"resident":{"status":"ready","generation":"g7","rooms":3}}}"#).apply(&mut h);
        assert_eq!((h.room_status.as_str(), h.room_generation.as_str()), ("ready", "g7"));
        read(r#"{"room_build":{"resident":{"status":"ready","generation":"g8","rooms":3}}}"#).apply(&mut h);
        assert_eq!(h.room_generation, "g8");
        read(r#"{"room_build":{"resident":{"status":"ready","rooms":3}}}"#).apply(&mut h);
        assert_eq!((h.room_status.as_str(), h.room_generation.as_str()), ("ready", ""));

        let mut h = crate::model::BackendHealth { room_generation: "g8".into(), ..Default::default() };
        read(r#"{"status":"ok"}"#).apply(&mut h);
        assert_eq!((h.room_status.as_str(), h.room_generation.as_str()), ("", ""));
    }

    // ── 重新初始化的回执（room_build.reinit）与认定的三个数、规则：样例照隔离环境里实际读到的形状 ──

    const FUNNEL_RULE: &str = r#""funnel":{"candidates":7339,"keyword_hits":215,"compliant":215},"rule":{"room_noun":"FRMW","panel_depth":2,"key_words":["-RM"],"name_rule":"^[A-Z]\\d{3}$","name_rule_text":"房间号须为 1 位大写字母加 3 位数字，如 R972"}"#;
    const READY: &str = r#""status":"ready","phase":"ready","generation":"g2","rooms":215,"registered_panels":230,"panels_ready":230,"progress":{"phase":"mesh-warm","files_done":29,"files_total":29,"meshes_done":230,"meshes_total":230,"meshes_failed":0,"panels_done":230,"panels_total":230,"dbnums_done":29,"dbnums_total":29,"edge_recompute_in_flight":false}"#;
    const CLEAR: &str = r#"{"room_relate":63632,"room_panel_relate":230,"room_panel_anchor":230,"alignment_rows":29,"cache_files":489}"#;
    const GENERATE: &str = r#"{"libraries_declared":29,"libraries_scanned":29,"libraries_missing":[],"rooms":215,"anchors":{"rooms":215,"panels":230,"error":null},"generation":"g2","duration_ms":3620,"funnel":{"candidates":7339,"keyword_hits":215,"compliant":215},"policy":"regenerate","groups_from_cache":0,"groups_rescanned":29,"panels":230,"panels_from_cache":0,"panels_regenerated":230,"panels_without_geometry":0,"panels_failed":0,"failed_panels":[]}"#;
    const STARTED: &str = "2026-11-18T15:01:05.123+08:00";
    const FINISHED: &str = "2026-11-18T15:03:46.500+08:00";

    /// `resident` 是 resident 对象里面的内容，`reinit` 是一整个 JSON 值。
    fn health(resident: &str, reinit: &str) -> RoomSnap {
        let raw = format!("{{\"room_build\":{{\"resident\":{{{resident}}},\"reinit\":{reinit}}}}}");
        RoomSnap::from_health(&Json::parse(&raw).unwrap_or_else(|e| panic!("样例不是合法的 JSON（{e}）：{raw}")))
    }

    #[test]
    fn parses_a_running_reinit_with_funnel_rule_and_panel_progress() {
        let resident = format!(
            r#""status":"loading","phase":"loading","generation":"g1","rooms":0,"registered_panels":230,"panels_ready":0,"progress":{{"phase":"panel-generate","files_done":29,"files_total":29,"meshes_done":0,"meshes_total":0,"panels_done":57,"panels_total":230,"dbnums_done":0,"dbnums_total":0,"edge_recompute_in_flight":false}},{FUNNEL_RULE}"#
        );
        // 清单在开始逐库重算时才定：这时回执里已经有 recompute 这一段，但 targets 还是 0
        let reinit = format!(
            r#"{{"state":"running","stage":"panel-generate","trigger":"api","started_at":"{STARTED}","finished_at":null,"duration_ms":null,"error":null,"persisted":true,"clear_committed":true,"cleared_before":false,"clear":{CLEAR},"startup":null,"generate":null,"recompute":{{"sources":{{"registered":29}},"targets":0,"succeeded":0,"failed":0,"relations":0,"libraries":[],"record_written":false,"duration_ms":null}}}}"#
        );
        let room = health(&resident, &reinit);
        assert_eq!((room.status.as_str(), room.phase.as_str()), ("loading", "panel-generate"));
        assert_eq!(room.progress(), (57, 230));
        assert_eq!(room.stage_line(), "房间模型：panel-generate 面板 57/230");
        assert!(room.busy());
        assert_eq!(room.funnel, Some(crate::model::RoomFunnel { candidates: 7339, keyword_hits: 215, compliant: 215 }));
        let rule = room.rule.clone().unwrap();
        assert_eq!((rule.room_noun.as_str(), rule.panel_depth, rule.key_words.clone()), ("FRMW", 2, vec!["-RM".to_string()]));
        assert!(rule.name_rule_text.contains("R972"));
        let r = room.reinit.clone().unwrap();
        assert_eq!((r.state.as_str(), r.stage.as_str(), r.started_at.as_str()), ("running", "panel-generate", STARTED));
        assert!(r.cleared && r.in_progress() && !r.succeeded());
        assert_eq!(r.clear, "房间关系 63,632 行、面板关系 230 行、面板锚点 230 行、对齐标记 29 个库、缓存文件 489 个");
        assert_eq!((r.generate.as_str(), r.recompute.as_str()), ("", ""));
        assert_eq!((r.rooms, r.panels, r.libraries, r.duration_ms), (None, None, None, None));
        assert!(r.finished_at.is_empty() && r.error.is_empty() && r.startup_action.is_empty());

        let mut h = crate::model::BackendHealth::default();
        room.apply(&mut h);
        assert_eq!((h.room_progress_done, h.room_progress_total), (57, 230));
        assert!(h.room_funnel.is_some() && h.room_rule.is_some() && h.room_reinit.is_some());
        assert!(h.room_busy());

        // clear 这一步不报数：阶段行只有阶段名，进度是 0 / 0
        let clearing = health(r#""status":"loading","phase":"loading","progress":{"phase":"clear"}"#, &format!(r#"{{"state":"running","stage":"clear","started_at":"{STARTED}","clear":null,"generate":null,"recompute":null}}"#));
        assert_eq!(clearing.stage_line(), "房间模型：clear");
        assert_eq!(clearing.progress(), (0, 0));
        let r = clearing.reinit.unwrap();
        assert!(!r.cleared);
        assert_eq!((r.clear.as_str(), r.generate.as_str(), r.recompute.as_str()), ("", "", ""));

        // 盘上的缓存先删完，库内清理那笔事务还没提交：行数还没有，说「正在删」，不说「没记下」
        let deleting = health(
            r#""status":"loading","phase":"loading","progress":{"phase":"clear"}"#,
            &format!(
                r#"{{"state":"running","stage":"clear","started_at":"{STARTED}","clear_committed":false,"cleared_before":false,"clear":{{"room_relate":null,"room_panel_relate":null,"room_panel_anchor":null,"alignment_rows":null,"cache_files":489}},"generate":null,"recompute":null}}"#
            ),
        );
        let r = deleting.reinit.unwrap();
        assert!(!r.cleared && r.in_progress());
        assert_eq!(r.clear, "盘上的缓存文件删了 489 个，库里的房间数据正在删");
    }

    #[test]
    fn parses_finished_receipts_into_one_line_per_section() {
        let done = format!(
            r#"{{"state":"succeeded","stage":"done","started_at":"{STARTED}","finished_at":"{FINISHED}","duration_ms":161377,"error":null,"clear_committed":true,"cleared_before":false,"clear":{CLEAR},"startup":null,"generate":{GENERATE},"recompute":{{"targets":29,"succeeded":29,"failed":0,"relations":72265,"libraries":[{{"dbnum":1112,"stamped":true,"detail":"","relations":100}}],"record_written":true,"duration_ms":157000}}}}"#
        );
        let room = health(&format!("{READY},{FUNNEL_RULE}"), &done);
        let r = room.reinit.clone().unwrap();
        assert_eq!(r.generate, "扫了 29 / 29 个库；候选 7,339 → 命中 215 → 合规 215；215 间房、230 块面板（重新生成 230、无几何 0、失败 0）");
        assert_eq!(r.recompute, "29 个库：成功 29、失败 0，写入 72,265 条关系");
        assert_eq!((r.rooms, r.panels, r.libraries, r.libraries_failed, r.duration_ms), (Some(215), Some(230), Some(29), 0, Some(161_377)));
        assert!(r.succeeded() && !r.in_progress());
        assert!(!room.busy());
        assert_eq!(room.summary_line(), "重新初始化完成：215 间房、230 块面板、重算 29 个库、用时 2 分 41 秒");
        assert_eq!(room.status_line(), "房间模型已就绪：215 间房 · 230/230 块面板");

        // 有库没算成：点名，带上那个库自己的说法
        let failed = format!(
            r#"{{"state":"failed","stage":"edge-recompute","started_at":"{STARTED}","finished_at":"{FINISHED}","duration_ms":170000,"error":"1 个库的房间关系没算成：9999（原因见逐库结果）","clear_committed":true,"cleared_before":false,"clear":{CLEAR},"startup":null,"generate":{GENERATE},"recompute":{{"targets":30,"succeeded":29,"failed":1,"relations":72265,"libraries":[{{"dbnum":1112,"stamped":true,"detail":""}},{{"dbnum":9999,"stamped":false,"detail":"库上有模型行，但折不出根清单，本轮不盖章"}}],"record_written":false,"duration_ms":160000}}}}"#
        );
        let r = health(READY, &failed).reinit.unwrap();
        assert_eq!(r.recompute, "30 个库：成功 29、失败 1，写入 72,265 条关系；没算成：9999（库上有模型行，但折不出根清单，本轮不盖章）");
        assert_eq!((r.libraries, r.libraries_failed), (Some(30), 1));
        assert!(r.error.starts_with("1 个库的房间关系没算成") && !r.in_progress() && !r.succeeded());

        // 没扫全、有读缓存的面板、锚点没回填上：都写在「重新生成」那一句里
        let partial = r#"{"state":"failed","stage":"mesh-warm","started_at":"t","clear_committed":true,"clear":{"room_relate":1,"room_panel_relate":2,"room_panel_anchor":3},"generate":{"libraries_declared":8,"libraries_scanned":6,"libraries_missing":[7001,7002],"rooms":4,"panels":1234,"panels_from_cache":34,"panels_regenerated":1200,"panels_without_geometry":2,"panels_failed":1,"anchors":{"rooms":4,"panels":0,"error":"写库失败"}},"recompute":null}"#;
        let r = health(READY, partial).reinit.unwrap();
        assert_eq!(r.clear, "房间关系 1 行、面板关系 2 行、面板锚点 3 行");
        assert_eq!(r.generate, "扫了 6 / 8 个库（缺 7001、7002）；4 间房、1,234 块面板（重新生成 1,200、读缓存 34、无几何 2、失败 1）；面板锚点没回填上");

        // 清理没做成就停了（清缓存卡在某一项上，或库内清理回滚）：库里的没有删，不说「行数没记下」
        let stuck = r#"{"state":"failed","stage":"clear","started_at":"t","error":"清理盘上的房间输入缓存失败：删不掉 a.json","clear_committed":false,"cleared_before":false,"clear":{"room_relate":null,"room_panel_relate":null,"room_panel_anchor":null,"alignment_rows":null,"cache_files":3},"generate":null,"recompute":null}"#;
        let r = health(READY, stuck).reinit.unwrap();
        assert!(!r.cleared && !r.in_progress());
        assert_eq!(r.clear, "盘上的缓存文件删了 3 个，库里的房间数据这一次没有删");

        // 原因太长：截到 600 个字，补省略号
        let long = format!(r#"{{"state":"failed","stage":"source-snapshot","started_at":"t","error":"{}"}}"#, "长".repeat(700));
        let r = health(READY, &long).reinit.unwrap();
        assert_eq!(r.error.chars().count(), 601);
        assert!(r.error.ends_with('…'));
    }

    #[test]
    fn parses_interrupted_receipts_and_the_startup_completion() {
        // 被杀掉的一趟重启后从库里读回：只知道清过，行数没记下
        let lost = r#"{"room_relate":null,"room_panel_relate":null,"room_panel_anchor":null,"alignment_rows":null,"cache_files":489}"#;
        let base = format!(r#""state":"interrupted","stage":"clear","started_at":"{STARTED}","finished_at":null,"duration_ms":null,"error":"进程在这一次做完之前没了（重启后从库里读回）","clear_committed":true,"cleared_before":false,"clear":{lost},"generate":null,"recompute":null"#);
        let room = health(READY, &format!("{{{base},\"startup\":null}}"));
        let r = room.reinit.clone().unwrap();
        assert_eq!(r.clear, "删掉的行数没记下、缓存文件 489 个");
        assert!(r.cleared && !r.completing() && !r.in_progress());
        assert!(!room.busy());
        // 早于 clear_committed 这一格的回执分不出提交了没有：照旧说「没记下」
        let old = format!(r#"{{"state":"interrupted","stage":"clear","started_at":"{STARTED}","clear":{lost},"generate":null,"recompute":null}}"#);
        assert_eq!(health(READY, &old).reinit.unwrap().clear, "删掉的行数没记下、缓存文件 489 个");

        // 模型装好后补齐开张：状态还是「被中断」，但算在忙，生成要挡住
        let room = health(READY, &format!(r#"{{{base},"startup":{{"at":"{FINISHED}","action":"recompute","duration_ms":null,"error":null}}}}"#));
        let r = room.reinit.clone().unwrap();
        assert_eq!((r.startup_action.as_str(), r.startup_duration_ms), ("recompute", None));
        assert!(r.completing() && r.in_progress());
        assert!(room.busy());
        assert!(room.init_block(false).unwrap().contains("正在初始化"));

        // 补齐没做成：不再算忙，留着原因
        let room = health(READY, &format!(r#"{{{base},"startup":{{"at":"{FINISHED}","action":"recompute","duration_ms":812,"error":"库 7997 没算成"}}}}"#));
        let r = room.reinit.clone().unwrap();
        assert_eq!((r.startup_duration_ms, r.startup_error.as_str()), (Some(812), "库 7997 没算成"));
        assert!(!r.completing() && !room.busy());

        // 逐库重算在中断前已经做完：只补收尾，清单那一格是 0，不说成「重算 0 个库」
        let finish_only = format!(
            r#"{{"state":"completed_at_startup","stage":"done","started_at":"{STARTED}","finished_at":"{FINISHED}","duration_ms":null,"error":null,"clear_committed":true,"cleared_before":false,"clear":{lost},"startup":{{"at":"{FINISHED}","action":"finish-only","duration_ms":348,"error":null}},"generate":{GENERATE},"recompute":{{"targets":0,"succeeded":0,"libraries_with_models":2,"libraries_with_models_recomputed":0,"record_written":true,"duration_ms":null}}}}"#
        );
        let room = health(READY, &finish_only);
        let r = room.reinit.clone().unwrap();
        assert_eq!(r.recompute, "逐库重算在中断前已经做完，这次只补了收尾");
        assert_eq!((r.libraries, r.duration_ms, r.startup_duration_ms), (None, None, Some(348)));
        assert!(r.succeeded() && !room.busy());
        assert!(room.summary_line().starts_with("重新初始化完成：215 间房、230 块面板"));
        assert!(!room.summary_line().contains("重算 0 个库"));
    }

    #[test]
    fn old_backends_and_missing_receipts_read_as_before() {
        // 老后端：没有 reinit、funnel、rule，进度里也没有 panels_*
        let old = r#"{"room_build":{"resident":{"status":"ready","phase":"ready","generation":"g1","rooms":3,"registered_panels":10,"panels_ready":10,"progress":{"phase":"mesh-warm","files_done":2,"files_total":2,"meshes_done":9,"meshes_total":9,"dbnums_done":5,"dbnums_total":5,"edge_recompute_in_flight":false}}}}"#;
        let room = RoomSnap::from_health(&Json::parse(old).unwrap());
        assert_eq!((room.funnel, room.rule.clone(), room.reinit.clone()), (None, None, None));
        assert!(!room.reinit_known);
        assert_eq!((room.gen_done, room.gen_total), (0, 0));
        assert_eq!(room.progress(), (9, 9));
        assert!(!room.busy());
        assert_eq!(room.summary_line(), "房间模型已就绪：3 间房 · 10/10 块面板");
        let mut h = crate::model::BackendHealth::default();
        room.apply(&mut h);
        assert!(h.room_funnel.is_none() && h.room_rule.is_none() && h.room_reinit.is_none());
        assert_eq!((h.room_progress_done, h.room_progress_total), (9, 9));
        assert!(!h.room_busy());

        // 新后端但从没做过：reinit 是 null；空对象也当没有
        assert_eq!(health(READY, "null").reinit, None);
        assert_eq!(health(READY, "{}").reinit, None);
        // 那一格在就是会写回执的后端，哪怕一次都没做过
        assert!(health(READY, "null").reinit_known && health(READY, "{}").reinit_known);
        // 有缺口时做成了：摘要后面带上缺口
        let degraded = r#""status":"degraded","phase":"ready","rooms":3,"registered_panels":10,"panels_ready":9,"problems":["1 块面板没有网格"]"#;
        let ok = format!(r#"{{"state":"succeeded","stage":"done","started_at":"{STARTED}","finished_at":"{FINISHED}","duration_ms":900,"generate":{{"rooms":3,"panels":10}},"recompute":{{"targets":2,"succeeded":2,"failed":0}}}}"#);
        let line = health(degraded, &ok).summary_line();
        assert!(line.starts_with("重新初始化完成：3 间房、10 块面板、重算 2 个库"), "{line}");
        assert!(line.ends_with("（房间模型有缺口：1 块面板没有网格）"), "{line}");
    }

    // ── 任务成败的判定（RoomWatcher） ──

    fn receipt(state: &str, started: &str) -> crate::model::RoomReinit {
        crate::model::RoomReinit { state: state.into(), started_at: started.into(), cleared: true, ..Default::default() }
    }

    fn snap(status: &str, generation: &str, edge: bool, reinit: Option<crate::model::RoomReinit>) -> RoomSnap {
        RoomSnap { status: status.into(), generation: generation.into(), edge, rooms: 215, panels_ready: 230, panels_total: 230, reinit, ..Default::default() }
    }

    fn done(w: RoomWatch) -> (bool, String) {
        match w {
            RoomWatch::Done { ok, line } => (ok, line),
            RoomWatch::Wait => panic!("还在等，没有下结论"),
        }
    }

    #[test]
    fn watcher_follows_this_runs_receipt_to_success() {
        // 触发之前：上一趟（A）做成过，模型就绪
        let before = snap("ready", "g1", false, Some(receipt("succeeded", "A")));
        let mut w = RoomWatcher::new(&before);
        // 还是上一趟的回执、模型没动：不能拿上一趟的「成功」当这一趟的结果
        assert_eq!(w.step(&before), RoomWatch::Wait);
        assert_eq!(w.step(&snap("loading", "g1", false, Some(receipt("running", "B")))), RoomWatch::Wait);
        assert_eq!(w.step(&snap("ready", "g2", true, Some(receipt("running", "B")))), RoomWatch::Wait);
        let mut ok = receipt("succeeded", "B");
        ok.rooms = Some(215);
        ok.panels = Some(230);
        ok.libraries = Some(29);
        ok.duration_ms = Some(161_377);
        // 回执已经收尾、「在飞」的旗还没放：再等一眼
        assert_eq!(w.step(&snap("ready", "g2", true, Some(ok.clone()))), RoomWatch::Wait);
        let (good, line) = done(w.step(&snap("ready", "g2", false, Some(ok.clone()))));
        assert!(good);
        assert_eq!(line, "重新初始化完成：215 间房、230 块面板、重算 29 个库、用时 2 分 41 秒");

        // 做完了但模型不可用：算失败
        let mut w = RoomWatcher::new(&before);
        let mut blocked = snap("blocked", "g2", false, Some(ok));
        blocked.error = "空间树写失败".into();
        let (good, line) = done(w.step(&blocked));
        assert!(!good);
        assert!(line.contains("空间树写失败"), "{line}");
    }

    #[test]
    fn watcher_reports_failures_with_the_reason() {
        let before = snap("ready", "g1", false, None);
        let mut w = RoomWatcher::new(&before);
        let mut failed = receipt("failed", "B");
        failed.stage = "source-snapshot".into();
        failed.error = "重新生成房间模型失败：读文件侧房间分组失败".into();
        let (good, line) = done(w.step(&snap("blocked", "g1", false, Some(failed))));
        assert!(!good);
        assert!(line.starts_with("重新初始化失败：重新生成房间模型失败：读文件侧房间分组失败。"), "{line}");
        assert!(line.contains("再执行一次「重新初始化房间模型」"), "{line}");

        // 有库没算成：结论里带上「重算」那一句，句号不重复
        let mut w = RoomWatcher::new(&before);
        let mut partly = receipt("failed", "B");
        partly.stage = "edge-recompute".into();
        partly.error = "1 个库的房间关系没算成：9999（原因见逐库结果）".into();
        partly.libraries = Some(30);
        partly.libraries_failed = 1;
        partly.recompute = "30 个库：成功 29、失败 1；没算成：9999（折不出根清单）".into();
        let (good, line) = done(w.step(&snap("degraded", "g2", false, Some(partly))));
        assert!(!good);
        assert!(line.contains("。重算：30 个库：成功 29、失败 1；没算成：9999（折不出根清单）。"), "{line}");
        assert!(!line.contains("。。"), "{line}");
    }

    #[test]
    fn watcher_waits_for_the_startup_completion_after_an_interruption() {
        let before = snap("ready", "g1", false, Some(receipt("succeeded", "A")));
        let mut cut = receipt("interrupted", "B");
        cut.stage = "clear".into();
        cut.error = "进程在这一次做完之前没了（重启后从库里读回）".into();
        let mut completing = cut.clone();
        completing.startup_action = "recompute".into();

        // 后端重启：模型装载中 → 补齐中 → 补齐完
        let mut w = RoomWatcher::new(&before);
        assert_eq!(w.step(&snap("loading", "", false, Some(cut.clone()))), RoomWatch::Wait);
        assert_eq!(w.step(&snap("ready", "g2", false, Some(cut.clone()))), RoomWatch::Wait);
        assert_eq!(w.step(&snap("ready", "g2", true, Some(completing.clone()))), RoomWatch::Wait);
        let mut ok = receipt("completed_at_startup", "B");
        ok.rooms = Some(215);
        ok.panels = Some(230);
        ok.libraries = Some(29);
        ok.startup_action = "recompute".into();
        ok.startup_duration_ms = Some(158_000);
        let (good, line) = done(w.step(&snap("ready", "g2", false, Some(ok))));
        assert!(good);
        assert!(line.starts_with("重新初始化完成：215 间房、230 块面板、重算 29 个库"), "{line}");

        // 补齐一直没开张：多看几眼后报「被中断」
        let mut w = RoomWatcher::new(&before);
        let idle = snap("ready", "g2", false, Some(cut.clone()));
        for _ in 0..3 {
            assert_eq!(w.step(&idle), RoomWatch::Wait);
        }
        let (good, line) = done(w.step(&idle));
        assert!(!good);
        assert!(line.starts_with("重新初始化被中断：进程在这一次做完之前没了"), "{line}");
        assert!(line.contains("后端启动时会自动补齐"), "{line}");

        // 补齐没做成：马上报失败，带补齐的原因
        let mut w = RoomWatcher::new(&before);
        let mut broken = completing.clone();
        broken.startup_duration_ms = Some(812);
        broken.startup_error = "库 7997 没算成".into();
        let (good, line) = done(w.step(&snap("ready", "g2", false, Some(broken))));
        assert!(!good);
        assert!(line.contains("后端重启后的补齐没做成：库 7997 没算成"), "{line}");

        // 清理之前就停了：原有数据没动，不用等补齐
        let mut w = RoomWatcher::new(&before);
        let mut untouched = cut.clone();
        untouched.cleared = false;
        let (good, line) = done(w.step(&snap("ready", "g1", false, Some(untouched))));
        assert!(!good);
        assert!(line.contains("原有的房间数据没有动"), "{line}");
    }

    #[test]
    fn watcher_keeps_the_old_criteria_without_a_receipt() {
        let before = snap("ready", "g1", false, None);
        let mut w = RoomWatcher::new(&before);
        assert_eq!(w.step(&snap("ready", "g1", false, None)), RoomWatch::Wait);
        assert_eq!(w.step(&snap("loading", "g1", false, None)), RoomWatch::Wait);
        assert_eq!(w.step(&snap("ready", "g2", true, None)), RoomWatch::Wait);
        assert_eq!(done(w.step(&snap("ready", "g2", false, None))), (true, "房间模型已就绪：215 间房 · 230/230 块面板".to_string()));

        // 没看到它忙，但模型换了代号：也算做完
        let mut w = RoomWatcher::new(&before);
        assert!(done(w.step(&snap("degraded", "g2", false, None))).0);

        // 触发前没有代号：看满 6 眼才认
        let mut w = RoomWatcher::new(&snap("ready", "", false, None));
        for _ in 0..5 {
            assert_eq!(w.step(&snap("ready", "", false, None)), RoomWatch::Wait);
        }
        assert!(done(w.step(&snap("ready", "", false, None))).0);

        // 未通过：报原因
        let mut w = RoomWatcher::new(&before);
        let mut blocked = snap("blocked", "g1", false, None);
        blocked.error = "空间树写失败".into();
        assert_eq!(done(w.step(&blocked)), (false, "空间树写失败".to_string()));
    }

    /// 会写回执的后端（健康接口里有回执那一格）一次都没做过时的那一眼。
    fn never_ran(status: &str, generation: &str) -> RoomSnap {
        RoomSnap { reinit_known: true, ..snap(status, generation, false, None) }
    }

    /// 还没清库的那一趟（`receipt` 缺省当成清过的）。
    fn uncleared(state: &str, started: &str) -> crate::model::RoomReinit {
        crate::model::RoomReinit { cleared: false, ..receipt(state, started) }
    }

    /// 连着喂同一眼，直到下结论；返回结论和喂了几眼。
    fn settle(w: &mut RoomWatcher, room: &RoomSnap) -> (bool, String, u32) {
        for looks in 1..=10 {
            if let RoomWatch::Done { ok, line } = w.step(room) {
                return (ok, line, looks);
            }
        }
        panic!("喂了 10 眼还没有结论");
    }

    #[test]
    fn watcher_does_not_take_a_lost_receipt_for_success() {
        let before = snap("ready", "g1", false, Some(receipt("succeeded", "A")));
        let back_to_a = snap("ready", "g1", false, Some(receipt("succeeded", "A")));

        // 后端在清掉旧数据之前重启：这一趟见过，重启后报回的是上一趟的回执——清理没有提交，旧数据没动
        let mut w = RoomWatcher::new(&before);
        assert_eq!(w.step(&snap("loading", "g1", false, Some(uncleared("running", "B")))), RoomWatch::Wait);
        assert_eq!(w.step(&snap("loading", "", false, Some(receipt("succeeded", "A")))), RoomWatch::Wait);
        // 模型装好之后连着三眼都读不到才下结论
        let (good, line, looks) = settle(&mut w, &back_to_a);
        assert_eq!((good, looks), (false, 3));
        assert_eq!(line, LOST_BEFORE_CLEAR);
        assert!(line.contains("库里原有的房间数据没有动"), "{line}");

        // 以前一次都没做过：重启后干脆没有回执。两种可能都说，下一步是再做一次
        let mut w = RoomWatcher::new(&never_ran("ready", "g1"));
        assert_eq!(w.step(&snap("loading", "g1", false, Some(uncleared("running", "B")))), RoomWatch::Wait);
        let (good, line, looks) = settle(&mut w, &never_ran("ready", "g1"));
        assert_eq!((good, looks), (false, 3));
        assert_eq!(line, LOST_NO_RECEIPT);
        assert!(line.contains("后端启动时没读出回执也会这样") && line.contains("把它做完"), "{line}");

        // 最后一次读到这一趟时它已经清过库：不说「没有动」，不管重启后报的是什么
        for after in [never_ran("ready", "g1"), back_to_a.clone()] {
            let mut w = RoomWatcher::new(&before);
            assert_eq!(w.step(&snap("loading", "", false, Some(receipt("running", "B")))), RoomWatch::Wait);
            let (good, line, _) = settle(&mut w, &after);
            assert!(!good);
            assert_eq!(line, LOST_AFTER_CLEAR);
            assert!(!line.contains("没有动"), "{line}");
        }

        // 报的是没见过的另一趟（别处又触发了一次）：等它落定，结局说不准，也不说「没有动」
        let mut w = RoomWatcher::new(&before);
        assert_eq!(w.step(&snap("loading", "g1", false, Some(uncleared("running", "B")))), RoomWatch::Wait);
        assert_eq!(w.step(&snap("loading", "", false, Some(receipt("running", "C")))), RoomWatch::Wait);
        let (good, line, looks) = settle(&mut w, &snap("ready", "g2", false, Some(receipt("succeeded", "C"))));
        assert_eq!((good, looks), (false, 3));
        assert_eq!(line, LOST_REPLACED);
        assert!(!line.contains("没有动"), "{line}");

        // 读不到的时候模型不可用：报模型的原因
        let mut w = RoomWatcher::new(&before);
        assert_eq!(w.step(&snap("loading", "g1", false, Some(uncleared("running", "B")))), RoomWatch::Wait);
        let mut blocked = snap("blocked", "", false, Some(receipt("succeeded", "A")));
        blocked.error = "空间树写失败".into();
        assert_eq!(done(w.step(&blocked)), (false, "空间树写失败".to_string()));
    }

    #[test]
    fn watcher_keeps_a_finished_run_when_another_one_takes_over() {
        // 这一趟已经做完（「在飞」的旗还没放）才被另一趟顶掉：结局不会再变，照这一趟最后读到的回执报
        let before = snap("ready", "g1", false, Some(receipt("succeeded", "A")));
        let mut mine = receipt("succeeded", "B");
        mine.rooms = Some(215);
        mine.panels = Some(230);
        mine.libraries = Some(29);
        mine.duration_ms = Some(161_377);
        let mut other = receipt("succeeded", "C");
        other.rooms = Some(7);
        let mut w = RoomWatcher::new(&before);
        assert_eq!(w.step(&snap("ready", "g2", true, Some(mine))), RoomWatch::Wait);
        assert_eq!(w.step(&snap("loading", "g2", false, Some(receipt("running", "C")))), RoomWatch::Wait);
        let (good, line) = done(w.step(&snap("ready", "g3", false, Some(other))));
        assert!(good);
        assert_eq!(line, "重新初始化完成：215 间房、230 块面板、重算 29 个库、用时 2 分 41 秒");
    }

    #[test]
    fn watcher_expects_a_receipt_from_a_backend_that_writes_them() {
        let before = snap("ready", "g1", false, Some(receipt("succeeded", "A")));
        let back_to_a = snap("ready", "g1", false, Some(receipt("succeeded", "A")));

        // 后端刚答应完就重启了：这一趟的回执一眼都没见到，重启后报的还是上一趟的。只看状态会当成做完了
        let mut w = RoomWatcher::new(&before);
        assert_eq!(w.step(&snap("loading", "", false, Some(receipt("succeeded", "A")))), RoomWatch::Wait);
        let (good, line, looks) = settle(&mut w, &back_to_a);
        assert_eq!((good, looks), (false, 3));
        assert_eq!(line, LOST_BEFORE_CLEAR);

        // 重启的那一段健康接口没应答，再读到时模型已经装好、代号也没变：不干等到 45 分钟的上限
        let mut w = RoomWatcher::new(&before);
        let (good, line, looks) = settle(&mut w, &back_to_a);
        assert_eq!((good, looks), (false, 3));
        assert_eq!(line, LOST_BEFORE_CLEAR);

        // 一次都没做过的后端：重启后没有回执
        let mut w = RoomWatcher::new(&never_ran("ready", "g1"));
        assert_eq!(w.step(&never_ran("loading", "")), RoomWatch::Wait);
        let (good, line, _) = settle(&mut w, &never_ran("ready", "g1"));
        assert!(!good);
        assert_eq!(line, LOST_NO_RECEIPT);

        // 头两眼还是上一趟的样子，这一趟的回执第三眼才出现：不误报，照常跟到做完
        let mut w = RoomWatcher::new(&before);
        assert_eq!(w.step(&back_to_a), RoomWatch::Wait);
        assert_eq!(w.step(&back_to_a), RoomWatch::Wait);
        assert_eq!(w.step(&snap("loading", "", false, Some(receipt("running", "B")))), RoomWatch::Wait);
        let mut ok = receipt("succeeded", "B");
        ok.rooms = Some(215);
        assert!(done(w.step(&snap("ready", "g2", false, Some(ok)))).0);

        // 读不到的那几眼中间模型又忙起来：重新数
        let mut w = RoomWatcher::new(&before);
        assert_eq!(w.step(&back_to_a), RoomWatch::Wait);
        assert_eq!(w.step(&back_to_a), RoomWatch::Wait);
        assert_eq!(w.step(&snap("loading", "", false, Some(receipt("succeeded", "A")))), RoomWatch::Wait);
        assert_eq!(settle(&mut w, &back_to_a).2, 3);

        // 老后端（没有回执那一格）不受影响：状态没动就一直等，不会报「被中断」
        let mut w = RoomWatcher::new(&snap("ready", "g1", false, None));
        for _ in 0..8 {
            assert_eq!(w.step(&snap("ready", "g1", false, None)), RoomWatch::Wait);
        }
    }
}

/// 「重新初始化必备数据」的回执（`POST /api/v1/project/meta/reinitialize`，与 `/update/execute` 同形）说成一句：
/// 排上了哪几个库、被阻断的库与原因。排上的行在「增量任务」页看进度。
pub fn reinit_meta_message(body: &str) -> String {
    let Ok(j) = Json::parse(body) else {
        return "已交给后端重新初始化必备数据".to_string();
    };
    let mut queued: Vec<u64> = ["enqueued", "merged", "already_covered"]
        .iter()
        .flat_map(|key| j.get(key).arr().iter().filter_map(|row| row.get("dbnum").u64()))
        .collect();
    queued.sort_unstable();
    queued.dedup();
    let blocked: Vec<String> = j
        .get("blocked")
        .arr()
        .iter()
        .map(|row| {
            let dbnum = row.get("dbnum").u64().map_or_else(|| "?".to_string(), |d| d.to_string());
            format!("库 {dbnum}：{}", row.get("reason").text())
        })
        .collect();
    let mut parts = Vec::new();
    if queued.is_empty() {
        parts.push("没有排上任何库".to_string());
    } else {
        let list = queued.iter().map(u64::to_string).collect::<Vec<_>>().join("、");
        parts.push(format!("已排进数据队列：库 {list}，进度看「增量任务」"));
    }
    if !blocked.is_empty() {
        parts.push(format!("被阻断：{}", blocked.join("；")));
    }
    parts.join("；")
}

#[cfg(test)]
mod reinit_meta_tests {
    use super::reinit_meta_message;

    #[test]
    fn a_reinit_meta_receipt_reads_as_one_sentence() {
        let body = r#"{"enqueued":[{"dbnum":8191},{"dbnum":8190}],"merged":[{"dbnum":8001}],"already_covered":[],"blocked":[{"dbnum":8002,"reason":"库类型变更"}],"warnings":[]}"#;
        assert_eq!(
            reinit_meta_message(body),
            "已排进数据队列：库 8001、8190、8191，进度看「增量任务」；被阻断：库 8002：库类型变更"
        );
        assert_eq!(reinit_meta_message(r#"{"enqueued":[]}"#), "没有排上任何库");
        assert_eq!(reinit_meta_message("not json"), "已交给后端重新初始化必备数据");
    }
}
