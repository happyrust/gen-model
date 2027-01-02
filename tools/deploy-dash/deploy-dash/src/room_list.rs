//! 房间清单（只给网页的「房间」页用，桌面窗口版不显示）。
//!
//! 这里是面板自己的一份类型：`UiEvent::Rooms` 带的就是 [`RoomsRead`]。不带 `remote` 特性时没有协议包，
//! 所以不能直接用协议包的同名类型；字段和取值与协议包一一对应，`agent_adapter.rs` 里逐字段转，并有一条单测盯着
//! 两边的取值常量相等。
//!
//! 本机这套怎么读（`data/stack.rs` 只接线）：[`fetch_loop`] 是取数线程的线程体，每收到一次请求答一个结果——
//! 后端没在跑就不发请求、直接答 `backend_down`；在跑（或还不知道在不在跑）就 [`fetch`] 一次。[`read_from`] 是「后端应答 → 读取结果」的
//! 纯函数：读不到也要说清是哪一种读不到，不拿空表代替原因，不把读不出的构件数写成 0。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use crate::http;
use crate::json::Json;

/// 一间在册房间。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoomRow {
    /// 房间编号（`<库内号>_<序号>`），整份清单里唯一。
    pub refno: String,
    /// 房间号；不同库里可以重复。
    pub room_num: String,
    /// 名称；没有是空串。
    pub name: String,
    /// 所在库；答不出是 None。
    pub dbnum: Option<u32>,
    pub panel_count: u32,
    /// 登记的边界面板编号。缺省表示后端没有提供完整清单。
    pub panel_refnos: Option<Vec<String>>,
    /// 同一代登记面板中没有可用几何的编号。缺省表示未知。
    pub missing_panel_refnos: Option<Vec<String>>,
    /// 属于这间房的构件数；不知道是 None，不是 0。
    pub member_count: Option<u64>,
    pub member_counts_by_dbnum: Option<std::collections::BTreeMap<String, u64>>,
}

/// 读一次房间清单的结果。读不到也是一个结果：`state` 说是哪一种，`reason` 给一句原因。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoomsRead {
    /// 取值见 [`state`]。
    pub state: String,
    /// 一句原因。`state = ok` 时非空表示房间模型有缺口（后端给的那句）。
    pub reason: String,
    /// 这份清单是哪一代房间模型的；后端没给是空串。
    pub generation: String,
    /// 构件数给没给出来，取值见 [`counts`]。
    pub counts: String,
    /// 构件数给不出时的原因。
    pub counts_reason: String,
    /// 还欠着重算的库号；None = 不知道（和空表不是一回事）。
    pub owed_dbnums: Option<Vec<u32>>,
    /// 次序即后端给的次序。
    pub rooms: Vec<RoomRow>,
}

/// [`RoomsRead::state`] 的取值。
pub mod state {
    /// 有清单（可以是 0 行）。
    pub const OK: &str = "ok";
    /// 后端没在跑。
    pub const BACKEND_DOWN: &str = "backend_down";
    /// 房间模型还在初始化。
    pub const INITIALIZING: &str = "initializing";
    /// 房间模型没有通过（后端报 `failed`）。
    pub const BLOCKED: &str = "blocked";
    /// 这种部署形态不提供房间模型。
    pub const UNSUPPORTED: &str = "unsupported";
    /// 房间模型被关掉了。
    pub const DISABLED: &str = "disabled";
    /// 后端版本太旧，没有房间清单接口。
    pub const BACKEND_TOO_OLD: &str = "backend_too_old";
    /// 这种数据来源不提供房间清单。
    pub const NOT_PROVIDED: &str = "not_provided";
    /// 读的时候出错（连不上、超时、应答认不出）。
    pub const ERROR: &str = "error";
}

/// [`RoomsRead::counts`] 的取值。
pub mod counts {
    /// 每间房都有构件数。
    pub const READY: &str = "ready";
    /// 这次没数（清单本身就没读到，或这种形态数不出）。
    pub const UNKNOWN: &str = "unknown";
    /// 数的时候出错或超时。
    pub const FAILED: &str = "failed";
    /// 后端太旧，不给构件数。
    pub const UNSUPPORTED: &str = "unsupported";
}

impl RoomsRead {
    /// 读不到清单时的结果：不带行，构件数是「不知道」。
    pub fn unavailable(state: &str, reason: impl Into<String>) -> Self {
        Self { state: state.to_string(), reason: reason.into(), counts: counts::UNKNOWN.to_string(), ..Self::default() }
    }
}

/// 向后端要清单的路径：带上开关后端才数构件数（不带时它的应答和从前逐字节相同）。
pub const BACKEND_PATH: &str = "/api/v1/spatial/rooms?member_counts=1";
/// 等后端应答的上限。后端数构件数自己有 15 秒封顶，这里留出余量。
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
/// 原因句子最多留这么多字（后端给的问题描述可能很长）。
const REASON_MAX_CHARS: usize = 300;

/// 向后端要了一次清单的结局。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fetched<'a> {
    /// 后端答了，不管是什么状态码。
    Answer { status: u16, body: &'a str },
    /// 连不上。
    NoConnection,
    /// 到点没有答完。
    TimedOut,
    /// 应答读不下来（半截、格式不对、太大）。
    Broken,
}

