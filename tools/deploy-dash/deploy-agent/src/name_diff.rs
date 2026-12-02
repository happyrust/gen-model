//! `GET /v1/name-diff`（部署面板「增量任务」页的「按名称」一档）用的纯函数与模拟数据。
//!
//! 名称口径（gen-model ADR-098）：同一个库里名称相同就是同一个构件，不看参考号。进页才读：代理把查询串校验后
//! 转给后端 `GET /api/v1/name-diff`（后端接口规格 §4.17），应答原样放进 `report`；不缓存、不进状态轮询；读不到时
//! HTTP 照样 200，看 `state` 与 `reason`。处理函数在 `server.rs`（`h_name_diff`）。

use deploy_dash_proto as proto;
use proto::NameDiffView;

use crate::project_meta::encode_query_value;

/// 后端冷算的上限是 300 秒（超了它自己回 504），代理多等一会儿。
pub const BACKEND_TIMEOUT_SECS: u64 = 320;

/// 把面板给的查询参数校验后拼成后端的路径与查询串。`get` 按名字取一个参数（已经解过码）。
///
/// 入口三选一：`a` + `b`（两个会话之间）、`from` + `b`（一批增量的会话区间，基准由后端按会话链取）、
/// 都不给（以上一次提资为基准）。别的组合在这里就拒掉，不去打扰后端。
pub fn backend_path<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Result<String, String> {
    let text = |key: &str| get(key).map(str::trim).filter(|v| !v.is_empty());
    let number = |key: &str| -> Result<Option<u64>, String> {
        match text(key) {
            None => Ok(None),
            Some(raw) => raw.parse::<u64>().map(Some).map_err(|_| format!("{key} 要是非负整数，收到 {raw}")),
        }
    };
    let dbnum = match number("dbnum")? {
        Some(dbnum) if dbnum > 0 => dbnum,
        _ => return Err("要给 dbnum（正整数）".into()),
    };
    let (a, from, b) = (number("a")?, number("from")?, number("b")?);
    match (a, from, b) {
        (Some(_), None, Some(_)) | (None, Some(_), Some(_)) | (None, None, None) => {}
        (Some(_), Some(_), _) => return Err("a 与 from 只能给一个".into()),
        _ => return Err("a 和 b 一起给（两个会话之间），或 from 和 b 一起给（一批的会话区间），或都不给（以上一次提资为基准）".into()),
    }
    let mut pairs = vec![format!("dbnum={dbnum}")];
    for (key, value) in [("a", a), ("from", from), ("b", b), ("limit", number("limit")?), ("cursor", number("cursor")?)] {
        if let Some(value) = value {
            pairs.push(format!("{key}={value}"));
        }
    }
    for key in ["category", "unchanged", "rows", "refno"] {
        if let Some(value) = text(key) {
            pairs.push(format!("{key}={}", encode_query_value(value)));
        }
    }
    Ok(format!("/api/v1/name-diff?{}", pairs.join("&")))
}

/// 后端错误应答里的错误码（`{ error, message }` 的 `error`）；没有就是空串。
pub fn backend_code(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(|x| x.as_str()).map(str::to_string))
        .unwrap_or_default()
}

/// 读不到时的应答：只有 `state`、`reason`、`code` 有话。
pub fn unavailable(agent_version: &str, state: &str, reason: String, code: String) -> NameDiffView {
    NameDiffView {
        schema: proto::SCHEMA,
        agent_version: agent_version.into(),
        state: state.into(),
        reason,
        code,
        report: None,
    }
}

/// 读到了：后端的应答原样放进 `report`。
pub fn ok(agent_version: &str, report: serde_json::Value) -> NameDiffView {
    NameDiffView {
        schema: proto::SCHEMA,
        agent_version: agent_version.into(),
        state: proto::project_state::OK.into(),
        report: Some(report),
        ..NameDiffView::default()
    }
}

/// 模拟站点：协议样例里的那一份（8000 库一批增量按名称口径的结果）。
pub fn mock_view(agent_version: &str) -> NameDiffView {
    let sample: NameDiffView = proto::decode(proto::fixtures::NAME_DIFF).unwrap_or_default();
    NameDiffView {
        schema: proto::SCHEMA,
        agent_version: agent_version.into(),
        ..sample
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(pairs: &[(&str, &str)]) -> Result<String, String> {
        backend_path(|key| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| *v))
    }

    #[test]
    fn backend_path_keeps_the_three_entries_apart_and_rejects_the_rest() {
        assert_eq!(path(&[("dbnum", "8000")]).unwrap(), "/api/v1/name-diff?dbnum=8000", "都不给 = 以上一次提资为基准");
        assert_eq!(path(&[("dbnum", "8000"), ("from", "788"), ("b", "790")]).unwrap(), "/api/v1/name-diff?dbnum=8000&from=788&b=790");
        assert_eq!(
            path(&[("dbnum", " 8000 "), ("a", "787"), ("b", "790"), ("category", "added,modified"), ("unchanged", "all"), ("limit", "100"), ("cursor", "200")]).unwrap(),
            "/api/v1/name-diff?dbnum=8000&a=787&b=790&limit=100&cursor=200&category=added%2Cmodified&unchanged=all"
        );
        assert_eq!(
            path(&[("dbnum", "8000"), ("refno", "24384/26600,24384_26601"), ("rows", "0")]).unwrap(),
            "/api/v1/name-diff?dbnum=8000&rows=0&refno=24384%2F26600%2C24384_26601"
        );
        let bad: [&[(&str, &str)]; 9] = [
            &[],
            &[("dbnum", "0")],
            &[("dbnum", "x")],
            &[("dbnum", "8000"), ("a", "1")],
            &[("dbnum", "8000"), ("from", "1")],
            &[("dbnum", "8000"), ("b", "3")],
            &[("dbnum", "8000"), ("a", "1"), ("from", "2"), ("b", "3")],
            &[("dbnum", "8000"), ("limit", "-1")],
            &[("dbnum", "8000"), ("a", "1"), ("b", "two")],
        ];
        for pairs in bad {
            assert!(path(pairs).is_err(), "{pairs:?} 应当被拒绝");
        }
    }

    #[test]
    fn mock_view_is_the_protocol_sample_and_unavailable_has_no_report() {
        let view = mock_view("9.9.9");
        assert_eq!((view.state.as_str(), view.agent_version.as_str()), (proto::project_state::OK, "9.9.9"));
        let report = view.report.expect("样例带结果");
        assert_eq!(report["dbnum"], 8000);
        assert_eq!(report["rows"].as_array().map(Vec::len), Some(4));

        let down = unavailable("9.9.9", proto::project_state::BACKEND_DOWN, "后端没在跑".into(), String::new());
        assert!(down.report.is_none());
        assert_eq!(backend_code(r#"{"error":"SESSION_NOT_FOUND","message":"会话 9 不在链上"}"#), "SESSION_NOT_FOUND");
        assert_eq!(backend_code(""), "");
    }
}
