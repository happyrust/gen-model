//! `Sync/E3d/<group_id>` 主题的线格式与 MQTT 连接（规范 8.2）。
//!
//! 线格式在加固分支上加了 `group_id`，`timestamp` 是 RFC 3339 字符串。旧发送端没有
//! `group_id` / `file_sesnos` / `file_urls` / `sig` 时，反序列化得到空值。
//!
//! 连接参数与消息里的来源字段由调用方从 [`super::context::MqttIdentity`] 与激活时的
//! [`super::config::RelayConfig`] 传入。

use rumqttc::{AsyncClient, EventLoop, MqttOptions};
use serde::{Deserialize, Serialize};
use std::time::Duration;

use super::context::MqttIdentity;

// 更新e3d文件的消息
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SyncE3dFileMsg {
    // 后续还需要加入唯一id，如果开启数据同步？ CDC
    // 这个字段用于存储文件名
    pub file_names: Vec<String>,

    // 还需要加入checkhash, 用于校验文件是否正确
    // 这个字段用于存储文件的hash值，用于校验文件是否正确
    pub file_hashes: Vec<String>,

    // 这个字段用于存储文件服务器的域名或者IP地址
    pub file_server_host: String,

    // bj, sjz, zz
    // 这个字段用于存储文件的地理位置信息
    pub location: String,

    /// 本组标识。旧发送端没有此字段 → 空串；空串按组不匹配拒收。
    #[serde(default)]
    pub group_id: String,

    /// 发送时刻，RFC 3339 字符串（[`super::clock::now_rfc3339`]）。
    pub timestamp: String,

    /// 与 `file_names` 一一对应的 latest sesno；`0` 表示该文件未声明。
    ///
    /// 2026-09-15 新增（异地协同 SQLite-only 方案 P1）。线格式向后兼容：旧发送端没有此字段，
    /// 新接收端反序列化得到空 vec，收包端 sesno 校验降级为 `skipped`；旧接收端 serde_json
    /// 忽略未知字段。用 [`Self::declared_sesno`] 取值，不要直接按下标读。
    #[serde(default)]
    pub file_sesnos: Vec<u32>,

    /// 与 `file_names` 一一对应的 CBA 下载地址（2026-11-06 起，relay-hardening P0-2）：发布端按
    /// `<file_server_host>/<name>.s<sesno>.cba` 填版本化地址，接收端有就用它、没有（旧发送端）
    /// 才退回拼 `<file_server_host>/<name>.cba`。线格式向后兼容：旧接收端忽略未知字段。
    /// 用 [`Self::declared_url`] 取值，不要直接按下标读。
    #[serde(default)]
    pub file_urls: Vec<String>,

    /// HMAC-SHA256 签名（relay-hardening P1-4，`relay_shared_secret` 配了才有）：对去掉本字段后的
    /// 规范化 JSON 签。旧发送端没有此字段 → 空串；验签逻辑见 [`super::signing`]。
    #[serde(default)]
    pub sig: String,
}

// 对 SyncE3dFileMsg 类型进行 trait 实现
impl SyncE3dFileMsg {
    /// 构造一条广播消息。`file_server_host` 填本站 [`super::config::RelayConfig::archives_url`]，
    /// `location` / `group_id` 是本站的。`timestamp` 取 [`super::clock::now_rfc3339`]，`sig` 先留空。
    pub fn new(
        file_names: Vec<String>,
        file_hashes: Vec<String>,
        file_server_host: String,
        location: String,
        group_id: String,
    ) -> Self {
        Self {
            file_names,
            file_hashes,
            file_server_host,
            location,
            group_id,
            timestamp: super::clock::now_rfc3339(),
            // 发送端知道 sesno 时再填（见 file_sync::MqttFilePublisher::publish_source_files）
            file_sesnos: Vec::new(),
            file_urls: Vec::new(),
            sig: String::new(),
        }
    }

    /// 第 `index` 个文件的 CBA 下载地址：消息带了 `file_urls[i]`（新发送端，版本化地址）就用它，
    /// 否则按旧约定拼 `<file_server_host>/<file_name>.cba`。
    pub fn download_url(&self, index: usize) -> Option<String> {
        if let Some(url) = self.declared_url(index) {
            return Some(url.to_string());
        }
        let name = self.file_names.get(index)?;
        Some(format!(
            "{}/{name}.cba",
            self.file_server_host.trim_end_matches('/')
        ))
    }

