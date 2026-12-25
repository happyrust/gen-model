//! MQTT 传输总线与归档下载双适配器（生产 Rumqttc/HTTP + 测试 InMemoryBroker/LocalDirTransfer）。

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rumqttc::{AsyncClient, Event, EventLoop, MqttOptions, Packet, QoS};
use serde::Serialize;
use tokio::sync::mpsc;

use super::cba::{CloneOptions, CloneProgress, InputArchive, execute_clone};
use super::config::MqttIdentity;
use super::health::{ConnReporter, SubReporter};
use super::protocol::manifest_filter;

pub const KEEP_ALIVE_SECS: u64 = 30;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub(crate) struct MqttInstance {
    pub client: AsyncClient,
    pub el: EventLoop,
}

pub(crate) fn new_mqtt_inst_for(identity: &MqttIdentity, role: &str, clean_session: bool) -> MqttInstance {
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
    let refused = |code: u8| {
        let message = match code {
            4 | 5 => format!("口令错（CONNACK {code}）"),
            _ => format!("broker 拒绝连接（CONNACK {code}）"),
        };
        BrokerProbeResult {
            reachable: false,
            auth,
            connack: Some(code),
            subscribe_ok: None,
            message,
            latency_ms: started.elapsed().as_millis() as u64,
        }
    };
    let connack = match connect {
        Ok(Ok(0)) => 0,
        Ok(Ok(code)) => {
            let _ = client.disconnect().await;
            return refused(code);
        }
        Ok(Err(rumqttc::ConnectionError::ConnectionRefused(code))) => {
            let _ = client.disconnect().await;
            return refused(code as u8);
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

#[derive(Debug, Clone)]
pub struct MqttMessage {
    pub topic: String,
    pub payload: Vec<u8>,
}

pub trait MqttPublishPort: Send + Sync {
    fn publish(&self, topic: String, retain: bool, bytes: Vec<u8>) -> BoxFuture<'_, anyhow::Result<()>>;
}

pub trait MqttSubStream: Send {
    fn next_message<'a>(
        &'a mut self,
        stop_rx: &'a mut tokio::sync::watch::Receiver<bool>,
    ) -> BoxFuture<'a, Option<Result<MqttMessage, String>>>;
}

pub trait MqttBus: Send + Sync {
    fn open_publisher(
        &self,
        identity: &MqttIdentity,
        clean_session: bool,
        reporter: Option<ConnReporter>,
    ) -> Box<dyn MqttPublishPort>;

    fn open_subscriber(
        &self,
        identity: &MqttIdentity,
        topics: Vec<(String, bool)>,
        clean_session: bool,
        conn_reporter: Option<ConnReporter>,
        sub_reporter: Option<SubReporter>,
    ) -> BoxFuture<'static, Result<Box<dyn MqttSubStream>, String>>;

    fn probe_broker<'a>(
        &'a self,
        host: &'a str,
        port: u16,
        username: &'a str,
        password: &'a str,
        group_id: Option<&'a str>,
    ) -> BoxFuture<'a, BrokerProbeResult>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct RumqttcBus;

struct RumqttcPublisher {
    queue: mpsc::Sender<PublishRequest>,
    event_loop: tokio::task::JoinHandle<()>,
}

type PublishReceipt = tokio::sync::oneshot::Sender<anyhow::Result<()>>;
struct PublishRequest {
    topic: String,
    retain: bool,
    bytes: Vec<u8>,
    receipt: PublishReceipt,
}

impl MqttPublishPort for RumqttcPublisher {
    fn publish(&self, topic: String, retain: bool, bytes: Vec<u8>) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async move {
            let (receipt, response) = tokio::sync::oneshot::channel();
            self.queue
                .send(PublishRequest {
                    topic,
                    retain,
                    bytes,
                    receipt,
                })
                .await
                .map_err(|_| anyhow::anyhow!("发布连接已停止"))?;
            tokio::time::timeout(Duration::from_secs(20), response)
                .await
                .map_err(|_| anyhow::anyhow!("等待 MQTT PUBCOMP 超时"))?
                .map_err(|_| anyhow::anyhow!("发布未确认"))?
        })
    }
}

