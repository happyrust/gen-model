//! 成员配置 `RelayConfig`（规范 8.1.1）。
//!
//! 落盘键在 `relay.toml`，由控制面用 `toml_edit` 写（未知键保留）。这里只负责把已解析的
//! 顶层表变成结构体并校验。不读环境变量，不读 `DbOption`。

use std::fmt;

use serde_json::Value as JsonValue;

/// 标识格式：`group_id` 与 `location`。比较用 [`same_ident`]（不分大小写）。
pub fn is_ident(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    let mut len = 1usize;
    for ch in chars {
        if len >= 32 || !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-') {
            return false;
        }
        len += 1;
    }
    true
}

pub fn same_ident(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    pub field: String,
    pub reason: String,
}

impl FieldError {
    fn new(field: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            reason: reason.into(),
        }
    }
}

/// 一次激活用的成员配置。秘密字段不进 [`Debug`] / [`Display`]。
#[derive(Clone, PartialEq, Eq)]
pub struct RelayConfig {
    pub schema: u32,
    pub group_id: String,
    pub project_code: String,
    pub location: String,
    pub location_dbs: Vec<u32>,
    pub broker_host: String,
    pub broker_port: u16,
    pub broker_username: String,
    pub broker_password: String,
    pub shared_secret: String,
    pub advertise_base: String,
    pub manifest_interval_secs: u64,
    pub detect_interval_secs: u64,
    pub require_signature: bool,
    pub readonly_copies: bool,
    pub backup_keep: usize,
    pub inbox_max_attempts: u32,
    pub updated_at: Option<String>,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            schema: 1,
            group_id: String::new(),
            project_code: String::new(),
            location: String::new(),
            location_dbs: Vec::new(),
            broker_host: String::new(),
            broker_port: 1883,
            broker_username: String::new(),
            broker_password: String::new(),
            shared_secret: String::new(),
            advertise_base: String::new(),
            manifest_interval_secs: 300,
            detect_interval_secs: 30,
            require_signature: true,
            readonly_copies: true,
            backup_keep: 2,
            inbox_max_attempts: 12,
            updated_at: None,
        }
    }
}

impl RelayConfig {
    /// 单测用的一份合法配置。秘密是固定哨兵，断言日志时不要把它打出来。
    pub fn for_test(group_id: &str, location: &str) -> Self {
        Self {
            schema: 1,
            group_id: group_id.to_string(),
            project_code: "SCB".to_string(),
            location: location.to_string(),
            location_dbs: vec![6000],
            broker_host: "127.0.0.1".to_string(),
            broker_port: 1883,
            broker_username: format!("collab-{group_id}"),
            broker_password: "test-broker-password".to_string(),
            shared_secret: "0123456789abcdef0123456789abcdef".to_string(),
            advertise_base: "http://127.0.0.1:9099".to_string(),
            manifest_interval_secs: 300,
            detect_interval_secs: 30,
            require_signature: true,
            readonly_copies: true,
            backup_keep: 2,
            inbox_max_attempts: 12,
            updated_at: None,
        }
    }

    /// 其他成员下载 CBA 的基址：`<advertise_base>/api/v1/collab/archives`。
    /// 消息和清单里的 `file_server_host` 填这个值。
    pub fn archives_url(&self) -> String {
        format!(
            "{}/api/v1/collab/archives",
            self.advertise_base.trim_end_matches('/')
        )
    }

    /// 空串视为没配。验签与令牌用它；不要把空串当密钥。
    pub fn shared_secret_opt(&self) -> Option<&str> {
        if self.shared_secret.is_empty() {
            None
        } else {
            Some(self.shared_secret.as_str())
        }
    }

    pub fn project_matches(&self, backend_project_code: &str) -> bool {
        self.project_code
            .eq_ignore_ascii_case(backend_project_code.trim())
    }