    /// 第 `index` 个文件在消息里声明的下载地址；缺失或空串视为未声明。
    pub fn declared_url(&self, index: usize) -> Option<&str> {
        self.file_urls
            .get(index)
            .map(String::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())
    }

    /// 第 `index` 个文件在消息里声明的 latest sesno；字段缺失或为 0 视为未声明。
    pub fn declared_sesno(&self, index: usize) -> Option<u32> {
        self.file_sesnos
            .get(index)
            .copied()
            .filter(|sesno| *sesno > 0)
    }

    /// 第 `index` 个文件在消息里声明的源文件 Blake2b512（小写 hex）；缺失或空串视为未声明。
    pub fn declared_hash(&self, index: usize) -> Option<&str> {
        self.file_hashes
            .get(index)
            .map(String::as_str)
            .map(str::trim)
            .filter(|hash| !hash.is_empty())
    }
}

// 对从 SyncE3dFileMsg 类型到向量 Vec<u8> 的 Into trait 进行实现
impl Into<Vec<u8>> for SyncE3dFileMsg {
    // 定义转换函数
    fn into(self) -> Vec<u8> {
        // 将 self（代表 SyncE3dFileMsg 实例）序列化为 JSON，
        // 并转换为 Vec<u8> 类型，如遇到错误则直接 unwrap，触发 panic
        serde_json::to_vec(&self).unwrap()
    }
}

// 为`SyncE3dFileMsg`的`Vec<u8>`实现从`Vec<u8>`转换的功能。
impl From<Vec<u8>> for SyncE3dFileMsg {
    // 从`Vec<u8>`创建一个新的`SyncE3dFileMsg`实例的函数。
    fn from(v: Vec<u8>) -> Self {
        // 使用`serde_json::from_slice`函数来从`v`的切片中反序列化`SyncE3dFileMsg`实例。
        // `unwrap`调用则假定反序列化永远不会失败。如果反序列化失败，程序将会panic。
        serde_json::from_slice(v.as_slice()).unwrap()
    }
}

/// 两条中继连接的 MQTT keepalive（秒）。
pub const KEEP_ALIVE_SECS: u64 = 30;

// 定义 MqttInstance 结构体，包含两个公开成员：AsyncClient和EventLoop。
pub struct MqttInstance {
    pub client: AsyncClient,
    pub el: EventLoop,
}