impl Drop for RumqttcPublisher {
    fn drop(&mut self) {
        self.event_loop.abort();
    }
}

struct RumqttcSubStream {
    el: EventLoop,
    _client: AsyncClient,
    conn_reporter: Option<ConnReporter>,
    sub_reporter: Option<SubReporter>,
}

impl MqttSubStream for RumqttcSubStream {
    fn next_message<'a>(
        &'a mut self,
        stop_rx: &'a mut tokio::sync::watch::Receiver<bool>,
    ) -> BoxFuture<'a, Option<Result<MqttMessage, String>>> {
        Box::pin(async move {
            loop {
                let ev = tokio::select! {
                    ev = self.el.poll() => ev,
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            return None;
                        }
                        continue;
                    }
                };
                match ev {
                    Ok(Event::Incoming(Packet::ConnAck(_))) => {
                        if let Some(reporter) = &self.conn_reporter {
                            reporter.connack();
                        }
                    }
                    Ok(Event::Incoming(Packet::Publish(message))) => {
                        if let Some(reporter) = &self.sub_reporter {
                            reporter.message_received();
                        }
                        return Some(Ok(MqttMessage {
                            topic: message.topic,
                            payload: message.payload.to_vec(),
                        }));
                    }
                    Ok(Event::Incoming(Packet::SubAck(ack))) => {
                        if ack
                            .return_codes
                            .iter()
                            .any(|code| matches!(code, rumqttc::SubscribeReasonCode::Failure))
                            && let Some(reporter) = &self.conn_reporter
                        {
                            reporter.suback_rejected();
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        if let Some(reporter) = &self.conn_reporter {
                            reporter.error(&format!("{error}"));
                        }
                        return Some(Err(format!("{error}")));
                    }
                }
            }
        })
    }
}