/// 把 `http::get` 的结果归成 [`Fetched`] 的几类。出错的原话里带着地址和端口，不往外传，这里只取类别。
pub fn classify(result: &anyhow::Result<http::Resp>) -> Fetched<'_> {
    let err = match result {
        Ok(resp) => return Fetched::Answer { status: resp.status, body: &resp.body },
        Err(err) => err,
    };
    // 连不上的各种情形，`http.rs` 都包了一层「连不上 <地址>」
    if err.to_string().starts_with("连不上") {
        return Fetched::NoConnection;
    }
    let timed_out = err.chain().any(|cause| {
        cause.to_string().contains("没有读完应答")
            || cause.downcast_ref::<std::io::Error>().is_some_and(|io| matches!(io.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock))
    });
    if timed_out { Fetched::TimedOut } else { Fetched::Broken }
}

/// 「后端应答 → 读取结果」。`timeout` 只用来把超时那句话说全。
pub fn read_from(fetched: Fetched<'_>, timeout: Duration) -> RoomsRead {
    let (status, body) = match fetched {
        Fetched::Answer { status, body } => (status, body),
        Fetched::NoConnection => return RoomsRead::unavailable(state::ERROR, "连不上后端"),
        Fetched::TimedOut => return RoomsRead::unavailable(state::ERROR, format!("后端 {} 秒内没有答完", timeout.as_secs())),
        Fetched::Broken => return RoomsRead::unavailable(state::ERROR, "后端的应答没有读下来（半截、格式不对或太大）"),
    };
    if status == 404 {
        return RoomsRead::unavailable(state::BACKEND_TOO_OLD, "后端版本较旧，没有房间清单接口");
    }
    let json = Json::parse(body).ok();
    if !(200..300).contains(&status) {
        // 后端的错误应答是 `{ code, message, detail }`，有那句话就带上
        let said = json.as_ref().map(|j| clip(j.get("message").str().unwrap_or_default())).unwrap_or_default();
        let reason = if said.is_empty() { format!("后端答了 HTTP {status}") } else { format!("后端答了 HTTP {status}：{said}") };
        return RoomsRead::unavailable(state::ERROR, reason);
    }
    let Some(json) = json else {
        return RoomsRead::unavailable(state::ERROR, "后端的应答不是 JSON");
    };
    let said = clip(json.get("reason").str().unwrap_or_default());
    let (kind, fallback) = match json.get("status").str().unwrap_or_default() {
        // 这两种都有清单：`degraded` 的模型照常算房间，只是有缺口，后端那句原因跟着清单走
        "ready" | "degraded" => return listed(&json, said),
        "initializing" => (state::INITIALIZING, "房间模型正在初始化"),
        "failed" => (state::BLOCKED, "房间模型没有通过"),
        "unsupported" => (state::UNSUPPORTED, "这种部署形态不提供房间模型"),
        "disabled" => (state::DISABLED, "房间模型没有启用"),
        "" => return RoomsRead::unavailable(state::ERROR, "后端的应答里没有房间状态"),
        other => return RoomsRead::unavailable(state::ERROR, format!("后端给了不认识的房间状态：{}", clip(other))),
    };
    RoomsRead::unavailable(kind, if said.is_empty() { fallback.to_string() } else { said })
}

/// 有清单可给时（后端的 `ready` / `degraded`）把清单和构件数读出来。
fn listed(json: &Json, reason: String) -> RoomsRead {
    let Json::Arr(items) = json.get("rooms") else {
        return RoomsRead::unavailable(state::ERROR, "后端的应答里没有房间清单");
    };
    let mut rooms = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        // 一行认不出就整份不要：跳过它等于悄悄少一间，给它补个 0 等于编一个数
        let refno = item.get("refno").str().unwrap_or_default();
        if refno.is_empty() {
            return RoomsRead::unavailable(state::ERROR, format!("后端给的清单第 {} 行没有房间编号", i + 1));
        }
        let Some(panel_count) = whole(item.get("panel_count")).and_then(|v| u32::try_from(v).ok()) else {
            return RoomsRead::unavailable(state::ERROR, format!("后端给的清单第 {} 行没有面板数", i + 1));
        };
        let member_count = whole(item.get("member_count"));
        let registered = panel_refnos(item.get("panel_refnos"), Some(panel_count));
        let missing = registered.as_ref().and_then(|ids| {
            let gaps = panel_refnos(item.get("missing_panel_refnos"), None)?;
            let known: std::collections::HashSet<_> = ids.iter().collect();
            gaps.iter().all(|id| known.contains(id)).then_some(gaps)
        });
        rooms.push(RoomRow {
            refno: refno.to_string(),
            room_num: item.get("room_num").text(),
            name: item.get("name").text(),
            dbnum: whole(item.get("dbnum")).and_then(|v| u32::try_from(v).ok()),
            panel_count,
            panel_refnos: registered,
            missing_panel_refnos: missing,
            member_count,
            member_counts_by_dbnum: member_count.and_then(|total| {
                breakdown(item.get("member_counts_by_dbnum"), total)
            }),
        });
    }
    let block = json.get("member_counts");
    let (counted, counts_reason) = if !matches!(block, Json::Obj(_)) {
        // 老后端不认 `member_counts=1`：清单照给，只是没有构件数
        (counts::UNSUPPORTED, "后端版本较旧，不提供构件数".to_string())
    } else {
        let said = clip(block.get("reason").str().unwrap_or_default());
        let or = |fallback: &str| if said.is_empty() { fallback.to_string() } else { said.clone() };
        match block.get("status").str().unwrap_or_default() {
            "ready" => (counts::READY, String::new()),
            "failed" => (counts::FAILED, or("这次数构件数时出错")),
            "unknown" => (counts::UNKNOWN, or("这次没有数出构件数")),
            other => (counts::UNKNOWN, format!("后端给了不认识的构件数状态：{}", clip(other))),
        }
    };
    if counted != counts::READY {
        // 没数成就不留数。后端这时给的本来就是 null，这里再守一道：不认识的状态下带来的数不知道是什么意思
        for room in &mut rooms {
            room.member_count = None;
            room.member_counts_by_dbnum = None;
        }
    }
    let owed_dbnums = match block.get("owed_dbnums") {
        // 里面有一个读不成库号就整份当作「不知道」，不给一份缺了号的表
        Json::Arr(list) => list.iter().map(|v| whole(v).and_then(|n| u32::try_from(n).ok())).collect::<Option<Vec<u32>>>(),
        _ => None,
    };
    RoomsRead {
        state: state::OK.to_string(),
        reason,
        generation: json.get("definition_version").str().unwrap_or_default().to_string(),
        counts: counted.to_string(),
        counts_reason,
        owed_dbnums,
        rooms,
    }
}