/// 按 [`MqttIdentity`] 建一条 MQTT 连接。`role` 取 `pub` 或 `sub`，
/// client id 为 `collab:<group_id>:<location>:<role>`。
///
/// `clean_session = false`（发布端）时 broker 会替这个 client id 记着未完成的 QoS 2 事务；client 那边
/// 一旦被重建（同一进程里重新激活就会），下一次连上收到的 PUBREL 就成了「unsolicited ack」，
/// rumqttc 直接断开，重连之后又收到同一条，订阅从此再也起不来。订阅端因此用 clean session：
/// 它的补课靠的是 retain 消息 + 中继水位，不靠 broker 的会话存储。
pub fn new_mqtt_inst_for(identity: &MqttIdentity, role: &str, clean_session: bool) -> MqttInstance {
    // 创建新的MqttOptions，配置 MQTT连接选项。
    // 参数分别是客户端ID，MQTT服务器主机，MQTT服务器端口号。
    let mut mqttoptions =
        MqttOptions::new(identity.client_id(role), identity.host.as_str(), identity.port);

    mqttoptions.set_clean_session(clean_session);

    // keepalive 30 s：半开连接（NAT / VPN 把空闲 TCP 掐掉）最多半分钟就能被双方发现。
    // 前提是订阅端不再在事件循环里做 clone（收包只入收件箱），否则大库 clone 期间发不出 PINGREQ。
    mqttoptions.set_keep_alive(Duration::from_secs(KEEP_ALIVE_SECS));
    // rumqttc 0.24 的 `set_credentials`。用户名为空则匿名连接。
    if !identity.username.is_empty() {
        mqttoptions.set_credentials(identity.username.as_str(), identity.password.as_str());
    }
    // 使用默认 TCP 超时设置（无 TLS，保持简单协议）

    // 使用上述配置和5000毫秒的超时时间创建新的AsyncClient和EventLoop
    let (client, el) = AsyncClient::new(mqttoptions, 5000);

    // 返回新创建的MqttInstance
    MqttInstance { client, el }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_sets_group_id_and_rfc3339_timestamp() {
        let msg = SyncE3dFileMsg::new(
            vec!["scb6000_0001".into()],
            vec!["abc".into()],
            "http://10.0.0.9:4100/api/v1/collab/archives".into(),
            "site-x".into(),
            "scb-main".into(),
        );
        assert_eq!(msg.location, "site-x");
        assert_eq!(msg.group_id, "scb-main");
        assert_eq!(msg.file_server_host, "http://10.0.0.9:4100/api/v1/collab/archives");
        assert!(chrono::DateTime::parse_from_rfc3339(&msg.timestamp).is_ok(), "{}", msg.timestamp);
        assert!(msg.file_sesnos.is_empty());
        assert!(msg.file_urls.is_empty());
        assert!(msg.sig.is_empty());

        // 线格式：字段名；旧发送端没有 group_id / file_sesnos / file_urls / sig 也能读
        let value: serde_json::Value = serde_json::from_slice(&serde_json::to_vec(&msg).unwrap()).unwrap();
        for key in [
            "file_names",
            "file_hashes",
            "file_server_host",
            "location",
            "group_id",
            "timestamp",
            "file_sesnos",
            "file_urls",
            "sig",
        ] {
            assert!(value.get(key).is_some(), "missing {key}: {value}");
        }
        let legacy: SyncE3dFileMsg = serde_json::from_str(
            r#"{"file_names":["a"],"file_hashes":["h"],"file_server_host":"http://x/","location":"old","timestamp":"2026-09-16T00:00:00Z"}"#,
        )
        .unwrap();
        assert!(legacy.group_id.is_empty(), "旧发送端没有 group_id");
        assert_eq!(legacy.timestamp, "2026-09-16T00:00:00Z");
        assert_eq!(legacy.declared_sesno(0), None);
        assert_eq!(legacy.declared_hash(0), Some("h"));
        assert_eq!(legacy.declared_url(0), None);
        // 旧发送端：按 <file_server_host>/<name>.cba 拼，多余的斜杠去掉
        assert_eq!(legacy.download_url(0).as_deref(), Some("http://x/a.cba"));
        assert_eq!(legacy.download_url(1), None);

        // 新发送端：有版本化地址就用它
        let mut versioned = msg.clone();
        versioned.file_urls = vec!["http://10.0.0.9:4100/assets/archives/scb6000_0001.s33.cba".into()];
        assert_eq!(
            versioned.download_url(0).as_deref(),
            Some("http://10.0.0.9:4100/assets/archives/scb6000_0001.s33.cba")
        );
        versioned.file_urls = vec!["   ".into()];
        assert_eq!(versioned.declared_url(0), None, "空白地址视为未声明");
    }

    #[test]
    fn connection_uses_identity_not_process_snapshot() {
        let identity = MqttIdentity {
            host: "10.0.0.9".into(),
            port: 1884,
            location: "site-x".into(),
            group_id: "scb-main".into(),
            project_code: "SCB".into(),
            username: String::new(),
            password: String::new(),
        };
        let inst = new_mqtt_inst_for(&identity, "sub", true);
        let options = inst.el.mqtt_options.clone();
        assert_eq!(options.client_id(), "collab:scb-main:site-x:sub");
        assert_eq!(options.broker_address(), ("10.0.0.9".to_string(), 1884));
        assert!(options.clean_session());
        assert_eq!(options.keep_alive(), Duration::from_secs(KEEP_ALIVE_SECS));
        assert!(options.credentials().is_none(), "没配口令就是匿名连接");

        let with_creds = MqttIdentity {
            username: "relay".into(),
            password: "s3cret".into(),
            ..identity
        };
        let inst = new_mqtt_inst_for(&with_creds, "pub", false);
        let options = inst.el.mqtt_options.clone();
        assert_eq!(options.client_id(), "collab:scb-main:site-x:pub");
        assert!(!options.clean_session());
        let (username, password) = options.credentials().expect("配了口令就该带 CONNECT 凭据");
        assert_eq!((username.as_str(), password.as_str()), ("relay", "s3cret"));
    }
}