impl MqttBus for RumqttcBus {
    fn open_publisher(
        &self,
        identity: &MqttIdentity,
        clean_session: bool,
        reporter: Option<ConnReporter>,
    ) -> Box<dyn MqttPublishPort> {
        let mut mqtt = new_mqtt_inst_for(identity, "pub", clean_session);
        let identity_owned = identity.clone();
        let (queue, mut messages) = mpsc::channel::<PublishRequest>(32);
        let event_loop = tokio::spawn(async move {
            // 每个发布连接串行握手。重发时只接收当前报文的 PUBCOMP。
            let mut pending: Option<(Option<u16>, PublishReceipt)> = None;
            loop {
                // 连接握手期间取消 poll 会丢掉尚未收到 CONNACK 的 TCP 连接。
                let event = {
                    let poll = mqtt.el.poll();
                    tokio::pin!(poll);
                    loop {
                        tokio::select! {
                            request = messages.recv(), if pending.is_none() => {
                                let Some(request) = request else { return };
                                if request.receipt.is_closed() {
                                    continue;
                                }
                                match mqtt.client.try_publish(
                                    request.topic, QoS::ExactlyOnce, request.retain, request.bytes,
                                ) {
                                    Ok(()) => pending = Some((None, request.receipt)),
                                    Err(_) => {
                                        let _ = request.receipt.send(Err(anyhow::anyhow!("发布队列不可用")));
                                    }
                                }
                            }
                            event = &mut poll => break Some(event),
                            _ = async {
                                if let Some((_, receipt)) = pending.as_mut() {
                                    receipt.closed().await;
                                }
                            }, if pending.is_some() => break None,
                        }
                    }
                };
                match event {
                    None => {
                        pending = None;
                        mqtt = new_mqtt_inst_for(&identity_owned, "pub", clean_session);
                    }
                    Some(Ok(Event::Incoming(Packet::ConnAck(_)))) => {
                        if let Some(r) = &reporter { r.connack(); }
                    }
                    Some(Ok(Event::Outgoing(rumqttc::Outgoing::Publish(id)))) => {
                        if let Some((slot, _)) = &mut pending {
                            slot.get_or_insert(id);
                        }
                    }
                    Some(Ok(Event::Incoming(Packet::PubComp(ack)))) => {
                        if pending.as_ref().is_some_and(|(id, _)| *id == Some(ack.pkid))
                            && let Some((_, receipt)) = pending.take()
                        {
                            let _ = receipt.send(Ok(()));
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(error)) => {
                        if let Some(r) = &reporter { r.error(&format!("{error}")); }
                        if let Some((_, receipt)) = pending.take() {
                            let _ = receipt.send(Err(anyhow::anyhow!("发布连接中断，尚未确认")));
                        }
                        mqtt = new_mqtt_inst_for(&identity_owned, "pub", clean_session);
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            }
        });
        Box::new(RumqttcPublisher { queue, event_loop })
    }

    fn open_subscriber(
        &self,
        identity: &MqttIdentity,
        topics: Vec<(String, bool)>,
        clean_session: bool,
        conn_reporter: Option<ConnReporter>,
        sub_reporter: Option<SubReporter>,
    ) -> BoxFuture<'static, Result<Box<dyn MqttSubStream>, String>> {
        let identity = identity.clone();
        Box::pin(async move {
            let mqtt = new_mqtt_inst_for(&identity, "sub", clean_session);
            for (topic, exact) in topics {
                let qos = if exact { QoS::ExactlyOnce } else { QoS::AtLeastOnce };
                if mqtt.client.subscribe(topic, qos).await.is_err()
                    && let Some(reporter) = &conn_reporter
                {
                    reporter.suback_rejected();
                }
            }
            Ok(Box::new(RumqttcSubStream {
                el: mqtt.el,
                _client: mqtt.client,
                conn_reporter,
                sub_reporter,
            }) as Box<dyn MqttSubStream>)
        })
    }

    fn probe_broker<'a>(
        &'a self,
        host: &'a str,
        port: u16,
        username: &'a str,
        password: &'a str,
        group_id: Option<&'a str>,
    ) -> BoxFuture<'a, BrokerProbeResult> {
        Box::pin(probe_broker(host, port, username, password, group_id))
    }
}

#[derive(Default)]
struct BrokerState {
    next_id: u64,
    retained: BTreeMap<String, Vec<u8>>,
    subscribers: Vec<InMemorySub>,
}

struct InMemorySub {
    id: u64,
    client_id: String,
    filters: Vec<String>,
    tx: mpsc::UnboundedSender<Result<MqttMessage, String>>,
}

#[derive(Clone, Default)]
pub struct InMemoryBroker {
    state: Arc<Mutex<BrokerState>>,
}

impl InMemoryBroker {
    pub fn new() -> Self { Self::default() }

    pub fn publish_retained(&self, topic: &str, payload: Vec<u8>) {
        self.dispatch(topic.to_string(), true, payload);
    }

    fn dispatch(&self, topic: String, retain: bool, payload: Vec<u8>) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if retain {
            guard.retained.insert(topic.clone(), payload.clone());
        }
        guard.subscribers.retain(|sub| {
            if !sub.filters.iter().any(|f| topic_matches(f, &topic)) {
                return true;
            }
            sub.tx
                .send(Ok(MqttMessage { topic: topic.clone(), payload: payload.clone() }))
                .is_ok()
        });
    }
}

fn topic_matches(filter: &str, topic: &str) -> bool {
    let mut f_parts = filter.split('/');
    let mut t_parts = topic.split('/');
    loop {
        match (f_parts.next(), t_parts.next()) {
            (Some("#"), _) => return true,
            (Some("+"), Some(_)) => continue,
            (Some(f), Some(t)) if f == t => continue,
            (None, None) => return true,
            _ => return false,
        }
    }
}

struct InMemoryPublisher {
    broker: InMemoryBroker,
}

impl MqttPublishPort for InMemoryPublisher {
    fn publish(&self, topic: String, retain: bool, bytes: Vec<u8>) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async move {
            self.broker.dispatch(topic, retain, bytes);
            Ok(())
        })
    }
}

