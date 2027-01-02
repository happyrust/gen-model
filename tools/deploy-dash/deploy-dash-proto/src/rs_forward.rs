//! `rs-server` 测试人员 `/forward` 跳转相关协议类型与纯 URL 构造器（`schema = 1`）。

use serde::{Deserialize, Serialize};

#[path = "rs_forward_url.rs"]
mod rs_forward_url;

pub use rs_forward_url::{RS_FORWARD_MAJORS, RS_FORWARD_ROLES, build_rs_forward_url_parts};

/// `GET /v1/rs-server/users` 与 `GET /api/v1/forward/users` 返回的单个人员条目。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RsForwardUser {
    /// 账号编码（布置平台 `pb_human.Code` 或 PDMS `USER` 名）。
    pub code: String,
    /// 中文姓名（无中文名时为空串）。
    pub name: String,
    /// 由 `rs-server` 计算好的 `/forward` 校验串（`MD5(code + salt).to_uppercase()`）。
    pub forward_key: String,
}

/// `GET /v1/rs-server/users` 的应答。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RsForwardUsersReply {
    pub schema: u32,
    /// `"puhua"` | `"pdms"` | `"unknown"`
    pub source: String,
    pub users: Vec<RsForwardUser>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
}

/// 将 `rs-server` 根地址（或带 `tab=room_tree` 等查询串的地址）改写为 `/forward?token=...`。
pub fn build_rs_forward_url(
    base_url: &str,
    user: Option<&RsForwardUser>,
    major: &str,
    role: &str,
) -> String {
    build_rs_forward_url_parts(
        base_url,
        user.map(|u| (u.code.as_str(), u.forward_key.as_str())),
        major,
        role,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rs_forward_url::{encode_base64, percent_encode_query_component};

    fn kangwp() -> RsForwardUser {
        RsForwardUser {
            code: "KANGWP".into(),
            name: "康文平".into(),
            forward_key: "87825147060BDAA6E940623D3EDFA2ED".into(),
        }
    }

    #[test]
    fn base64_matches_standard_rfc4648() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(
            encode_base64("KANGWP_test_test_87825147060BDAA6E940623D3EDFA2ED".as_bytes()),
            "S0FOR1dQX3Rlc3RfdGVzdF84NzgyNTE0NzA2MEJEQUE2RTk0MDYyM0QzRURGQTJFRA=="
        );
    }

    #[test]
    fn build_rs_forward_url_passes_through_without_user_or_invalid_user() {
        assert_eq!(
            build_rs_forward_url("http://127.0.0.1:9098/", None, "GY", "设计"),
            "http://127.0.0.1:9098/"
        );
        let bad = RsForwardUser {
            code: "BAD_USER".into(),
            name: "坏".into(),
            forward_key: "ABC".into(),
        };
        assert_eq!(
            build_rs_forward_url("http://127.0.0.1:9098/", Some(&bad), "GY", "设计"),
            "http://127.0.0.1:9098/"
        );
    }

    #[test]
    fn build_rs_forward_url_encodes_chinese_role_and_preserves_query_and_hash() {
        let url = build_rs_forward_url(
            "http://127.0.0.1:9098/?tab=room_tree&room=24381%2F100#top",
            Some(&kangwp()),
            "DQ",
            "查看",
        );
        assert!(url.starts_with("http://127.0.0.1:9098/forward?tab=room_tree&room=24381%2F100&token="));
        assert!(url.ends_with("#top"));
        assert!(!url.contains('+'));
        let want_b64 = encode_base64("KANGWP_DQ_查看_87825147060BDAA6E940623D3EDFA2ED".as_bytes());
        assert!(url.contains(&percent_encode_query_component(&want_b64)));
    }
}
