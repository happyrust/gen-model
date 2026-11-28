//! 消息签名：`Sync/E3d/<group_id>` 消息与对账清单的 HMAC-SHA256，以及 CBA 下载令牌。
//!
//! 威胁：broker 若能被外人连上（匿名、或口令泄露），发一条同步消息就能让全网站点 clone 他指定
//! 的文件——消息里的 `file_hashes` 由发送方给出，校验只能挡传输损坏、挡不住恶意发送方。全网共享一个
//! `relay_shared_secret`（toml / `RELAY_SHARED_SECRET`），发送端对消息签名，接收端验签不过直接丢弃并
//! 落一行 `rejected` 台账。
//!
//! 规范化：对消息的 JSON 对象去掉 `sig` 键后**按键名排序**递归序列化（与 serde_json 是否开
//! `preserve_order`、结构体字段顺序、新旧版本多出来的字段都无关——接收端按收到的字段原样算，
//! 不会因为自己的结构体缺字段而对不上）。签名值为小写 hex。
//!
//! 下载令牌：`/assets/archives/<path>?e=<unix 秒>&t=<hex(HMAC(secret, "<path>\n<e>"))>`，
//! 发送端生成 24 h 有效的地址；接收端照单下载即可（`file_urls` / manifest 里就是带令牌的完整 URL）。

use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// 下载令牌有效期（秒）。
pub const TOKEN_TTL_SECS: u64 = 24 * 3600;

fn hmac_hex(secret: &str, data: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC 接受任意长度密钥");
    mac.update(data);
    hex::encode(mac.finalize().into_bytes())
}

/// 规范化字节：对象键按字典序排序、去掉顶层 `sig`，数组保持顺序，标量照 serde_json 默认输出。
pub fn canonical_bytes(value: &Value) -> Vec<u8> {
    fn canonical(value: &Value, out: &mut String, strip_sig: bool) {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().filter(|k| !(strip_sig && *k == "sig")).collect();
                keys.sort();
                out.push('{');
                for (i, key) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(key).unwrap_or_default());
                    out.push(':');
                    canonical(&map[*key], out, false);
                }
                out.push('}');
            }
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    canonical(item, out, false);
                }
                out.push(']');
            }
            other => out.push_str(&serde_json::to_string(other).unwrap_or_default()),
        }
    }
    let mut out = String::new();
    canonical(value, &mut out, true);
    out.into_bytes()
}

/// 对一个可序列化消息签名（忽略其 `sig` 字段）。
pub fn sign_value(value: &Value, secret: &str) -> String {
    hmac_hex(secret, &canonical_bytes(value))
}