struct InMemorySubStream {
    id: u64,
    broker: InMemoryBroker,
    rx: mpsc::UnboundedReceiver<Result<MqttMessage, String>>,
    conn_reporter: Option<ConnReporter>,
    sub_reporter: Option<SubReporter>,
}

impl Drop for InMemorySubStream {
    fn drop(&mut self) {
        let mut guard = self.broker.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.subscribers.retain(|s| s.id != self.id);
    }
}

impl MqttSubStream for InMemorySubStream {
    fn next_message<'a>(
        &'a mut self,
        stop_rx: &'a mut tokio::sync::watch::Receiver<bool>,
    ) -> BoxFuture<'a, Option<Result<MqttMessage, String>>> {
        Box::pin(async move {
            loop {
                tokio::select! {
                    msg = self.rx.recv() => match msg {
                        Some(Ok(message)) => {
                            if let Some(reporter) = &self.sub_reporter {
                                reporter.message_received();
                            }
                            return Some(Ok(message));
                        }
                        Some(Err(err)) => {
                            if let Some(reporter) = &self.conn_reporter {
                                reporter.error(&err);
                            }
                            return Some(Err(err));
                        }
                        None => return Some(Err("in-memory broker closed subscription".into())),
                    },
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            return None;
                        }
                    }
                }
            }
        })
    }
}

impl MqttBus for InMemoryBroker {
    fn open_publisher(
        &self,
        _identity: &MqttIdentity,
        _clean_session: bool,
        reporter: Option<ConnReporter>,
    ) -> Box<dyn MqttPublishPort> {
        if let Some(reporter) = reporter {
            reporter.connack();
        }
        Box::new(InMemoryPublisher { broker: self.clone() })
    }

    fn open_subscriber(
        &self,
        identity: &MqttIdentity,
        topics: Vec<(String, bool)>,
        _clean_session: bool,
        conn_reporter: Option<ConnReporter>,
        sub_reporter: Option<SubReporter>,
    ) -> BoxFuture<'static, Result<Box<dyn MqttSubStream>, String>> {
        let broker = self.clone();
        let client_id = identity.client_id("sub");
        let filters: Vec<String> = topics.into_iter().map(|(t, _)| t).collect();
        Box::pin(async move {
            let (tx, rx) = mpsc::unbounded_channel();
            let id = {
                let mut guard = broker.state.lock().unwrap_or_else(|p| p.into_inner());
                let old_subs: Vec<_> = guard
                    .subscribers
                    .iter()
                    .filter(|s| s.client_id == client_id)
                    .map(|s| s.tx.clone())
                    .collect();
                guard.subscribers.retain(|s| s.client_id != client_id);
                for old_tx in old_subs {
                    let _ = old_tx.send(Err("duplicate client_id kicked".into()));
                }
                guard.next_id += 1;
                let id = guard.next_id;
                for (topic, payload) in &guard.retained {
                    if filters.iter().any(|f| topic_matches(f, topic)) {
                        let _ = tx.send(Ok(MqttMessage { topic: topic.clone(), payload: payload.clone() }));
                    }
                }
                guard.subscribers.push(InMemorySub { id, client_id, filters, tx });
                id
            };
            if let Some(reporter) = &conn_reporter {
                reporter.connack();
            }
            Ok(Box::new(InMemorySubStream { id, broker, rx, conn_reporter, sub_reporter }) as Box<dyn MqttSubStream>)
        })
    }

    fn probe_broker<'a>(
        &'a self,
        _host: &'a str,
        _port: u16,
        username: &'a str,
        _password: &'a str,
        group_id: Option<&'a str>,
    ) -> BoxFuture<'a, BrokerProbeResult> {
        let auth = if username.is_empty() { "anonymous" } else { "password" };
        let sub_ok = group_id.map(|_| true);
        Box::pin(async move {
            BrokerProbeResult {
                reachable: true,
                auth,
                connack: Some(0),
                subscribe_ok: sub_ok,
                message: "已连接".into(),
                latency_ms: 1,
            }
        })
    }
}

