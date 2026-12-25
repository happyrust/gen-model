//! 实例级配置冲突登记簿（无全局状态）。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration};
use serde::Serialize;

use super::clock::{Clock, SystemClock};

pub const TTL_SECS: i64 = 15 * 60;
pub const FLAP_THRESHOLD: u32 = 3;
pub const FLAP_WINDOW_SECS: i64 = 8;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Conflict {
    pub kind: String,
    pub location: String,
    pub source: String,
    pub hosts: Vec<String>,
    #[serde(default)]
    pub dbnums: Vec<u32>,
    pub detail: String,
    pub first_seen: DateTime<chrono::Utc>,
    pub last_seen: DateTime<chrono::Utc>,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ConflictWarning {
    pub kind: String,
    pub location: String,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub dbnums: Vec<u32>,
}

#[derive(Clone)]
pub struct ConflictRegistry {
    map: Arc<Mutex<BTreeMap<String, Conflict>>>,
    clock: Arc<dyn Clock>,
}

impl ConflictRegistry {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self { map: Arc::new(Mutex::new(BTreeMap::new())), clock }
    }

    fn upsert(
        &self,
        key: String,
        kind: &str,
        location: &str,
        source: &str,
        hosts: &[&str],
        dbnums: &[u32],
        detail: String,
    ) -> u64 {
        let now = self.clock.now_utc();
        let mut map = self.map.lock().unwrap_or_else(|p| p.into_inner());
        let entry = map.entry(key).or_insert_with(|| Conflict {
            kind: kind.to_string(),
            location: location.to_string(),
            source: source.to_string(),
            hosts: Vec::new(),
            dbnums: Vec::new(),
            detail: String::new(),
            first_seen: now,
            last_seen: now,
            count: 0,
        });
        if !dbnums.is_empty() {
            entry.dbnums = dbnums.to_vec();
        }
        for host in hosts {
            if !host.is_empty() && !entry.hosts.iter().any(|h| h == host) {
                entry.hosts.push((*host).to_string());
            }
        }
        entry.source = source.to_string();
        entry.detail = detail;
        entry.last_seen = now;
        entry.count += 1;
        entry.count
    }

    pub fn record_duplicate_location(&self, location: &str, mine: &str, other: &str, source: &str) {
        let count = self.upsert(
            format!("duplicate_location:{}", location.to_ascii_lowercase()),
            "duplicate_location",
            location,
            source,
            &[mine, other],
            &[],
            format!("location「{location}」同时被 {mine} 与 {other} 使用（{source}）"),
        );
        if count == 1 {
            log::warn!(
                "[relay-conflict] location「{location}」被两个实例使用：{mine} 与 {other}（{source}）——两边的 MQTT client id 相同会互相挤掉连接，清单主题也会互相覆盖；改掉其中一个的 location"
            );
        }
    }

    pub fn record_mqtt_flapping(&self, role: &str, location: &str, flaps: u32, summary: &str) {
        let count = self.upsert(
            format!("mqtt_flapping:{role}:{location}"),
            "mqtt_flapping",
            location,
            role,
            &[],
            &[],
            format!(
                "{role} 连接连上几秒内被断开，已连续 {flaps} 次：{summary}。多半是另一台机器用了同一个 location（MQTT client id 相同，broker 互踢）"
            ),
        );
        if count == 1 {
            log::warn!(
                "[relay-conflict] MQTT {role} 连接反复「连上即掉」（{flaps} 次：{summary}）——若 broker 正常，多半是别处有同 location 的实例在抢 client id"
            );
        }
    }

    pub fn record_foreign_edit(
        &self,
        dbnum: Option<u32>,
        file_name: &str,
        owner_location: &str,
        local: u32,
        watermark: u32,
        reverted_to: u32,
    ) {
        let dbnums: Vec<u32> = dbnum.into_iter().collect();
        let count = self.upsert(
            format!("foreign_edit:{file_name}"),
            "foreign_edit",
            owner_location,
            file_name,
            &[],
            &dbnums,
            format!(
                "本站改了别家的库 {file_name}（dbnum={}，属于 {owner_location}）：本地 sesno={local} 高于收到的水位 {watermark}，已用源站 sesno={reverted_to} 覆盖，本地改动在同目录 .bak.s{local}。别家的库在本站是只读副本，要改请到源站改",
                dbnum.map_or("?".to_string(), |d| d.to_string())
            ),
        );
        if count == 1 {
            log::warn!(
                "[relay-conflict] {file_name} 在本站被改过（sesno {local} > 水位 {watermark}），属于 {owner_location} 的库只能在源站改；已覆盖回 sesno={reverted_to}，旧文件在 .bak.s{local}"
            );
        }
    }

    pub fn record_dbnums_overlap(&self, location: &str, dbnums: &[u32]) {
        if dbnums.is_empty() {
            return;
        }
        let mut sorted = dbnums.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let list = sorted.iter().map(|db| db.to_string()).collect::<Vec<_>>().join(", ");
        let count = self.upsert(
            format!("dbnums_overlap:{}", location.to_ascii_lowercase()),
            "dbnums_overlap",
            location,
            "manifest",
            &[],
            &sorted,
            format!("location「{location}」的自有库与本站重叠: {list}"),
        );
        if count == 1 {
            log::warn!("[relay-conflict] location「{location}」与本站库号重叠: {list}");
        }
    }

    pub fn active(&self) -> Vec<Conflict> {
        let now = self.clock.now_utc();
        let mut map = self.map.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, c| now - c.last_seen < Duration::seconds(TTL_SECS));
        map.values().cloned().collect()
    }

    pub fn as_warnings(&self) -> Vec<ConflictWarning> {
        self.active()
            .into_iter()
            .map(|conflict| ConflictWarning {
                kind: conflict.kind,
                location: conflict.location,
                dbnums: conflict.dbnums,
            })
            .collect()
    }

    pub fn clear(&self) {
        self.map.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }

    /// 只有冲突中的另一台站点以新名称上报，才解除它与本站的重名。
    pub fn peer_renamed(&self, mine: &str, other: &str) {
        let mut map = self.map.lock().unwrap_or_else(|p| p.into_inner());
        let key = format!("duplicate_location:{}", mine.to_ascii_lowercase());
        if let Some(entry) = map.get_mut(&key) {
            entry.hosts.retain(|host| !host.trim_end_matches('/').eq_ignore_ascii_case(other.trim_end_matches('/')));
            if entry.hosts.len() < 2 {
                map.remove(&key);
            }
        }
    }

    pub fn clear_duplicate_location(&self, location: &str) {
        self.map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&format!("duplicate_location:{}", location.to_ascii_lowercase()));
    }

    pub fn clear_dbnums_overlap(&self, location: &str) {
        self.map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&format!("dbnums_overlap:{}", location.to_ascii_lowercase()));
    }
}