pub fn sign<T: serde::Serialize>(message: &T, secret: &str) -> String {
    let value = serde_json::to_value(message).unwrap_or(Value::Null);
    sign_value(&value, secret)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureVerdict {
    /// 验签通过。
    Valid,
    /// 本站没配 secret，不校验。
    NotRequired,
    /// 消息没带签名（旧发送端）。
    Missing,
    /// 签名对不上。
    Mismatch,
}

/// 对收到的原始字节验签：`secret` 为 None 时不校验。
pub fn verify_bytes(payload: &[u8], secret: Option<&str>) -> SignatureVerdict {
    let Some(secret) = secret.filter(|s| !s.is_empty()) else {
        return SignatureVerdict::NotRequired;
    };
    let Ok(value) = serde_json::from_slice::<Value>(payload) else {
        return SignatureVerdict::Mismatch;
    };
    let provided = value
        .get("sig")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if provided.is_empty() {
        return SignatureVerdict::Missing;
    }
    let expected = sign_value(&value, secret);
    if constant_time_eq(expected.as_bytes(), provided.to_ascii_lowercase().as_bytes()) {
        SignatureVerdict::Valid
    } else {
        SignatureVerdict::Mismatch
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// 下载令牌：`path` 是 `/assets/archives` 之后的相对路径（如 `scb6000_0001.s33.cba`）。
pub fn download_token(secret: &str, path: &str, expires_at: u64) -> String {
    hmac_hex(secret, format!("{}\n{expires_at}", path.trim_start_matches('/')).as_bytes())
}

/// 给一个 CBA 下载地址加上令牌查询串（没有 secret 原样返回）。
pub fn tokenized_url(base_url: &str, path: &str, secret: Option<&str>, now_secs: u64) -> String {
    let url = format!("{}/{}", base_url.trim_end_matches('/'), path.trim_start_matches('/'));
    match secret.filter(|s| !s.is_empty()) {
        Some(secret) => {
            let expires_at = now_secs + TOKEN_TTL_SECS;
            format!("{url}?e={expires_at}&t={}", download_token(secret, path, expires_at))
        }
        None => url,
    }
}

/// 校验下载请求：`query` 是原始查询串。`secret` 为 None → 放行。
pub fn verify_download(path: &str, query: Option<&str>, secret: Option<&str>, now_secs: u64) -> bool {
    let Some(secret) = secret.filter(|s| !s.is_empty()) else {
        return true;
    };
    let Some(query) = query else {
        return false;
    };
    let mut expires: Option<u64> = None;
    let mut token: Option<String> = None;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        match key {
            "e" => expires = value.parse().ok(),
            "t" => token = Some(value.to_ascii_lowercase()),
            _ => {}
        }
    }
    let (Some(expires), Some(token)) = (expires, token) else {
        return false;
    };
    if expires < now_secs {
        return false;
    }
    constant_time_eq(download_token(secret, path, expires).as_bytes(), token.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::mqtt_msg::SyncE3dFileMsg;

    #[test]
    fn canonical_form_is_key_sorted_and_ignores_sig() {
        let a: Value = serde_json::from_str(r#"{"b":1,"a":[{"y":2,"x":1}],"sig":"zzz"}"#).unwrap();
        let b: Value = serde_json::from_str(r#"{"a":[{"x":1,"y":2}],"b":1}"#).unwrap();
        assert_eq!(canonical_bytes(&a), canonical_bytes(&b));
        assert_eq!(String::from_utf8(canonical_bytes(&a)).unwrap(), r#"{"a":[{"x":1,"y":2}],"b":1}"#);
    }

    #[test]
    fn sign_and_verify_round_trip_and_tamper() {
        let mut msg = SyncE3dFileMsg::new(
            vec!["scb6000_0001".into()],
            vec!["h".into()],
            "http://a/assets/archives".into(),
            "site-a".into(),
            "scb-main".into(),
        );
        msg.file_sesnos = vec![33];
        msg.sig = sign(&msg, "secret");
        let bytes = serde_json::to_vec(&msg).unwrap();
        assert_eq!(verify_bytes(&bytes, Some("secret")), SignatureVerdict::Valid);
        assert_eq!(verify_bytes(&bytes, Some("other")), SignatureVerdict::Mismatch);
        assert_eq!(verify_bytes(&bytes, None), SignatureVerdict::NotRequired);

        // 旧发送端：没有 sig
        let mut legacy = msg.clone();
        legacy.sig.clear();
        assert_eq!(verify_bytes(&serde_json::to_vec(&legacy).unwrap(), Some("secret")), SignatureVerdict::Missing);

        // 篡改 file_server_host → 不过
        let mut tampered: Value = serde_json::from_slice(&bytes).unwrap();
        tampered["file_server_host"] = Value::String("http://evil/x".into());
        assert_eq!(verify_bytes(&serde_json::to_vec(&tampered).unwrap(), Some("secret")), SignatureVerdict::Mismatch);

        // 接收端多认识一个字段也不影响：按收到的字段算（这里模拟发送端多带了字段）
        let mut extended: Value = serde_json::from_slice(&bytes).unwrap();
        extended["future_field"] = Value::Bool(true);
        extended["sig"] = Value::String(sign_value(&extended, "secret"));
        assert_eq!(verify_bytes(&serde_json::to_vec(&extended).unwrap(), Some("secret")), SignatureVerdict::Valid);
    }

    #[test]
    fn changing_group_id_fails_verify() {
        let mut msg = SyncE3dFileMsg::new(
            vec!["scb6000_0001".into()],
            vec!["h".into()],
            "http://a/assets/archives".into(),
            "site-a".into(),
            "scb-main".into(),
        );
        msg.sig = sign(&msg, "secret");
        assert_eq!(verify_bytes(&serde_json::to_vec(&msg).unwrap(), Some("secret")), SignatureVerdict::Valid);
        msg.group_id = "other-group".into();
        assert_eq!(
            verify_bytes(&serde_json::to_vec(&msg).unwrap(), Some("secret")),
            SignatureVerdict::Mismatch
        );
    }

    #[test]
    fn download_token_round_trip_and_expiry() {
        let url = tokenized_url("http://a:4100/assets/archives/", "scb6000_0001.s33.cba", Some("s"), 1_000);
        assert!(url.starts_with("http://a:4100/assets/archives/scb6000_0001.s33.cba?e=87400&t="), "{url}");
        let query = url.split_once('?').unwrap().1;
        assert!(verify_download("scb6000_0001.s33.cba", Some(query), Some("s"), 1_000));
        assert!(verify_download("/scb6000_0001.s33.cba", Some(query), Some("s"), 87_400), "到期当秒仍有效");
        assert!(!verify_download("scb6000_0001.s33.cba", Some(query), Some("s"), 87_401), "过期");
        assert!(!verify_download("other.cba", Some(query), Some("s"), 1_000), "换路径不行");
        assert!(!verify_download("scb6000_0001.s33.cba", Some(query), Some("x"), 1_000), "换密钥不行");
        assert!(!verify_download("scb6000_0001.s33.cba", None, Some("s"), 1_000), "没带令牌不行");
        assert!(verify_download("scb6000_0001.s33.cba", None, None, 1_000), "没配 secret 放行");
        assert_eq!(
            tokenized_url("http://a/assets/archives", "x.cba", None, 0),
            "http://a/assets/archives/x.cba"
        );
    }
}