pub trait ArchiveTransfer: Send + Sync {
    fn download_to_file<'a>(
        &'a self,
        url: &'a str,
        seed: Option<&'a Path>,
        incoming: &'a Path,
        progress: Arc<dyn Fn(u64, Option<u64>) + Send + Sync>,
    ) -> BoxFuture<'a, anyhow::Result<()>>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct HttpCbaTransfer;

impl ArchiveTransfer for HttpCbaTransfer {
    fn download_to_file<'a>(
        &'a self,
        url: &'a str,
        seed: Option<&'a Path>,
        incoming: &'a Path,
        progress: Arc<dyn Fn(u64, Option<u64>) + Send + Sync>,
    ) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            let mut opts = CloneOptions::new_remote(url, incoming)?;
            opts.seed_output = false;
            opts.force_create = true;
            opts.verify_output = true;
            if let Some(seed) = seed
                && seed.is_file()
            {
                opts.seed_files.push(seed.to_path_buf());
            }
            if let InputArchive::Remote(input) = &mut opts.input_archive {
                input.retries = 1;
                input.retry_delay = Duration::from_secs(2);
                input.receive_timeout = Some(Duration::from_secs(300));
            }
            opts.progress = CloneProgress::with_callback(progress);
            execute_clone(opts).await.map(|_| ())
        })
    }
}

#[derive(Clone, Default)]
pub struct LocalDirTransfer {
    inner: Arc<Mutex<LocalDirTransferState>>,
}

#[derive(Default)]
struct LocalDirTransferState {
    routes: HashMap<String, PathBuf>,
    fail_counts: HashMap<String, usize>,
}

impl LocalDirTransfer {
    pub fn new() -> Self { Self::default() }

    pub fn register_site(&self, archives_url: &str, archives_dir: PathBuf) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.routes.insert(archives_url.trim_end_matches('/').to_string(), archives_dir);
    }

    /// 让所有匹配 `name_substr` 的下一次 N 次传输失败，用于测试退避与死信。
    pub fn fail_next(&self, name_substr: &str, times: usize) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.fail_counts.insert(name_substr.to_string(), times);
    }
}

impl ArchiveTransfer for LocalDirTransfer {
    fn download_to_file<'a>(
        &'a self,
        url: &'a str,
        seed: Option<&'a Path>,
        incoming: &'a Path,
        progress: Arc<dyn Fn(u64, Option<u64>) + Send + Sync>,
    ) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            let clean = url.split('?').next().unwrap_or(url);
            let archive_path = {
                let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                for (key, remaining) in &mut guard.fail_counts {
                    if *remaining > 0 && clean.contains(key.as_str()) {
                        *remaining -= 1;
                        anyhow::bail!("simulated download error for {url}");
                    }
                }
                guard
                    .routes
                    .iter()
                    .find_map(|(prefix, dir)| {
                        let rel = clean.strip_prefix(prefix.as_str())?.trim_start_matches('/');
                        Some(dir.join(rel))
                    })
                    .ok_or_else(|| anyhow::anyhow!("未注册的站点 URL: {clean}"))?
            };
            let mut opts = CloneOptions::new_local(&archive_path, incoming);
            opts.seed_output = false;
            opts.force_create = true;
            opts.verify_output = true;
            if let Some(seed) = seed
                && seed.is_file()
            {
                opts.seed_files.push(seed.to_path_buf());
            }
            opts.progress = CloneProgress::with_callback(progress);
            execute_clone(opts).await.map(|_| ())
        })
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

    #[test]
    fn mqtt_topic_wildcard_matching() {
        assert!(topic_matches("Sync/E3d/g", "Sync/E3d/g"));
        assert!(!topic_matches("Sync/E3d/g", "Sync/E3d/h"));
        assert!(topic_matches("Sync/E3d/g/manifest/+", "Sync/E3d/g/manifest/site-a"));
        assert!(!topic_matches("Sync/E3d/g/manifest/+", "Sync/E3d/g/manifest/a/b"));
        assert!(topic_matches("Sync/E3d/g/#", "Sync/E3d/g/manifest/a/b"));
    }
}