/// 缺失或损坏的面板清单只影响逐块定位，保留房间和登记数量。
fn panel_refnos(value: &Json, count: Option<u32>) -> Option<Vec<String>> {
    let Json::Arr(ids) = value else { return None };
    if count.is_some_and(|n| ids.len() != n as usize) {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    let mut refs = Vec::with_capacity(ids.len());
    for id in ids {
        let raw = id.str()?;
        let (a, b) = raw.split_once('_')?;
        if [a, b].iter().any(|part| part.is_empty() || !part.bytes().all(|c| c.is_ascii_digit())) || !seen.insert(raw) {
            return None;
        }
        refs.push(raw.to_string());
    }
    Some(refs)
}

/// 只有完整、无重复、与总数相符的分库数才能给向导选房间。字段缺失时仍能使用原来的清单。
fn breakdown(value: &Json, total: u64) -> Option<std::collections::BTreeMap<String, u64>> {
    let Json::Obj(entries) = value else { return None };
    let mut result = std::collections::BTreeMap::new();
    let mut remaining = total;
    for (key, raw) in entries {
        let dbnum = key.parse::<u32>().ok()?;
        let count = whole(raw)?;
        if dbnum == 0 || dbnum.to_string() != *key || result.insert(key.clone(), count).is_some() {
            return None;
        }
        remaining = remaining.checked_sub(count)?;
    }
    (remaining == 0).then_some(result)
}

/// 非负整数。`null`、缺、小数、负数、不是数，都当作「没有」。
fn whole(v: &Json) -> Option<u64> {
    match v {
        Json::Num(n) if *n >= 0.0 && n.fract() == 0.0 && *n < 9.0e15 => Some(*n as u64),
        _ => None,
    }
}

/// 掐头去尾；太长就截断并标出来。
fn clip(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= REASON_MAX_CHARS {
        return text.to_string();
    }
    let mut out: String = text.chars().take(REASON_MAX_CHARS).collect();
    out.push('…');
    out
}

/// 向后端要一次清单（阻塞；在取数线程上用）。
pub fn fetch(port: u16, timeout: Duration) -> RoomsRead {
    let result = http::get(port, BACKEND_PATH, timeout);
    if let Err(err) = &result {
        tracing::warn!(target: "app", "读房间清单没有读到：{err:#}");
    }
    read_from(classify(&result), timeout)
}

/// 一次取数请求：去哪个端口问后端。
#[derive(Clone, Copy, Debug)]
pub struct FetchReq {
    pub port: u16,
}

/// 取数线程的线程体（搭法照设计库清单那条线程）。每收到一次请求答一个结果，问不问后端看 `backend_running()`：
///
/// - `Some(false)`：状态说后端没在跑——不发请求，直接答 `backend_down`；
/// - `Some(true)`：在跑——问一次；
/// - `None`：还不知道（面板刚起来，第一轮状态还没探完）——也问一次：连不上会如实说连不上，不拿「没有运行」顶替。
///
/// `busy` 由发请求的一方在发之前立起来（已经立着就不再发，并到在读的这一次）。这里**先放下它再交结果**：
/// 放下之后来的命令会另起一次读取，放下之前来的命令由这一个结果作答——每条命令之后都有一个结果。
/// `stop` 立起来、`deliver` 返回假（界面那头关了）、或发请求的一方都走了，就收工。
pub fn fetch_loop(rx: Receiver<FetchReq>, stop: &AtomicBool, busy: &AtomicBool, backend_running: impl Fn() -> Option<bool>, deliver: impl Fn(RoomsRead) -> bool) {
    while let Ok(req) = rx.recv() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let read = match backend_running() {
            Some(false) => RoomsRead::unavailable(state::BACKEND_DOWN, "后端没有运行"),
            Some(true) | None => fetch(req.port, FETCH_TIMEOUT),
        };
        busy.store(false, Ordering::Release);
        if stop.load(Ordering::Relaxed) || !deliver(read) {
            return;
        }
    }
}

