//! 异地协同线格式、主题路由与 HMAC-SHA256 签名/令牌协议（规范 8.2）。

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;

#[cfg(test)]
use super::clock::now_rfc3339;
use super::config::same_ident;

type HmacSha256 = Hmac<Sha256>;

pub const TOKEN_TTL_SECS: u64 = 24 * 3600;

pub fn sync_topic(group_id: &str) -> String { format!("Sync/E3d/{group_id}") }

pub fn manifest_prefix(group_id: &str) -> String { format!("Sync/E3d/{group_id}/manifest/") }

pub fn manifest_filter(group_id: &str) -> String { format!("Sync/E3d/{group_id}/manifest/+") }

pub fn manifest_topic(group_id: &str, location: &str) -> String {
    format!("Sync/E3d/{group_id}/manifest/{location}")
}

pub fn parse_manifest_topic(topic: &str) -> Option<(&str, &str)> {
    let rest = topic.strip_prefix("Sync/E3d/")?;
    let (group, location) = rest.split_once("/manifest/")?;
    if group.is_empty() || location.is_empty() || location.contains('/') {
        return None;
    }
    Some((group, location))
}

pub fn client_id(group_id: &str, location: &str, role: &str) -> String {
    format!("collab:{group_id}:{location}:{role}")
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SyncE3dFileMsg {
    pub file_names: Vec<String>,
    pub file_hashes: Vec<String>,
    pub file_server_host: String,
    pub location: String,
    #[serde(default)]
    pub group_id: String,
    pub timestamp: String,
    #[serde(default)]
    pub file_sesnos: Vec<u32>,
    #[serde(default)]
    pub file_urls: Vec<String>,
    #[serde(default)]
    pub sig: String,
}

impl SyncE3dFileMsg {
    #[cfg(test)]
    pub fn new(
        file_names: Vec<String>,
        file_hashes: Vec<String>,
        file_server_host: String,
        location: String,
        group_id: String,
    ) -> Self {
        Self::new_at(file_names, file_hashes, file_server_host, location, group_id, now_rfc3339())
    }

    pub fn new_at(
        file_names: Vec<String>,
        file_hashes: Vec<String>,
        file_server_host: String,
        location: String,
        group_id: String,
        timestamp: String,
    ) -> Self {
        Self {
            file_names,
            file_hashes,
            file_server_host,
            location,
            group_id,
            timestamp,
            file_sesnos: Vec::new(),
            file_urls: Vec::new(),
            sig: String::new(),
        }
    }

    pub fn download_url(&self, index: usize) -> Option<String> {
        if let Some(url) = self.declared_url(index) {
            return Some(url.to_string());
        }
        let name = self.file_names.get(index)?;
        Some(format!("{}/{name}.cba", self.file_server_host.trim_end_matches('/')))
    }

    pub fn declared_url(&self, index: usize) -> Option<&str> {
        self.file_urls
            .get(index)
            .map(String::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())
    }

    pub fn declared_sesno(&self, index: usize) -> Option<u32> {
        self.file_sesnos
            .get(index)
            .copied()
            .filter(|sesno| *sesno > 0)
    }

    pub fn declared_hash(&self, index: usize) -> Option<&str> {
        self.file_hashes
            .get(index)
            .map(String::as_str)
            .map(str::trim)
            .filter(|hash| !hash.is_empty())
    }
}

pub const MANIFEST_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OwnedEntry {
    pub dbnum: u32,
    pub file_name: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub rel_path: String,
    pub sesno: u32,
    pub hash: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeldEntry {
    pub dbnum: u32,
    pub file_name: String,
    pub sesno: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    pub version: u32,
    #[serde(default)]
    pub group_id: String,
    pub location: String,
    pub project_code: String,
    pub location_dbs: Vec<u32>,
    pub file_server_host: String,
    #[serde(rename = "relay_version", default)]
    pub relay_version: String,
    pub generated_at: String,
    pub owned: Vec<OwnedEntry>,
    pub held: Vec<HeldEntry>,
    #[serde(default)]
    pub sig: String,
}

impl Manifest {
    pub fn topic(&self) -> String { manifest_topic(&self.group_id, &self.location) }
}

fn hmac_hex(secret: &str, data: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts arbitrary secret length");
    mac.update(data);
    hex::encode(mac.finalize().into_bytes())
}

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

pub fn sign_value(value: &Value, secret: &str) -> String { hmac_hex(secret, &canonical_bytes(value)) }

pub fn sign<T: serde::Serialize>(message: &T, secret: &str) -> String {
    let value = serde_json::to_value(message).unwrap_or(Value::Null);
    sign_value(&value, secret)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureVerdict {
    Valid,
    NotRequired,
    Missing,
    Mismatch,
}

pub fn verify_bytes(payload: &[u8], secret: Option<&str>) -> SignatureVerdict {
    let Some(secret) = secret.filter(|s| !s.is_empty()) else {
        return SignatureVerdict::NotRequired;
    };
    let Ok(value) = serde_json::from_slice::<Value>(payload) else {
        return SignatureVerdict::Mismatch;
    };
    let provided = value.get("sig").and_then(Value::as_str).map(str::trim).unwrap_or("");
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

/// 统一入站门禁（签名校验 + 组隔离）：供增量消息与对账清单共同调用。
pub fn verify_inbound_envelope(
    payload: &[u8],
    topic_group: Option<&str>,
    msg_group: &str,
    own_group: &str,
    secret: Option<&str>,
    require_signature: bool,
) -> Option<String> {
    let sig_reason = match verify_bytes(payload, secret) {
        SignatureVerdict::Valid | SignatureVerdict::NotRequired => None,
        SignatureVerdict::Missing if !require_signature => None,
        SignatureVerdict::Missing => Some("rejected: 消息未签名而本站要求签名（require_signature）".to_string()),
        SignatureVerdict::Mismatch => {
            Some("rejected: 签名校验不通过（shared_secret 不一致或消息被篡改）".to_string())
        }
    };
    let topic_bad = topic_group.is_some_and(|g| !g.is_empty() && !same_ident(g, own_group));
    let group_bad = topic_bad || msg_group.is_empty() || !same_ident(msg_group, own_group);
    match (group_bad, sig_reason) {
        (false, reason) => reason,
        (true, None) => Some("rejected: group_mismatch".to_string()),
        (true, Some(reason)) if reason.contains("group_mismatch") => Some(reason),
        (true, Some(reason)) => Some(format!("{reason}; group_mismatch")),
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn download_token(secret: &str, path: &str, expires_at: u64) -> String {
    hmac_hex(secret, format!("{}\n{expires_at}", path.trim_start_matches('/')).as_bytes())
}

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

    #[test]
    fn topics_and_manifest_topic_parser() {
        assert_eq!(sync_topic("Scb-Main"), "Sync/E3d/Scb-Main");
        assert_eq!(manifest_topic("Scb-Main", "Site-A"), "Sync/E3d/Scb-Main/manifest/Site-A");
        assert_eq!(manifest_filter("Scb-Main"), "Sync/E3d/Scb-Main/manifest/+");
        assert_eq!(client_id("Scb-Main", "Site-A", "pub"), "collab:Scb-Main:Site-A:pub");
        assert_eq!(client_id("Scb-Main", "Site-A", "sub"), "collab:Scb-Main:Site-A:sub");
        assert_eq!(parse_manifest_topic("Sync/E3d/Scb-Main/manifest/Site-A"), Some(("Scb-Main", "Site-A")));
        assert_eq!(parse_manifest_topic("Sync/E3d/Scb-Main/manifest/a/b"), None);
    }

    #[test]
    fn canonical_form_and_sign_verify() {
        let a: Value = serde_json::from_str(r#"{"b":1,"a":[{"y":2,"x":1}],"sig":"zzz"}"#).unwrap();
        let b: Value = serde_json::from_str(r#"{"a":[{"x":1,"y":2}],"b":1}"#).unwrap();
        assert_eq!(canonical_bytes(&a), canonical_bytes(&b));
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
        let mut legacy = msg.clone();
        legacy.sig.clear();
        assert_eq!(verify_bytes(&serde_json::to_vec(&legacy).unwrap(), Some("secret")), SignatureVerdict::Missing);
        assert_eq!(
            verify_inbound_envelope(&bytes, None, &msg.group_id, "SCB-MAIN", Some("secret"), true),
            None
        );
        assert!(
            verify_inbound_envelope(&bytes, None, "other-group", "scb-main", Some("secret"), true)
                .unwrap()
                .contains("group_mismatch")
        );
    }

    #[test]
    fn download_token_round_trip_and_expiry() {
        let url = tokenized_url("http://a:4100/assets/archives/", "scb6000_0001.s33.cba", Some("s"), 1_000);
        assert!(url.starts_with("http://a:4100/assets/archives/scb6000_0001.s33.cba?e=87400&t="), "{url}");
        let query = url.split_once('?').unwrap().1;
        assert!(verify_download("scb6000_0001.s33.cba", Some(query), Some("s"), 1_000));
        assert!(verify_download("/scb6000_0001.s33.cba", Some(query), Some("s"), 87_400));
        assert!(!verify_download("scb6000_0001.s33.cba", Some(query), Some("s"), 87_401));
        assert!(!verify_download("other.cba", Some(query), Some("s"), 1_000));
        assert!(!verify_download("scb6000_0001.s33.cba", Some(query), Some("x"), 1_000));
        assert!(!verify_download("scb6000_0001.s33.cba", None, Some("s"), 1_000));
        assert!(verify_download("scb6000_0001.s33.cba", None, None, 1_000));
    }
}
