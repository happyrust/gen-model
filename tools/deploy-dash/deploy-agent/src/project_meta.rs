//! `GET /v1/project`、`GET /v1/project/elements`（ADR-108，部署面板「项目管理」页）用的纯函数与模拟数据。
//!
//! 两条都是进页才读：代理直接问后端 `/api/v1/project/meta*`，不缓存、不进状态轮询；读不到时 HTTP 照样 200，
//! 看 `state` 与 `reason`。处理函数在 `server.rs`（`h_project`、`h_project_elements`）。

use deploy_dash_proto as proto;
use proto::{MetaElementPage, MetaElementRow, MetaLibRow, MetaNounCount, MetaWriteState, ProjectMeta, project_state};

/// 一页缺省几条、最多几条（与后端同一口径）。
pub const DEFAULT_PAGE: u64 = 50;
pub const MAX_PAGE: u64 = 500;

/// 后端 `/api/v1/project/meta/{dbnum}/elements` 的路径与查询串。代理收到的查询串已经解过码，转发前按 RFC 3986 重新编码。
pub fn elements_path(dbnum: u32, noun: Option<&str>, q: Option<&str>, start: Option<u64>, limit: Option<u64>) -> String {
    let mut pairs = Vec::new();
    if let Some(noun) = noun {
        pairs.push(format!("noun={}", encode_query_value(noun)));
    }
    if let Some(q) = q {
        pairs.push(format!("q={}", encode_query_value(q)));
    }
    if let Some(start) = start {
        pairs.push(format!("start={start}"));
    }
    if let Some(limit) = limit {
        pairs.push(format!("limit={limit}"));
    }
    let mut path = format!("/api/v1/project/meta/{dbnum}/elements");
    if !pairs.is_empty() {
        path.push('?');
        path.push_str(&pairs.join("&"));
    }
    path
}