impl Default for ConflictRegistry {
    fn default() -> Self { Self::new(Arc::new(SystemClock)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;

    #[test]
    fn duplicate_location_and_ttl_use_injected_clock() {
        let start = DateTime::<chrono::Utc>::from_timestamp(10_000, 0).unwrap();
        let clock = Arc::new(ManualClock::new(start));
        let reg = ConflictRegistry::new(clock.clone());
        reg.record_duplicate_location("site-a", "http://a:1/x", "http://b:2/x", "manifest_on_own_topic");
        reg.record_duplicate_location("site-a", "http://a:1/x", "http://b:2/x", "peer_host_flip");
        let list = reg.active();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].hosts, vec!["http://a:1/x", "http://b:2/x"]);
        assert_eq!(list[0].count, 2);
        assert_eq!(list[0].source, "peer_host_flip");
        clock.set(start + Duration::seconds(TTL_SECS + 1));
        assert!(reg.active().is_empty());
    }

    #[test]
    fn resolved_conflict_drops_without_waiting_for_ttl() {
        let reg = ConflictRegistry::default();
        reg.record_duplicate_location("loc", "http://a/x", "http://b/x", "manifest_on_own_topic");
        reg.record_dbnums_overlap("loc", &[6003, 6002]);
        assert_eq!(reg.as_warnings().len(), 2);
        reg.clear_duplicate_location("loc");
        assert_eq!(reg.as_warnings().len(), 1);
        assert_eq!(reg.as_warnings()[0].dbnums, vec![6002, 6003]);
        reg.clear_dbnums_overlap("loc");
        assert!(reg.as_warnings().is_empty());
    }

    #[test]
    fn flapping_keyed_by_role_and_location() {
        let reg = ConflictRegistry::default();
        reg.record_mqtt_flapping("publisher", "loc", 3, "drop");
        reg.record_mqtt_flapping("publisher", "loc", 4, "drop");
        reg.record_mqtt_flapping("subscriber", "loc", 3, "x");
        assert_eq!(reg.active().len(), 2);
        assert_eq!(reg.active().iter().find(|c| c.source == "publisher").unwrap().count, 2);
    }
}