#[cfg(test)]
mod delivery_receipt_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    async fn packet(tcp: &mut TcpStream) -> (u8, Vec<u8>) {
        let head = tcp.read_u8().await.unwrap();
        let mut length = 0;
        for shift in [0, 7, 14, 21] {
            let byte = tcp.read_u8().await.unwrap();
            length |= ((byte & 127) as usize) << shift;
            if byte < 128 {
                break;
            }
        }
        assert!(length < 1024);
        let mut body = vec![0; length];
        tcp.read_exact(&mut body).await.unwrap();
        (head, body)
    }

    #[tokio::test]
    async fn publishing_while_waiting_for_connack_keeps_the_original_connection() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let mut identity = MqttIdentity::from_config(&crate::RelayConfig::for_test("test", "sender"));
        identity.host = listener.local_addr().unwrap().ip().to_string();
        identity.port = listener.local_addr().unwrap().port();
        let publisher = RumqttcBus.open_publisher(&identity, true, None);
        tokio::time::timeout(Duration::from_secs(6), async {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert_eq!(packet(&mut socket).await.0, 16);
            let publish = publisher.publish("normal".into(), true, vec![42]);
            tokio::pin!(publish);
            assert!(tokio::time::timeout(Duration::from_millis(650), &mut publish).await.is_err());
            socket.write_all(&[32, 2, 0, 0]).await.unwrap();
            let (kind, bytes) = packet(&mut socket).await;
            assert_eq!(kind >> 4, 3);
            let offset = u16::from_be_bytes([bytes[0], bytes[1]]) as usize + 2;
            let (hi, lo) = (bytes[offset], bytes[offset + 1]);
            socket.write_all(&[80, 2, hi, lo]).await.unwrap();
            assert_eq!(packet(&mut socket).await, (98, vec![hi, lo]));
            socket.write_all(&[112, 2, hi, lo]).await.unwrap();
            publish.await.unwrap();
        }).await.expect("等待 CONNACK 时入队不能打断握手");
    }

    #[tokio::test]
    async fn delivery_waits_for_pubcomp_and_rejects_disconnected_attempt() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let mut identity = MqttIdentity::from_config(&crate::RelayConfig::for_test("test", "sender"));
        identity.host = listener.local_addr().unwrap().ip().to_string();
        identity.port = listener.local_addr().unwrap().port();
        let publisher = RumqttcBus.open_publisher(&identity, true, None);
        for disconnect in [true, false] {
            let send = publisher.publish("normal".to_string(), true, vec![42]);
            tokio::pin!(send);
            let op = async {
                let (mut conn, _) = listener.accept().await.unwrap();
                assert_eq!(packet(&mut conn).await.0, 16);
                conn.write_all(&[32, 2, 0, 0]).await.unwrap();
                let (kind, body) = packet(&mut conn).await;
                assert_eq!(kind >> 4, 3);
                let index = u16::from_be_bytes([body[0], body[1]]) as usize + 2;
                let (hi, lo) = (body[index], body[index + 1]);
                conn.write_all(&[80, 2, hi, lo]).await.unwrap();
                assert_eq!(packet(&mut conn).await, (98, vec![hi, lo]));
                (conn, hi, lo)
            };
            let (mut conn, hi, lo) = tokio::select! {
                r=&mut send=>panic!("发布在确认前结束 {r:?}"),
                r=tokio::time::timeout(Duration::from_secs(6),op)=>r.unwrap(),
            };
            assert!(
                tokio::time::timeout(Duration::from_millis(70), &mut send)
                    .await
                    .is_err()
            );
            if disconnect {
                drop(conn);
            } else {
                conn.write_all(&[112, 2, hi, lo]).await.unwrap();
            }
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(4), send)
                    .await
                    .unwrap()
                    .is_err(),
                disconnect
            );
        }
    }
}