/// 查询串里的一个值：只留非保留字符，其余逐字节 `%XX`。
pub fn encode_query_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// 后端错误应答里给人看的那句（`{ error, message }`）。axum 对没有的路由回的是空体 404，这里给 `None`——
/// 调用方据此把「后端太旧」和「后端说这个库不在」分开。
pub fn backend_message(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    v.get("message")
        .or_else(|| v.get("error"))
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn nouns(rows: &[(&str, u64)]) -> Vec<MetaNounCount> {
    rows.iter().map(|(noun, rows)| MetaNounCount { noun: (*noun).into(), rows: *rows }).collect()
}

fn mock_library(dbnum: u32, db_type: &str, file_name: &str, file_latest_sesno: i64, applied_sesno: i64, counts: &[(&str, u64)]) -> MetaLibRow {
    let initialized = applied_sesno > 0;
    MetaLibRow {
        dbnum,
        db_type: db_type.into(),
        project: "AvevaMarineSample".into(),
        file_name: file_name.into(),
        file_path: format!("D:/AVEVA/Projects/E3D3.1/AvevaMarineSample/ams000/{file_name}"),
        file_latest_sesno,
        applied_sesno,
        applied_sesno_time: initialized.then(|| "2026-11-26T11:31:02+08:00".into()),
        initialized,
        write_state: initialized.then(|| MetaWriteState {
            status: "finished".into(),
            intent: "apply_window".into(),
            start_sesno: 0,
            end_sesno: applied_sesno,
            started_at: Some("2026-11-26T11:31:01+08:00".into()),
            finished_at: Some("2026-11-26T11:31:02+08:00".into()),
        }),
        elements: Some(counts.iter().map(|(_, rows)| rows).sum()),
        nouns: nouns(counts),
        ..MetaLibRow::default()
    }
}

/// 模拟站点的状态表：样例工程的 SYST、COMM、MISC 与两个 DICT（其中一个还没入过库）。
pub fn mock_meta() -> ProjectMeta {
    ProjectMeta {
        schema: proto::SCHEMA,
        agent_version: crate::AGENT_VERSION.into(),
        state: project_state::OK.into(),
        reason: String::new(),
        project: "AvevaMarineSample".into(),
        mdb: "/ALL".into(),
        namespace: "1516".into(),
        data_face: "ingest".into(),
        queue_paused: false,
        libraries: vec![
            mock_library(8191, "SYST", "amssys", 1512, 1512, &[("DB", 37), ("USER", 4), ("TEAM", 3), ("MDB", 2), ("WORL", 1)]),
            mock_library(8190, "COMM", "amscom", 31, 31, &[("COMW", 1), ("CMDT", 6)]),
            mock_library(8189, "MISC", "amsmis", 12, 12, &[("MSWL", 1)]),
            mock_library(8001, "DICT", "ams8001_0001", 40, 40, &[("UDA", 52), ("UDET", 7), ("DICT", 1)]),
            mock_library(8002, "DICT", "ams8002_0001", 18, 0, &[]),
        ],
        warnings: Vec::new(),
    }
}

fn row(refno: &str, name: &str, noun: &str, owner: Option<&str>, attributes: &[(&str, &str)]) -> MetaElementRow {
    let mut map = serde_json::Map::new();
    map.insert("NAME".into(), serde_json::Value::String(name.into()));
    map.insert("TYPE".into(), serde_json::Value::String(noun.into()));
    for (key, value) in attributes {
        map.insert((*key).into(), serde_json::Value::String((*value).into()));
    }
    MetaElementRow { refno: refno.into(), name: name.into(), noun: noun.into(), sesno: Some(1500), owner: owner.map(str::to_string), attributes: map }
}

fn mock_rows(dbnum: u32) -> Vec<MetaElementRow> {
    match dbnum {
        8191 => vec![
            row("8191_1", "/*", "WORL", None, &[]),
            row("8191_2", "/ADMIN", "TEAM", Some("8191_1"), &[("DESC", "系统管理")]),
            row("8191_3", "/PIPING", "TEAM", Some("8191_1"), &[("DESC", "管道专业")]),
            row("8191_4", "/STRUCT", "TEAM", Some("8191_1"), &[("DESC", "结构专业")]),
            row("8191_10", "/SYSTEM", "USER", Some("8191_1"), &[("DESC", "系统账户"), ("TEAM", "8191_2")]),
            row("8191_11", "/ALICE", "USER", Some("8191_1"), &[("DESC", "管道设计"), ("TEAM", "8191_3")]),
            row("8191_12", "/BOB", "USER", Some("8191_1"), &[("DESC", "结构设计"), ("TEAM", "8191_4")]),
            row("8191_13", "/CAROL", "USER", Some("8191_1"), &[("DESC", "校审"), ("TEAM", "8191_3")]),
            row("8191_20", "/ALL", "MDB", Some("8191_1"), &[("DESC", "全部设计库")]),
            row("8191_21", "/PIPE", "MDB", Some("8191_1"), &[("DESC", "管道")]),
        ],
        _ => Vec::new(),
    }
}

/// 模拟站点的元素一页：只有 SYST（8191）有样例行；`USER` 行照真后端的口径带被隐去的 `PASEXT`、`PASS`。
pub fn mock_elements(dbnum: u32, noun: Option<&str>, q: Option<&str>, start: u64, limit: u64) -> MetaElementPage {
    let meta = mock_meta();
    let base = MetaElementPage {
        schema: proto::SCHEMA,
        agent_version: crate::AGENT_VERSION.into(),
        dbnum,
        noun: noun.map(|n| n.to_ascii_uppercase()),
        q: q.map(str::to_lowercase),
        start,
        limit,
        ..MetaElementPage::default()
    };
    let Some(library) = meta.libraries.iter().find(|library| library.dbnum == dbnum) else {
        return MetaElementPage { state: project_state::ERROR.into(), reason: format!("登记表里没有库 {dbnum}"), ..base };
    };
    let needle = q.map(str::to_lowercase);
    let matched: Vec<MetaElementRow> = mock_rows(dbnum)
        .into_iter()
        .filter(|r| noun.is_none_or(|n| r.noun.eq_ignore_ascii_case(n)))
        .filter(|r| needle.as_deref().is_none_or(|q| r.name.to_lowercase().contains(q)))
        .collect();
    let total = matched.len() as u64;
    let items: Vec<MetaElementRow> = matched.into_iter().skip(start as usize).take(limit as usize).collect();
    let redacted = if items.iter().any(|r| r.noun == "USER") { vec!["PASEXT".to_string(), "PASS".to_string()] } else { Vec::new() };
    MetaElementPage { state: project_state::OK.into(), db_type: library.db_type.clone(), total, items, redacted, ..base }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn element_paths_re_encode_what_the_agent_decoded() {
        assert_eq!(elements_path(8191, None, None, None, None), "/api/v1/project/meta/8191/elements");
        assert_eq!(
            elements_path(8191, Some("USER"), Some("a b/管"), Some(50), Some(25)),
            "/api/v1/project/meta/8191/elements?noun=USER&q=a%20b%2F%E7%AE%A1&start=50&limit=25"
        );
        assert_eq!(encode_query_value("&=?#+%"), "%26%3D%3F%23%2B%25");
    }

    #[test]
    fn an_empty_404_means_the_route_is_missing_not_a_backend_answer() {
        assert_eq!(backend_message(""), None);
        assert_eq!(backend_message("not json"), None);
        assert_eq!(backend_message(r#"{"error":"not_found","message":"登记表里没有库 9"}"#).as_deref(), Some("登记表里没有库 9"));
        assert_eq!(backend_message(r#"{"error":"conflict"}"#).as_deref(), Some("conflict"));
    }

    #[test]
    fn the_mock_pages_filter_page_and_redact_like_the_backend() {
        let meta = mock_meta();
        assert_eq!(meta.state, project_state::OK);
        let syst = meta.libraries.iter().find(|l| l.db_type == "SYST").unwrap();
        assert_eq!((syst.applied_sesno, syst.file_latest_sesno, syst.elements), (1512, 1512, Some(47)));
        assert!(meta.libraries.iter().any(|l| !l.initialized), "要有一个没入过库的，页面才看得到那种状态");

        let users = mock_elements(8191, Some("user"), None, 0, 2);
        assert_eq!((users.total, users.items.len()), (4, 2));
        assert_eq!(users.noun.as_deref(), Some("USER"));
        assert_eq!(users.redacted, ["PASEXT", "PASS"]);
        assert!(users.items.iter().all(|r| !r.attributes.contains_key("PASS")));

        let searched = mock_elements(8191, None, Some("ALI"), 0, 50);
        assert_eq!(searched.items.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["/ALICE"]);

        let missing = mock_elements(7997, None, None, 0, 50);
        assert_eq!(missing.state, project_state::ERROR);
        assert!(missing.reason.contains("7997"), "{}", missing.reason);
    }
}
