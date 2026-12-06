//! MQTT 传输连接与 broker 连通性探测（封装 rumqttc 细节）。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rumqttc::{AsyncClient, Event, EventLoop, MqttOptions, Packet, QoS};
use serde::Serialize;

use super::config::MqttIdentity;
use super::protocol::manifest_filter;

pub const KEEP_ALIVE_SECS: u64 = 30;

pub struct MqttInstance {
    pub client: AsyncClient,
    pub el: EventLoop,
}

pub fn new_mqtt_inst_for(identity: &MqttIdentity, role: &str, clean_session: bool) -> MqttInstance {
    let mut mqttoptions = MqttOptions::new(identity.client_id(role), identity.host.as_str(), identity.port);
    mqttoptions.set_clean_session(clean_session);
    mqttoptions.set_keep_alive(Duration::from_secs(KEEP_ALIVE_SECS));
    if !identity.username.is_empty() {
        mqttoptions.set_credentials(identity.username.as_str(), identity.password.as_str());
    }
    let (client, el) = AsyncClient::new(mqttoptions, 5000);
    MqttInstance { client, el }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrokerProbeResult {
    pub reachable: bool,
    pub auth: &'static str,
    pub connack: Option<u8>,
    pub subscribe_ok: Option<bool>,
    pub message: String,
    pub latency_ms: u64,
}

pub fn probe_client_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    format!("probe-{}-{unix_ms}-{seq}", std::process::id())
}

pub async fn probe_broker(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    group_id: Option<&str>,
) -> BrokerProbeResult {
    let started = Instant::now();
    let auth = if username.is_empty() { "anonymous" } else { "password" };
    let client_id = probe_client_id();
    let mut options = MqttOptions::new(client_id, host, port);
    options.set_keep_alive(Duration::from_secs(30));
    options.set_clean_session(true);
    if !username.is_empty() {
        options.set_credentials(username, password);
    }
    let (client, mut event_loop) = AsyncClient::new(options, 8);
    let connect = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match event_loop.poll().await {
                Ok(Event::Incoming(Packet::ConnAck(ack))) => return Ok(ack.code as u8),
                Ok(_) => continue,
                Err(error) => return Err(error),
            }
        }
    })
    .await;
    let connack = match connect {
        Ok(Ok(0)) => 0,
        Ok(Ok(code)) => {
            let _ = client.disconnect().await;
            let message = match code {
                4 | 5 => format!("口令错（CONNACK {code}）"),
                _ => format!("broker 拒绝连接（CONNACK {code}）"),
            };
            return BrokerProbeResult {
                reachable: false,
                auth,
                connack: Some(code),
                subscribe_ok: None,
                message,
                latency_ms: started.elapsed().as_millis() as u64,
            };
        }
        Ok(Err(rumqttc::ConnectionError::ConnectionRefused(code))) => {
            let code = code as u8;
            let _ = client.disconnect().await;
            let message = match code {
                4 | 5 => format!("口令错（CONNACK {code}）"),
                _ => format!("broker 拒绝连接（CONNACK {code}）"),
            };
            return BrokerProbeResult {
                reachable: false,
                auth,
                connack: Some(code),
                subscribe_ok: None,
                message,
                latency_ms: started.elapsed().as_millis() as u64,
            };
        }
        Ok(Err(error)) => {
            let _ = client.disconnect().await;
            return BrokerProbeResult {
                reachable: false,
                auth,
                connack: None,
                subscribe_ok: None,
                message: format!("连不上：{error}"),
                latency_ms: started.elapsed().as_millis() as u64,
            };
        }
        Err(_) => {
            let _ = client.disconnect().await;
            return BrokerProbeResult {
                reachable: false,
                auth,
                connack: None,
                subscribe_ok: None,
                message: "连不上：5 秒内没有 CONNACK".into(),
                latency_ms: started.elapsed().as_millis() as u64,
            };
        }
    };
    let Some(group_id) = group_id else {
        let _ = client.disconnect().await;
        return BrokerProbeResult {
            reachable: true,
            auth,
            connack: Some(connack),
            subscribe_ok: None,
            message: "已连接".into(),
            latency_ms: started.elapsed().as_millis() as u64,
        };
    };
    let filter = manifest_filter(group_id);
    if let Err(error) = client.subscribe(&filter, QoS::AtLeastOnce).await {
        let _ = client.disconnect().await;
        return BrokerProbeResult {
            reachable: true,
            auth,
            connack: Some(0),
            subscribe_ok: Some(false),
            message: format!("订阅被拒：{error}"),
            latency_ms: started.elapsed().as_millis() as u64,
        };
    }
    let sub = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match event_loop.poll().await {
                Ok(Event::Incoming(Packet::SubAck(ack))) => {
                    let ok = ack
                        .return_codes
                        .iter()
                        .all(|code| matches!(code, rumqttc::SubscribeReasonCode::Success(_)));
                    return Ok(ok);
                }
                Ok(_) => continue,
                Err(error) => return Err(error.to_string()),
            }
        }
    })
    .await;
    let _ = client.disconnect().await;
    match sub {
        Ok(Ok(true)) => BrokerProbeResult {
            reachable: true,
            auth,
            connack: Some(0),
            subscribe_ok: Some(true),
            message: "已连接".into(),
            latency_ms: started.elapsed().as_millis() as u64,
        },
        Ok(Ok(false)) => BrokerProbeResult {
            reachable: true,
            auth,
            connack: Some(0),
            subscribe_ok: Some(false),
            message: "订阅被拒".into(),
            latency_ms: started.elapsed().as_millis() as u64,
        },
        _ => BrokerProbeResult {
            reachable: true,
            auth,
            connack: Some(0),
            subscribe_ok: Some(false),
            message: "订阅被拒：没有收到 SUBACK".into(),
            latency_ms: started.elapsed().as_millis() as u64,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_uses_identity() {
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
        assert!(options.credentials().is_none());

        let with_creds = MqttIdentity { username: "relay".into(), password: "s3cret".into(), ..identity };
        let inst = new_mqtt_inst_for(&with_creds, "pub", false);
        let options = inst.el.mqtt_options.clone();
        assert_eq!(options.client_id(), "collab:scb-main:site-x:pub");
        assert!(!options.clean_session());
        let (username, password) = options.credentials().unwrap();
        assert_eq!((username.as_str(), password.as_str()), ("relay", "s3cret"));
    }

    #[test]
    fn probe_client_ids_differ_and_stay_short_ascii() {
        let first = probe_client_id();
        let second = probe_client_id();
        assert_ne!(first, second);
        for id in [&first, &second] {
            assert!(id.starts_with("probe-"), "{id}");
            assert!(id.len() < 64, "{id}");
            assert!(id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-'), "{id}");
            assert_eq!(id.matches('-').count(), 3, "{id}");
        }
    }
}