    /// 重新激活时「连接参数没变」的六个字段（规范 8.1.5）。
    pub fn same_connection(&self, other: &Self) -> bool {
        self.broker_host == other.broker_host
            && self.broker_port == other.broker_port
            && self.location == other.location
            && self.group_id == other.group_id
            && self.broker_username == other.broker_username
            && self.broker_password == other.broker_password
    }
}

impl fmt::Debug for RelayConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayConfig")
            .field("schema", &self.schema)
            .field("group_id", &self.group_id)
            .field("project_code", &self.project_code)
            .field("location", &self.location)
            .field("location_dbs", &self.location_dbs)
            .field("broker_host", &self.broker_host)
            .field("broker_port", &self.broker_port)
            .field("broker_username", &self.broker_username)
            .field("broker_password", &"<redacted>")
            .field("shared_secret", &"<redacted>")
            .field("advertise_base", &self.advertise_base)
            .field("manifest_interval_secs", &self.manifest_interval_secs)
            .field("detect_interval_secs", &self.detect_interval_secs)
            .field("require_signature", &self.require_signature)
            .field("readonly_copies", &self.readonly_copies)
            .field("backup_keep", &self.backup_keep)
            .field("inbox_max_attempts", &self.inbox_max_attempts)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

impl fmt::Display for RelayConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}@{}:{} group={} location={} user={}",
            self.project_code,
            self.broker_host,
            self.broker_port,
            self.group_id,
            self.location,
            self.broker_username
        )
    }
}

/// 从 toml 文本解析并校验。toml 本身不合法时 `field` 为 `relay.toml`。
pub fn parse_toml(text: &str) -> Result<RelayConfig, Vec<FieldError>> {
    let value: toml::Value = toml::from_str(text).map_err(|error| {
        vec![FieldError::new(
            "relay.toml",
            format!("不是合法的 TOML：{error}"),
        )]
    })?;
    from_toml(&value)
}

