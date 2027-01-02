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

/// 独立白名单，避免旧版后端忽略筛选参数后误返回未筛选的名称明细。
pub fn increment_path<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Result<String, String> {
    let dbnum = get("dbnum")
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| "请填写有效的 DB 号".to_owned())?;
    let mut path = format!("/api/v1/increment-view?dbnum={dbnum}");
    for key in [
        "site", "since", "until", "by_name", "by_unit", "ignore_coordinate_roundoff", "a", "from", "b", "limit", "cursor",
    ] {
        if let Some(value) = get(key).map(str::trim).filter(|s| !s.is_empty()) {
            path.push_str(&format!("&{key}={}", encode_query_value(value)));
        }
    }
    Ok(path)
}

pub fn mock_increment<'a>(version: &str, get: impl Fn(&str) -> Option<&'a str>) -> NameDiffView {
    let db = get("dbnum")
        .unwrap_or("8000")
        .parse::<u32>()
        .unwrap_or_default();
    let by_name = get("by_name") == Some("true");
    let by_unit = get("by_unit") == Some("true");
    let refno = if by_unit { "8000/10" } else { "8000/11" };
    let mut items = vec![serde_json::json!({
        "category":"modified", "name":if by_unit {"/EQ-A"} else {"/BOX-A"},
        "noun":if by_unit {"EQUI"} else {"BOX"}, "old_refno":refno,"new_refno":refno,
        "reasons":[if by_unit {"成员 /BOX-A · XLEN 变化"} else {"XLEN 变化"}]
    })];
    if !by_name {
        items.push(serde_json::json!({"category":"added","name":"/BRAN-S","noun":"BRAN","old_refno":null,"new_refno":"8000/81","reasons":["新增参考号"]}));
        items.push(serde_json::json!({"category":"deleted","name":"/BRAN-S","noun":"BRAN","old_refno":"8000/31","new_refno":null,"reasons":["删除参考号"]}));
    }
    if db != 8000 || !matches!(get("site"), None | Some("/SITE-A" | "8000/1")) {
        items.clear();
    }
    let pair = usize::from(items.len() == 3);
    let mut report = serde_json::json!({
        "dbnum":db,"by_name":by_name,"by_unit":by_unit,"a":787,"b":790,
        "first_save":"2026-12-01T01:00:00Z","last_save":"2026-12-01T02:00:00Z",
        "sites":[{"name":"/SITE-A","refno":"8000/1"}],"total":items.len(),"added":pair,"deleted":pair,
        "modified":usize::from(!items.is_empty()),"hidden_renumbered":usize::from(by_name && !items.is_empty()),
        "unassigned":0,"items":items,"next_cursor":null,"warnings":["模拟站点示例，保存时间固定"]
    });
    if by_name && get("ignore_coordinate_roundoff") == Some("true") {
        report["hidden_coordinate_roundoff"] = 0.into();
    }
    ok(version, report)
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

    #[test]
    fn increment_path_keeps_scope_and_does_not_forward_unknown_parameters() {
        let args = [
            ("dbnum", "8000"),
            ("site", "8000/1"),
            ("by_name", "true"),
            ("by_unit", "false"),
            ("a", "3"),
            ("b", "7"),
            ("extra", "x"),
        ];
        let get = |key: &str| args.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
        assert_eq!(
            increment_path(get).unwrap(),
            "/api/v1/increment-view?dbnum=8000&site=8000%2F1&by_name=true&by_unit=false&a=3&b=7"
        );
        let by_member = mock_increment("test", get).report.unwrap();
        let by_unit = mock_increment("test", |key| {
            if key == "by_unit" { Some("true") } else { get(key) }
        })
        .report
        .unwrap();
        assert_eq!(by_member["total"], 1);
        assert_eq!(by_unit["total"], 1);
        assert_eq!(by_member["items"][0]["new_refno"], "8000/11");
        assert_eq!(by_unit["items"][0]["new_refno"], "8000/10");
        assert!(increment_path(|_| None).is_err());
        let filtered = |key: &str| {
            if key == "ignore_coordinate_roundoff" { Some("true") } else { get(key) }
        };
        assert!(increment_path(filtered).unwrap().contains("&ignore_coordinate_roundoff=true&"));
        assert!(by_member.get("hidden_coordinate_roundoff").is_none());
        assert_eq!(mock_increment("test", filtered).report.unwrap()["hidden_coordinate_roundoff"], 0);
    }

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