// 假后端这几个辅助（`READY`、`fake_backend`、`http_ok`）`data/stack.rs` 的接线测试也用，所以对本包可见。
#[cfg(test)]
pub(crate) mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Mutex, mpsc};

    use super::*;

    /// 生产上用的超时；纯函数只拿它拼超时那句话。
    const T: Duration = FETCH_TIMEOUT;

    fn answer(status: u16, body: &str) -> RoomsRead {
        read_from(Fetched::Answer { status, body }, T)
    }

    /// 一份带构件数的正常应答，字段照后端的样子（含边界面板编号及统计附加字段）。
    pub(crate) const READY: &str = r#"{
        "status": "ready", "definition_version": "g7",
        "member_counts": { "status": "ready", "elapsed_ms": 1234,
                           "excluded": { "tube_units": 1520, "negative": 0, "own_panels": 0, "missing": 0 },
                           "owed_dbnums": [7997, 8000] },
        "rooms": [
            { "refno": "24381_100", "room_num": "R101", "name": "/1RX-RM01-R101", "dbnum": 7997, "panel_count": 6, "panel_refnos": ["24381_101", "24381_102", "24381_103", "24381_104", "24381_105", "24381_106"], "member_count": 482 },
            { "refno": "24382_100", "room_num": "R101", "name": null, "dbnum": null, "panel_count": 0, "panel_refnos": [], "member_count": 0 },
            { "refno": "24381_230", "room_num": "R10", "name": "/1RX-RM01-R10", "dbnum": 7997, "panel_count": 2, "panel_refnos": ["24381_231", "24381_232"], "member_count": null },
            { "refno": "24381_355", "room_num": "R2", "name": "/1RX-RM01-R2", "dbnum": 7997, "panel_count": 1, "panel_refnos": ["24381_356"] }
        ]
    }"#;

    #[test]
    fn registered_panel_ids_are_optional_and_independent_of_member_counts() {
        let read = answer(200, READY);
        assert_eq!(read.rooms[1].panel_refnos, Some(Vec::new()));
        assert_eq!(read.rooms[2].panel_refnos, Some(vec!["24381_231".into(), "24381_232".into()]));
        let parse = |field: &str| {
            let body = format!(r#"{{"status":"ready","rooms":[{{"refno":"1_1","panel_count":2{field}}}]}}"#);
            answer(200, &body).rooms.remove(0)
        };
        let row = parse(r#", "panel_refnos":["2_8","1_3"]"#);
        assert_eq!(row.panel_refnos, Some(vec!["2_8".into(), "1_3".into()]));
        assert_eq!(parse("").panel_refnos, None);
        assert_eq!(row.missing_panel_refnos, None);
        let gaps = |ids: &str| parse(&format!(r#", "panel_refnos":["2_8","1_3"], "missing_panel_refnos":{ids}"#)).missing_panel_refnos;
        assert_eq!(gaps(r#"["1_3"]"#), Some(vec!["1_3".into()]));
        assert_eq!(gaps("[]"), Some(vec![]));
        assert_eq!(gaps(r#"["2_8","2_8"]"#), None);
        assert_eq!(gaps(r#"["2_9"]"#), None);
        for ids in ["null", "[]", r#"["2_8"]"#, r#"["2_8",null]"#, r#"["2_8","2_8"]"#, r#"["2_8","1_a"]"#] {
            let row = parse(&format!(r#", "panel_refnos":{ids}"#));
            assert_eq!(row.panel_count, 2);
            assert_eq!(row.panel_refnos, None);
        }
    }

    #[test]
    fn room_breakdown_is_optional_complete_and_independent_of_the_room_database() {
        let parsed = |map: &str| {
            let body = READY.replace(r#""member_count": 482"#, &format!(r#""member_count": 482, "member_counts_by_dbnum": {map}"#));
            answer(200, &body).rooms.remove(0)
        };
        let row = parsed(r#"{"8000":480,"8012":2}"#);
        assert_eq!(row.dbnum, Some(7997));
        assert_eq!(row.member_counts_by_dbnum, Some([("8000".to_string(), 480), ("8012".to_string(), 2)].into()));
        assert_eq!(answer(200, READY).rooms[0].member_counts_by_dbnum, None);
        for map in [r#"{"8000":4}"#, r#"{"0":482}"#, r#"{"8000":1.5}"#, r#"{"8000":483}"#, "null"] {
            let row = parsed(map);
            assert_eq!(row.member_count, Some(482));
            assert_eq!(row.member_counts_by_dbnum, None);
        }
        assert_eq!(breakdown(&Json::Obj(vec![]), 0), Some(Default::default()));
    }

    #[test]
    fn a_ready_answer_becomes_the_list_with_counts() {
        let read = answer(200, READY);
        assert_eq!((read.state.as_str(), read.reason.as_str(), read.generation.as_str()), ("ok", "", "g7"));
        assert_eq!((read.counts.as_str(), read.counts_reason.as_str()), ("ready", ""));
        assert_eq!(read.owed_dbnums, Some(vec![7997, 8000]));
        // 次序照后端给的，不重排（R10 排在 R2 前面是后端的字符串序）
        assert_eq!(read.rooms.iter().map(|r| r.refno.as_str()).collect::<Vec<_>>(), ["24381_100", "24382_100", "24381_230", "24381_355"]);
        let row = &read.rooms[0];
        assert_eq!((row.room_num.as_str(), row.name.as_str(), row.dbnum, row.panel_count, row.member_count), ("R101", "/1RX-RM01-R101", Some(7997), 6, Some(482)));
        // 名称、所在库是 null：名称空串，所在库「不知道」；同一个房间号在另一个库里照样是单独一行
        let row = &read.rooms[1];
        assert_eq!((row.room_num.as_str(), row.name.as_str(), row.dbnum, row.panel_count), ("R101", "", None, 0));
        // 构件数：0 就是 0；null 和缺都是「不知道」，不是 0
        assert_eq!(read.rooms.iter().map(|r| r.member_count).collect::<Vec<_>>(), [Some(482), Some(0), None, None]);
    }

    #[test]
    fn each_backend_status_maps_to_its_state() {
        // 有清单的两种
        let degraded = answer(200, r#"{"status":"degraded","reason":"有 2 间房缺边界面板","definition_version":"g7","rooms":[{"refno":"24381_100","room_num":"R101","name":"A","dbnum":7997,"panel_count":6}]}"#);
        assert_eq!((degraded.state.as_str(), degraded.reason.as_str(), degraded.rooms.len()), ("ok", "有 2 间房缺边界面板", 1));
        let ready = answer(200, r#"{"status":"ready","definition_version":"g7","rooms":[]}"#);
        assert_eq!((ready.state.as_str(), ready.reason.as_str(), ready.rooms.len(), ready.generation.as_str()), ("ok", "", 0, "g7"));

        // 没有清单的四种：后端给了原因就用后端那句，没给用这边的一句；都不带行，构件数和欠账的库都是「不知道」
        for (status, state, said, fallback) in [
            ("initializing", "initializing", "房间模型正在装载（读面板），稍后重试", "房间模型正在初始化"),
            ("failed", "blocked", "缺房间树", "房间模型没有通过"),
            ("unsupported", "unsupported", "读透形态不建房间模型", "这种部署形态不提供房间模型"),
            ("disabled", "disabled", "房间模型未启用：配置", "房间模型没有启用"),
        ] {
            let with = answer(200, &format!(r#"{{"status":"{status}","reason":"{said}","definition_version":null,"rooms":[]}}"#));
            assert_eq!((with.state.as_str(), with.reason.as_str()), (state, said), "{status}");
            assert_eq!((with.counts.as_str(), with.owed_dbnums.clone(), with.rooms.len(), with.generation.as_str()), ("unknown", None, 0, ""), "{status}");
            let without = answer(200, &format!(r#"{{"status":"{status}","definition_version":null,"rooms":[]}}"#));
            assert_eq!((without.state.as_str(), without.reason.as_str()), (state, fallback), "{status}");
        }
    }

    #[test]
    fn a_backend_that_does_not_count_still_gives_the_list() {
        // 老后端不认 member_counts=1：没有 member_counts 这个键，行里也没有 member_count
        let read = answer(200, r#"{"status":"ready","definition_version":"g7","rooms":[{"refno":"24381_100","room_num":"R101","name":"A","dbnum":7997,"panel_count":6,"panel_refnos":[]}]}"#);
        assert_eq!((read.state.as_str(), read.counts.as_str(), read.counts_reason.as_str()), ("ok", "unsupported", "后端版本较旧，不提供构件数"));
        assert_eq!((read.rooms.len(), read.rooms[0].member_count, read.owed_dbnums.clone()), (1, None, None));
        // 键在但是 null，同样处理
        let read = answer(200, r#"{"status":"ready","definition_version":"g7","member_counts":null,"rooms":[]}"#);
        assert_eq!((read.state.as_str(), read.counts.as_str()), ("ok", "unsupported"));
    }

    #[test]
    fn member_counts_status_decides_whether_numbers_are_kept() {
        let body = |block: &str| format!(r#"{{"status":"ready","definition_version":"g7","member_counts":{block},"rooms":[{{"refno":"24381_100","room_num":"R101","name":"A","dbnum":7997,"panel_count":6,"member_count":482}},{{"refno":"24381_230","room_num":"R102","name":"B","dbnum":7997,"panel_count":2,"member_count":null}}]}}"#);
        let numbers = |read: &RoomsRead| read.rooms.iter().map(|r| r.member_count).collect::<Vec<_>>();

        let ready = answer(200, &body(r#"{"status":"ready","elapsed_ms":900,"excluded":{"tube_units":3,"negative":0,"own_panels":0,"missing":0},"owed_dbnums":[]}"#));
        assert_eq!((ready.counts.as_str(), ready.counts_reason.as_str(), numbers(&ready), ready.owed_dbnums.clone()), ("ready", "", vec![Some(482), None], Some(vec![])));

        let unknown = answer(200, &body(r#"{"status":"unknown","reason":"这种形态下归属关系不落库，数不出构件数","elapsed_ms":0,"owed_dbnums":null}"#));
        assert_eq!((unknown.counts.as_str(), unknown.counts_reason.as_str()), ("unknown", "这种形态下归属关系不落库，数不出构件数"));
        assert_eq!((numbers(&unknown), unknown.owed_dbnums.clone(), unknown.state.as_str(), unknown.rooms.len()), (vec![None, None], None, "ok", 2));

        let failed = answer(200, &body(r#"{"status":"failed","reason":"数构件数超过 15 秒","elapsed_ms":15000,"owed_dbnums":[8000]}"#));
        assert_eq!((failed.counts.as_str(), failed.counts_reason.as_str(), numbers(&failed), failed.owed_dbnums.clone()), ("failed", "数构件数超过 15 秒", vec![None, None], Some(vec![8000])));

        // 没给原因时这边补一句；不认识的状态当作「不知道」，带来的数不留
        assert_eq!(answer(200, &body(r#"{"status":"failed","owed_dbnums":null}"#)).counts_reason, "这次数构件数时出错");
        assert_eq!(answer(200, &body(r#"{"status":"unknown","owed_dbnums":null}"#)).counts_reason, "这次没有数出构件数");
        let odd = answer(200, &body(r#"{"status":"estimated","owed_dbnums":[]}"#));
        assert_eq!((odd.counts.as_str(), odd.counts_reason.as_str(), numbers(&odd)), ("unknown", "后端给了不认识的构件数状态：estimated", vec![None, None]));
    }

    #[test]
    fn owed_dbnums_are_a_list_or_unknown_never_a_guess() {
        let body = |owed: &str| format!(r#"{{"status":"ready","definition_version":"g7","member_counts":{{"status":"ready","elapsed_ms":1{owed}}},"rooms":[]}}"#);
        assert_eq!(answer(200, &body(r#","owed_dbnums":[7997,8000]"#)).owed_dbnums, Some(vec![7997, 8000]));
        assert_eq!(answer(200, &body(r#","owed_dbnums":[]"#)).owed_dbnums, Some(vec![]), "空表 = 没有欠账");
        assert_eq!(answer(200, &body(r#","owed_dbnums":null"#)).owed_dbnums, None, "null = 不知道");
        assert_eq!(answer(200, &body("")).owed_dbnums, None, "缺 = 不知道");
        // 里面有读不成库号的：整份当作不知道，不给一份缺了号的表
        for junk in [r#","owed_dbnums":[7997,"x"]"#, r#","owed_dbnums":[7997,-1]"#, r#","owed_dbnums":[7997,1.5]"#, r#","owed_dbnums":[7997,null]"#, r#","owed_dbnums":"7997""#] {
            assert_eq!(answer(200, &body(junk)).owed_dbnums, None, "{junk}");
        }
    }

    #[test]
    fn numbers_that_are_not_plain_counts_are_unknown() {
        let read = |fields: &str| answer(200, &format!(r#"{{"status":"ready","definition_version":"g7","member_counts":{{"status":"ready","elapsed_ms":1,"owed_dbnums":[]}},"rooms":[{{"refno":"24381_100","room_num":"R101"{fields}}}]}}"#));
        let row = |fields: &str| read(fields).rooms.remove(0);
        for junk in [r#","member_count":-1"#, r#","member_count":1.5"#, r#","member_count":"12""#, r#","member_count":true"#, r#","member_count":null"#, ""] {
            assert_eq!(row(&format!(r#","panel_count":1{junk}"#)).member_count, None, "{junk}");
        }
        assert_eq!(row(r#","panel_count":1,"member_count":0"#).member_count, Some(0));
        assert_eq!(row(r#","panel_count":1,"member_count":61952"#).member_count, Some(61952));
        // 所在库读不成数是「不知道」；名称缺了是空串
        let r = row(r#","panel_count":3,"dbnum":"7997""#);
        assert_eq!((r.dbnum, r.panel_count, r.name.as_str()), (None, 3, ""));
        assert_eq!(row(r#","panel_count":3,"dbnum":5000000000"#).dbnum, None, "装不进库号的数");
        assert_eq!(row(r#","panel_count":3,"dbnum":7997"#).dbnum, Some(7997));
        // 面板数读不成：这一行认不出，整份不要，不按 0 算
        for junk in [r#","panel_count":null"#, r#","panel_count":-2"#, r#","panel_count":"6""#, ""] {
            let bad = read(junk);
            assert_eq!((bad.state.as_str(), bad.reason.as_str(), bad.rooms.len()), ("error", "后端给的清单第 1 行没有面板数", 0), "{junk}");
        }
    }

    #[test]
    fn answers_that_cannot_be_trusted_are_errors_with_a_reason() {
        let err = |read: RoomsRead| {
            assert_eq!((read.state.as_str(), read.rooms.len(), read.counts.as_str(), read.owed_dbnums.clone()), ("error", 0, "unknown", None), "{}", read.reason);
            read.reason
        };
        assert_eq!(err(answer(200, "<html>502 Bad Gateway</html>")), "后端的应答不是 JSON");
        assert_eq!(err(answer(200, "")), "后端的应答不是 JSON");
        assert_eq!(err(answer(200, "{}")), "后端的应答里没有房间状态");
        assert_eq!(err(answer(200, r#"{"status":"hibernating","rooms":[]}"#)), "后端给了不认识的房间状态：hibernating");
        assert_eq!(err(answer(200, r#"{"status":"ready","definition_version":"g7"}"#)), "后端的应答里没有房间清单");
        assert_eq!(err(answer(200, r#"{"status":"ready","rooms":{}}"#)), "后端的应答里没有房间清单");
        // 一行认不出就整份不要：跳过它等于悄悄少一间
        assert_eq!(err(answer(200, r#"{"status":"ready","rooms":[{"refno":"24381_100","room_num":"R101","panel_count":1},{"room_num":"R102","panel_count":1}]}"#)), "后端给的清单第 2 行没有房间编号");
        assert_eq!(err(answer(200, r#"{"status":"ready","rooms":["24381_100"]}"#)), "后端给的清单第 1 行没有房间编号");
    }

    #[test]
    fn other_http_statuses_say_which_one() {
        let too_old = answer(404, "");
        assert_eq!((too_old.state.as_str(), too_old.reason.as_str()), ("backend_too_old", "后端版本较旧，没有房间清单接口"));
        assert_eq!((too_old.rooms.len(), too_old.counts.as_str(), too_old.owed_dbnums.clone()), (0, "unknown", None));
        // 404 带不带应答体都一样
        assert_eq!(answer(404, r#"{"code":"not_found","message":"no route"}"#).state, "backend_too_old");

        let busy = answer(503, r#"{"code":"dependency_db_initializing","message":"库还在初始化","detail":null}"#);
        assert_eq!((busy.state.as_str(), busy.reason.as_str()), ("error", "后端答了 HTTP 503：库还在初始化"));
        let bare = answer(500, "Internal Server Error");
        assert_eq!((bare.state.as_str(), bare.reason.as_str()), ("error", "后端答了 HTTP 500"));
        assert_eq!(answer(400, r#"{"code":"bad_request","message":""}"#).reason, "后端答了 HTTP 400");
        // 不是 2xx 就不读清单，哪怕应答体长得像一份清单
        let odd = answer(302, READY);
        assert_eq!((odd.state.as_str(), odd.reason.as_str(), odd.rooms.len()), ("error", "后端答了 HTTP 302", 0));
    }

    #[test]
    fn failures_before_an_answer_are_named_without_the_address() {
        let no_conn = read_from(Fetched::NoConnection, T);
        assert_eq!((no_conn.state.as_str(), no_conn.reason.as_str()), ("error", "连不上后端"));
        let slow = read_from(Fetched::TimedOut, T);
        assert_eq!((slow.state.as_str(), slow.reason.as_str()), ("error", "后端 20 秒内没有答完"));
        let broken = read_from(Fetched::Broken, T);
        assert_eq!((broken.state.as_str(), broken.reason.as_str()), ("error", "后端的应答没有读下来（半截、格式不对或太大）"));
        for read in [no_conn, slow, broken] {
            assert_eq!((read.rooms.len(), read.counts.as_str(), read.owed_dbnums), (0, "unknown", None));
        }
    }

    #[test]
    fn long_reasons_are_cut_and_marked() {
        let long = "缺".repeat(400);
        let read = answer(200, &format!(r#"{{"status":"failed","reason":"{long}","rooms":[]}}"#));
        assert_eq!(read.reason.chars().count(), 301);
        assert!(read.reason.ends_with('…'));
        let exact = "缺".repeat(300);
        assert_eq!(answer(200, &format!(r#"{{"status":"failed","reason":"  {exact}  ","rooms":[]}}"#)).reason, exact);
    }

    /// 起一个只接一次连接的假后端：读完请求头，把请求行交出来，再照 `respond` 作答（`None` = 不答，挂着等对方放弃）。
    pub(crate) fn fake_backend(respond: Option<String>) -> (u16, mpsc::Receiver<String>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("绑空闲端口");
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else { return };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            let _ = reader.read_line(&mut request_line);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let _ = tx.send(request_line.trim().to_string());
            match respond {
                Some(text) => {
                    let mut stream = stream;
                    let _ = stream.write_all(text.as_bytes());
                }
                // 不作答：把连接留到对方放弃为止
                None => {
                    let mut rest = String::new();
                    let _ = reader.read_line(&mut rest);
                }
            }
        });
        (port, rx, server)
    }

    pub(crate) fn http_ok(body: &str) -> String {
        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
    }

    #[test]
    fn fetch_asks_the_backend_for_the_list_with_counts() {
        let (port, seen, server) = fake_backend(Some(http_ok(READY)));
        let read = fetch(port, Duration::from_secs(5));
        assert_eq!(seen.recv_timeout(Duration::from_secs(5)).unwrap(), "GET /api/v1/spatial/rooms?member_counts=1 HTTP/1.1");
        assert_eq!((read.state.as_str(), read.rooms.len(), read.counts.as_str(), read.generation.as_str()), ("ok", 4, "ready", "g7"));
        server.join().unwrap();
    }

    /// 连不上、不作答、答半截、404：对着真的套接字跑一遍，盯住 `http.rs` 的报错在这里归对了类。
    #[test]
    fn fetch_names_each_way_of_not_getting_an_answer() {
        // 没有人听：先占一个空闲端口再放掉。放掉以后，同一进程里并行的用例（进程内代理听 127.0.0.1:0）可能正好起在
        // 这个端口上，那就换一个再试；最多 20 次，归类坏了照样失败
        let mut taken = Vec::new();
        let (port, result) = loop {
            let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
            let result = http::get(port, BACKEND_PATH, Duration::from_secs(3));
            if classify(&result) == Fetched::NoConnection || taken.len() == 19 {
                break (port, result);
            }
            taken.push(format!("{port}: {result:?}"));
        };
        assert_eq!(classify(&result), Fetched::NoConnection, "{result:?}；换掉的端口：{taken:?}");
        let read = read_from(classify(&result), Duration::from_secs(3));
        assert_eq!((read.state.as_str(), read.reason.as_str()), ("error", "连不上后端"));
        assert!(!read.reason.contains("127.0.0.1") && !read.reason.contains(&port.to_string()), "原因里不带地址和端口");

        // 连上了但一直不答
        let (port, _seen, server) = fake_backend(None);
        let result = http::get(port, BACKEND_PATH, Duration::from_millis(400));
        assert_eq!(classify(&result), Fetched::TimedOut, "{result:?}");
        drop(result);
        server.join().unwrap();

        // 答了半截：说好的长度没给够就断了
        let (port, _seen, server) = fake_backend(Some("HTTP/1.1 200 OK\r\nContent-Length: 500\r\nConnection: close\r\n\r\n{\"status\":".to_string()));
        let result = http::get(port, BACKEND_PATH, Duration::from_secs(5));
        assert_eq!(classify(&result), Fetched::Broken, "{result:?}");
        server.join().unwrap();

        // 404：老后端没有这个接口
        let (port, _seen, server) = fake_backend(Some("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()));
        assert_eq!(fetch(port, Duration::from_secs(5)).state, "backend_too_old");
        server.join().unwrap();
    }

    /// 取数线程体：后端没在跑不发请求、直接答；在跑或还不知道就问一次；每个请求一个结果；先放下「在读」再交结果；
    /// 要收工了就不再答。
    #[test]
    fn the_loop_answers_every_request_and_never_asks_a_stopped_backend() {
        let stop = AtomicBool::new(false);
        let busy = AtomicBool::new(false);
        // 状态说后端在不在跑；None = 还不知道
        let running: Mutex<Option<bool>> = Mutex::new(Some(false));
        // 每个结果，连同交结果那一刻「在读」的标记还立不立着
        let got: Mutex<Vec<(RoomsRead, bool)>> = Mutex::new(Vec::new());
        let wait_for = |n: usize| {
            let until = std::time::Instant::now() + Duration::from_secs(10);
            while got.lock().unwrap().len() < n {
                assert!(std::time::Instant::now() < until, "等第 {n} 个结果超时");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        // 后端没在跑的时候，这个端口上有人听着，但一个连接也不该来
        let idle = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        idle.set_nonblocking(true).unwrap();
        let idle_port = idle.local_addr().unwrap().port();
        let (backend_port, seen, server) = fake_backend(Some(http_ok(READY)));
        let (unknown_port, seen_unknown, server_unknown) = fake_backend(Some(http_ok(r#"{"status":"initializing","reason":"loading","definition_version":null,"rooms":[]}"#)));
        let (tx, rx) = mpsc::channel();

        std::thread::scope(|scope| {
            // 发请求的这一头放进作用域里：断言失败时它先被放掉，线程跟着收工，不会挂住
            let tx = tx;
            let worker = scope.spawn(|| {
                fetch_loop(rx, &stop, &busy, || *running.lock().unwrap(), |read| {
                    got.lock().unwrap().push((read, busy.load(Ordering::Acquire)));
                    true
                })
            });
            let ask = |port: u16| {
                busy.store(true, Ordering::Release);
                tx.send(FetchReq { port }).unwrap();
            };

            // 后端没在跑：不发请求，直接答
            ask(idle_port);
            wait_for(1);
            {
                let got = got.lock().unwrap();
                assert_eq!((got[0].0.state.as_str(), got[0].0.reason.as_str(), got[0].0.rooms.len()), ("backend_down", "后端没有运行", 0));
                assert!(!got[0].1, "交结果之前要先放下「在读」");
            }
            assert_eq!(idle.accept().map(|_| ()).map_err(|e| e.kind()), Err(std::io::ErrorKind::WouldBlock), "后端没在跑时不该有请求发出去");

            // 后端在跑：问一次
            *running.lock().unwrap() = Some(true);
            ask(backend_port);
            wait_for(2);
            assert_eq!(seen.recv_timeout(Duration::from_secs(5)).unwrap(), "GET /api/v1/spatial/rooms?member_counts=1 HTTP/1.1");
            {
                let got = got.lock().unwrap();
                assert_eq!((got[1].0.state.as_str(), got[1].0.rooms.len(), got[1].0.counts.as_str()), ("ok", 4, "ready"));
                assert!(!got[1].1);
            }

            // 还不知道在不在跑（第一轮状态没探完）：也问一次，后端答什么就是什么
            *running.lock().unwrap() = None;
            ask(unknown_port);
            wait_for(3);
            assert_eq!(seen_unknown.recv_timeout(Duration::from_secs(5)).unwrap(), "GET /api/v1/spatial/rooms?member_counts=1 HTTP/1.1");
            assert_eq!(got.lock().unwrap()[2].0.state, "initializing");

            // 连着来两个请求：各有各的结果
            *running.lock().unwrap() = Some(false);
            ask(idle_port);
            ask(idle_port);
            wait_for(5);
            assert!(got.lock().unwrap()[3..].iter().all(|(read, _)| read.state == "backend_down"));

            // 要收工了：再来的请求不答，线程退出
            stop.store(true, Ordering::Relaxed);
            ask(idle_port);
            worker.join().unwrap();
            assert_eq!(got.lock().unwrap().len(), 5);
        });
        server.join().unwrap();
        server_unknown.join().unwrap();
    }
}