pub fn from_toml(value: &toml::Value) -> Result<RelayConfig, Vec<FieldError>> {
    let mut errors = Vec::new();
    let mut config = RelayConfig::default();

    if let Some(schema) = value.get("schema") {
        match schema.as_integer() {
            Some(1) => config.schema = 1,
            Some(other) => errors.push(FieldError::new(
                "schema",
                format!("只认 1，读到 {other}"),
            )),
            None => errors.push(FieldError::new("schema", "必须是整数")),
        }
    }

    match required_string(value, "group_id") {
        Ok(text) => config.group_id = text,
        Err(error) => errors.push(error),
    }
    match required_string(value, "project_code") {
        Ok(text) => config.project_code = text,
        Err(error) => errors.push(error),
    }
    match required_string(value, "location") {
        Ok(text) => config.location = text,
        Err(error) => errors.push(error),
    }
    match required_string(value, "broker_host") {
        Ok(text) => config.broker_host = text,
        Err(error) => errors.push(error),
    }
    match required_string(value, "broker_username") {
        Ok(text) => config.broker_username = text,
        Err(error) => errors.push(error),
    }
    match required_string(value, "broker_password") {
        Ok(text) => config.broker_password = text,
        Err(error) => errors.push(error),
    }
    match required_string(value, "shared_secret") {
        Ok(text) => config.shared_secret = text,
        Err(error) => errors.push(error),
    }
    match required_string(value, "advertise_base") {
        Ok(text) => config.advertise_base = text,
        Err(error) => errors.push(error),
    }

    if let Some(port) = value.get("broker_port") {
        match port.as_integer() {
            Some(port) if (1..=65535).contains(&port) => config.broker_port = port as u16,
            Some(port) => errors.push(FieldError::new(
                "broker_port",
                format!("必须在 1–65535，读到 {port}"),
            )),
            None => errors.push(FieldError::new("broker_port", "必须是整数")),
        }
    }
    if let Some(dbs) = value.get("location_dbs") {
        match dbs.as_array() {
            Some(items) => {
                let mut parsed = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    match item.as_integer() {
                        Some(db) if (1..=2_147_483_647).contains(&db) => parsed.push(db as u32),
                        Some(db) => errors.push(FieldError::new(
                            format!("location_dbs[{index}]"),
                            format!("必须在 1–2147483647，读到 {db}"),
                        )),
                        None => errors.push(FieldError::new(
                            format!("location_dbs[{index}]"),
                            "必须是整数",
                        )),
                    }
                }
                config.location_dbs = parsed;
            }
            None => errors.push(FieldError::new("location_dbs", "必须是整数数组")),
        }
    }
    assign_u64(
        value,
        "manifest_interval_secs",
        10,
        u64::MAX,
        &mut config.manifest_interval_secs,
        &mut errors,
    );
    assign_u64(
        value,
        "detect_interval_secs",
        1,
        u64::MAX,
        &mut config.detect_interval_secs,
        &mut errors,
    );
    assign_bool(value, "require_signature", &mut config.require_signature, &mut errors);
    assign_bool(value, "readonly_copies", &mut config.readonly_copies, &mut errors);
    if let Some(keep) = value.get("backup_keep") {
        match keep.as_integer() {
            Some(keep) if (0..=20).contains(&keep) => config.backup_keep = keep as usize,
            Some(keep) => errors.push(FieldError::new(
                "backup_keep",
                format!("必须在 0–20，读到 {keep}"),
            )),
            None => errors.push(FieldError::new("backup_keep", "必须是整数")),
        }
    }
    if let Some(max) = value.get("inbox_max_attempts") {
        match max.as_integer() {
            Some(max) if (1..=100).contains(&max) => config.inbox_max_attempts = max as u32,
            Some(max) => errors.push(FieldError::new(
                "inbox_max_attempts",
                format!("必须在 1–100，读到 {max}"),
            )),
            None => errors.push(FieldError::new("inbox_max_attempts", "必须是整数")),
        }
    }
    if let Some(updated) = value.get("updated_at") {
        match updated.as_str() {
            Some(text) if !text.trim().is_empty() => config.updated_at = Some(text.to_string()),
            Some(_) => errors.push(FieldError::new("updated_at", "不能是空串")),
            None => errors.push(FieldError::new("updated_at", "必须是字符串")),
        }
    }

    errors.extend(validate(&config));
    if errors.is_empty() {
        Ok(config)
    } else {
        Err(errors)
    }
}

pub fn validate(config: &RelayConfig) -> Vec<FieldError> {
    let mut errors = Vec::new();
    if config.schema != 1 {
        errors.push(FieldError::new("schema", "只认 1"));
    }
    if !is_ident(&config.group_id) {
        errors.push(FieldError::new(
            "group_id",
            "须为标识格式：字母或数字开头，其余为字母、数字、下划线或连字符，最长 32",
        ));
    }
    if config.project_code.trim().is_empty() {
        errors.push(FieldError::new("project_code", "不能为空"));
    }
    if !is_ident(&config.location) {
        errors.push(FieldError::new(
            "location",
            "须为标识格式：字母或数字开头，其余为字母、数字、下划线或连字符，最长 32",
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for (index, db) in config.location_dbs.iter().enumerate() {
        if !(1..=2_147_483_647).contains(db) {
            errors.push(FieldError::new(
                format!("location_dbs[{index}]"),
                "必须在 1–2147483647",
            ));
        } else if !seen.insert(*db) {
            errors.push(FieldError::new(
                format!("location_dbs[{index}]"),
                format!("库号 {db} 重复"),
            ));
        }
    }
    if config.broker_host.trim().is_empty()
        || config.broker_host.contains("://")
        || config.broker_host.contains('/')
        || config.broker_host.chars().any(|ch| ch.is_whitespace())
    {
        errors.push(FieldError::new(
            "broker_host",
            "不能为空，且不能含 ://、/ 或空白",
        ));
    }
    if !(1..=65535).contains(&config.broker_port) {
        errors.push(FieldError::new("broker_port", "必须在 1–65535"));
    }
    if config.broker_username.trim().is_empty() {
        errors.push(FieldError::new("broker_username", "不能为空"));
    }
    if config.broker_password.is_empty() {
        errors.push(FieldError::new("broker_password", "不能为空"));
    }
    if config.shared_secret.chars().count() < 32 {
        errors.push(FieldError::new("shared_secret", "至少 32 个字符"));
    }
    if let Err(reason) = check_advertise(&config.advertise_base) {
        errors.push(FieldError::new("advertise_base", reason));
    }
    if config.manifest_interval_secs < 10 {
        errors.push(FieldError::new("manifest_interval_secs", "必须 ≥ 10"));
    }
    if config.detect_interval_secs < 1 {
        errors.push(FieldError::new("detect_interval_secs", "必须 ≥ 1"));
    }
    if config.backup_keep > 20 {
        errors.push(FieldError::new("backup_keep", "必须在 0–20"));
    }
    if !(1..=100).contains(&config.inbox_max_attempts) {
        errors.push(FieldError::new("inbox_max_attempts", "必须在 1–100"));
    }
    errors
}

fn required_string(value: &toml::Value, key: &str) -> Result<String, FieldError> {
    match value.get(key) {
        Some(toml::Value::String(text)) if !text.is_empty() => Ok(text.clone()),
        Some(toml::Value::String(_)) => Err(FieldError::new(key, "不能为空")),
        Some(_) => Err(FieldError::new(key, "必须是字符串")),
        None => Err(FieldError::new(key, "必填")),
    }
}

fn assign_u64(
    value: &toml::Value,
    key: &str,
    min: u64,
    max: u64,
    slot: &mut u64,
    errors: &mut Vec<FieldError>,
) {
    let Some(raw) = value.get(key) else {
        return;
    };
    match raw.as_integer() {
        Some(number) if number >= 0 && (number as u64) >= min && (number as u64) <= max => {
            *slot = number as u64;
        }
        Some(number) => errors.push(FieldError::new(
            key,
            format!("必须在 {min}–{max}，读到 {number}"),
        )),
        None => errors.push(FieldError::new(key, "必须是整数")),
    }
}

fn assign_bool(
    value: &toml::Value,
    key: &str,
    slot: &mut bool,
    errors: &mut Vec<FieldError>,
) {
    let Some(raw) = value.get(key) else {
        return;
    };
    match raw.as_bool() {
        Some(flag) => *slot = flag,
        None => errors.push(FieldError::new(key, "必须是布尔值")),
    }
}

pub fn check_advertise(raw: &str) -> Result<(), String> {
    let url = url::Url::parse(raw).map_err(|_| "不是合法的 URL".to_string())?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err("必须以 http:// 或 https:// 开头".into());
    }
    if url.host_str().filter(|host| !host.is_empty()).is_none() {
        return Err("缺少主机".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("不能带查询串".into());
    }
    if url.path() != "/" && !url.path().is_empty() {
        return Err("不能带路径".into());
    }
    let after = raw.split_once("://").map(|(_, rest)| rest).unwrap_or("");
    let authority = after.split(['/', '?', '#']).next().unwrap_or("");
    let explicit_port = if let Some(host) = authority.strip_prefix('[') {
        host.split_once(']').is_some_and(|(_, rest)| rest.starts_with(':'))
    } else {
        authority.matches(':').count() == 1
    };
    if !explicit_port {
        return Err("必须写明端口".into());
    }
    Ok(())
}

/// 控制面把校验错误放进 `detail`。
pub fn detail_json(error: &FieldError) -> JsonValue {
    serde_json::json!({ "field": error.field, "reason": error.reason })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_toml() -> String {
        r#"
schema = 1
group_id = "scb-main"
project_code = "SCB"
location = "site-a"
location_dbs = [6000, 6001]
broker_host = "127.0.0.1"
broker_port = 1883
broker_username = "collab-scb-main"
broker_password = "pw"
shared_secret = "0123456789abcdef0123456789abcdef"
advertise_base = "http://10.0.0.8:9099"
unknown_kept_by_writer = true
"#
        .to_string()
    }

    #[test]
    fn defaults_and_full_parse() {
        let config = parse_toml(&sample_toml()).expect("合法配置");
        assert_eq!(config.group_id, "scb-main");
        assert_eq!(config.location_dbs, vec![6000, 6001]);
        assert_eq!(config.manifest_interval_secs, 300);
        assert_eq!(config.detect_interval_secs, 30);
        assert!(config.require_signature);
        assert!(config.readonly_copies);
        assert_eq!(config.backup_keep, 2);
        assert_eq!(config.inbox_max_attempts, 12);
        assert_eq!(
            config.archives_url(),
            "http://10.0.0.8:9099/api/v1/collab/archives"
        );
        assert!(config.project_matches("scb"));
    }

    fn with_override(key: &str, literal: &str) -> String {
        let mut lines: Vec<String> = sample_toml()
            .lines()
            .filter(|line| {
                let trimmed = line.trim();
                !(trimmed.starts_with(key) && trimmed[key.len()..].trim_start().starts_with('='))
            })
            .map(str::to_string)
            .collect();
        lines.push(format!("{key} = {literal}"));
        lines.join("\n")
    }

    #[test]
    fn each_rule_reports_its_field() {
        let cases = [
            ("group_id", "\"has space\"", "group_id"),
            ("location", "\"\"", "location"),
            ("project_code", "\"\"", "project_code"),
            ("location_dbs", "[6000, 6000]", "location_dbs[1]"),
            ("location_dbs", "[0]", "location_dbs[0]"),
            ("broker_host", "\"http://x\"", "broker_host"),
            ("broker_port", "0", "broker_port"),
            ("broker_username", "\"\"", "broker_username"),
            ("broker_password", "\"\"", "broker_password"),
            ("shared_secret", "\"short\"", "shared_secret"),
            ("advertise_base", "\"http://host/extra\"", "advertise_base"),
            ("advertise_base", "\"http://host\"", "advertise_base"),
            ("manifest_interval_secs", "9", "manifest_interval_secs"),
            ("detect_interval_secs", "0", "detect_interval_secs"),
            ("backup_keep", "21", "backup_keep"),
            ("inbox_max_attempts", "0", "inbox_max_attempts"),
            ("schema", "2", "schema"),
        ];
        for (key, literal, field) in cases {
            let errors = parse_toml(&with_override(key, literal)).expect_err(field);
            assert!(
                errors.iter().any(|error| error.field == field),
                "{field} 没有出现在 {errors:?}（{key} = {literal}）"
            );
        }
    }

    #[test]
    fn debug_and_display_hide_secrets() {
        let mut config = RelayConfig::for_test("scb-main", "site-a");
        config.broker_password = "SENTINEL-PASSWORD-9f3a".into();
        config.shared_secret = "SENTINEL-SECRET-0123456789abcdefEXTRA".into();
        let debug = format!("{config:?}");
        let display = config.to_string();
        assert!(!debug.contains("SENTINEL-PASSWORD-9f3a"), "{debug}");
        assert!(!debug.contains("SENTINEL-SECRET"), "{debug}");
        assert!(!display.contains("SENTINEL-PASSWORD-9f3a"), "{display}");
        assert!(!display.contains("SENTINEL-SECRET"), "{display}");
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn advertise_accepts_ipv6_with_port() {
        assert!(check_advertise("http://[::1]:9099").is_ok());
        assert!(check_advertise("https://broker.example:443").is_ok());
        assert!(check_advertise("http://10.0.0.1:9099?x=1").is_err());
    }
}
