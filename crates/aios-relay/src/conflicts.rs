//! 多地区部署里的「配置冲突」登记簿（relay-sim-regions R6，2026-11-07）。
//!
//! 两个实例配了同一个 `location` 时，线上的症状是：
//! - 两边的 MQTT client id 一样（`<location>-<project_code>-<role>`），broker 把先连的那个踢掉，两边**每秒互踢**，
//!   日志里只有一行行 `Connection closed by peer abruptly`，谁也不知道为什么；
//! - 两边往同一个 retained 主题 `Sync/E3d/manifest/<location>` 发清单，对端的 `relay_peers` 那一行被两份内容
//!   轮流覆盖，对端视图里这个地区的滞后 / 自有库一会儿一个样。
//!
//! 此前 `peers_view` 只在「收到的清单 location 等于本站」时报 `duplicate_location`，而 `handle_incoming` 对这种
//! 清单一进来就当自己的 retained 丢掉了，所以永远报不出来。现在三条线索都进这本登记簿：
//! 1. 本站主题上来了 `file_server_host` 与本站不同的清单（[`record_duplicate_location`]，来源 `manifest_on_own_topic`）；
//! 2. 同一个对端 location 的清单 `file_server_host` 翻转（来源 `peer_host_flip`）；
//! 3. 某条 MQTT 连接「连上没几秒就被断」连续 ≥ [`FLAP_THRESHOLD`] 次（[`record_mqtt_flapping`]，`health::ConnReporter` 调）。
//!
//! 登记簿在进程内（不落库），`last_seen` 超过 [`TTL_SECS`] 自动过期；`GET peers` 的 `warnings`、`runtime/status.conflicts`
//! 与 doctor `peers.conflicts` 都从这里读。

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::{Value, json};

/// 一条冲突多久没再被看到就不再报。
pub const TTL_SECS: i64 = 15 * 60;
/// 「连上即掉」连续多少次算 flapping。
pub const FLAP_THRESHOLD: u32 = 3;
/// ConnAck 之后多少秒内断开算一次「连上即掉」。
pub const FLAP_WINDOW_SECS: i64 = 8;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Conflict {
    /// `duplicate_location` | `mqtt_flapping`
    pub kind: String,
    /// 冲突涉及的 location（flapping 时是本站 location，可能为空）。
    pub location: String,
    /// 线索来源：`manifest_on_own_topic` / `peer_host_flip` / `publisher` / `subscriber`。
    pub source: String,
    /// 涉及的地址（去重，保持出现顺序）。
    pub hosts: Vec<String>,
    /// 库号重叠时的库号（升序、去重）。其它种类为空，`as_warnings` 就不带 `dbnums`。
    #[serde(default)]
    pub dbnums: Vec<u32>,
    pub detail: String,
    pub first_seen: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
    pub count: u64,
}

static REGISTRY: OnceLock<Mutex<BTreeMap<String, Conflict>>> = OnceLock::new();

fn registry() -> &'static Mutex<BTreeMap<String, Conflict>> {
    REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn upsert(
    key: String,
    kind: &str,
    location: &str,
    source: &str,
    hosts: &[&str],
    dbnums: &[u32],
    detail: String,
    now: DateTime<Utc>,
) -> u64 {
    let mut map = registry().lock().unwrap_or_else(|p| p.into_inner());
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
    entry.source = source.to_string(); // 最近一次线索的来源
    entry.detail = detail;
    entry.last_seen = now;
    entry.count += 1;
    entry.count
}

/// 两个实例共用一个 location：`mine` 是本站（或先前记录的）地址，`other` 是另一份清单里的地址。
pub fn record_duplicate_location(location: &str, mine: &str, other: &str, source: &str) {
    let now = Utc::now();
    let count = upsert(
        format!("duplicate_location:{location}"),
        "duplicate_location",
        location,
        source,
        &[mine, other],
        &[],
        format!("location「{location}」同时被 {mine} 与 {other} 使用（{source}）"),
        now,
    );
    if count == 1 {
        log::warn!(
            "[relay-conflict] location「{location}」被两个实例使用：{mine} 与 {other}（{source}）——两边的 MQTT client id 相同会互相挤掉连接，清单主题也会互相覆盖；改掉其中一个的 location"
        );
    }
}

/// 一条 MQTT 连接连上即掉、连续 `flaps` 次。
pub fn record_mqtt_flapping(role: &str, location: &str, flaps: u32, summary: &str) {
    let now = Utc::now();
    let count = upsert(
        format!("mqtt_flapping:{role}:{location}"),
        "mqtt_flapping",
        location,
        role,
        &[],
        &[],
        format!("{role} 连接连上几秒内被断开，已连续 {flaps} 次：{summary}。多半是另一台机器用了同一个 location（MQTT client id 相同，broker 互踢）"),
        now,
    );
    if count == 1 {
        log::warn!(
            "[relay-conflict] MQTT {role} 连接反复「连上即掉」（{flaps} 次：{summary}）——若 broker 正常，多半是别处有同 location 的实例在抢 client id"
        );
    }
}

/// 别家的库在本站被改过（本地 sesno 高于最近一次从源站收到的水位），已用源站版本覆盖（R8）。
pub fn record_foreign_edit(dbnum: Option<u32>, file_name: &str, owner_location: &str, local: u32, watermark: u32, reverted_to: u32) {
    let now = Utc::now();
    let dbnums: Vec<u32> = dbnum.into_iter().collect();
    let count = upsert(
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
        now,
    );
    if count == 1 {
        log::warn!(
            "[relay-conflict] {file_name} 在本站被改过（sesno {local} > 水位 {watermark}），属于 {owner_location} 的库只能在源站改；已覆盖回 sesno={reverted_to}，旧文件在 .bak.s{local}"
        );
    }
}

/// 对端清单的 `location_dbs` 与本站重叠。
pub fn record_dbnums_overlap(location: &str, dbnums: &[u32]) {
    if dbnums.is_empty() {
        return;
    }
    let mut sorted = dbnums.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let list = sorted.iter().map(|db| db.to_string()).collect::<Vec<_>>().join(", ");
    let now = Utc::now();
    let count = upsert(
        format!("dbnums_overlap:{location}"),
        "dbnums_overlap",
        location,
        "manifest",
        &[],
        &sorted,
        format!("location「{location}」的自有库与本站重叠: {list}"),
        now,
    );
    if count == 1 {
        log::warn!("[relay-conflict] location「{location}」与本站库号重叠: {list}");
    }
}

/// 还没过期的冲突。
pub fn active() -> Vec<Conflict> {
    let now = Utc::now();
    let mut map = registry().lock().unwrap_or_else(|p| p.into_inner());
    map.retain(|_, c| now - c.last_seen < Duration::seconds(TTL_SECS));
    map.values().cloned().collect()
}

/// 供 `GET peers` 的 `warnings[]` 与 status `conflicts` 用的形状：`{kind, location, dbnums?}`。
pub fn as_warnings() -> Vec<Value> {
    active()
        .into_iter()
        .map(|conflict| {
            let mut item = json!({
                "kind": conflict.kind,
                "location": conflict.location,
            });
            if !conflict.dbnums.is_empty() {
                item["dbnums"] = json!(conflict.dbnums);
            }
            item
        })
        .collect()
}

/// 测试、停止、重新激活时清空。登记簿只增不减，不在配置切换时清掉，警告会粘 15 分钟。
pub fn clear() {
    registry().lock().unwrap_or_else(|p| p.into_inner()).clear();
}

fn remove_key(key: &str) {
    registry().lock().unwrap_or_else(|p| p.into_inner()).remove(key);
}

/// 最新清单已经说明这个 location 不再重名。
pub fn clear_duplicate_location(location: &str) {
    remove_key(&format!("duplicate_location:{location}"));
}

/// 最新清单的自有库已经不再和本站重叠。
pub fn clear_dbnums_overlap(location: &str) {
    remove_key(&format!("dbnums_overlap:{location}"));
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    // 登记簿是进程级的：凡直接读写登记簿或调用 relay::start/stop (conflicts::clear) 的测试共用 test_lock()
    #[test]
    fn duplicate_location_is_recorded_once_per_location_with_both_hosts() {
        let _guard = test_lock();
        let loc = "unit-dup-location";
        record_duplicate_location(loc, "http://a:4121/x", "http://b:4123/x", "manifest_on_own_topic");
        record_duplicate_location(loc, "http://a:4121/x", "http://b:4123/x", "peer_host_flip");
        let list: Vec<Conflict> = active().into_iter().filter(|c| c.location == loc).collect();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].kind, "duplicate_location");
        assert_eq!(list[0].hosts, vec!["http://a:4121/x", "http://b:4123/x"]);
        assert_eq!(list[0].count, 2);
        let warning = as_warnings().into_iter().find(|w| w["location"] == loc).expect("warning for the location");
        assert_eq!(warning, json!({"kind": "duplicate_location", "location": loc}));
        assert_eq!(list[0].source, "peer_host_flip", "最近一次线索的来源留在登记簿上");
    }

    #[test]
    fn resolved_conflict_drops_without_waiting_for_ttl() {
        let _guard = test_lock();
        let loc = "unit-conflict-cleared";
        record_duplicate_location(loc, "http://a/x", "http://b/x", "manifest_on_own_topic");
        record_dbnums_overlap(loc, &[6003, 6002]);
        assert!(as_warnings().iter().any(|w| w["kind"] == "duplicate_location" && w["location"] == loc));
        assert!(as_warnings().iter().any(|w| w["kind"] == "dbnums_overlap" && w["location"] == loc));
        clear_duplicate_location(loc);
        assert!(as_warnings().iter().all(|w| w["location"] != loc || w["kind"] != "duplicate_location"));
        clear_dbnums_overlap(loc);
        assert!(as_warnings().iter().all(|w| w["location"] != loc));
    }

    #[test]
    fn dbnums_overlap_warning_lists_sorted_dbnums() {
        let _guard = test_lock();
        let loc = "unit-overlap-location";
        record_dbnums_overlap(loc, &[]);
        record_dbnums_overlap(loc, &[6001, 6000, 6001]);
        let warning = as_warnings().into_iter().find(|w| w["location"] == loc).expect("overlap warning");
        assert_eq!(
            warning,
            json!({"kind": "dbnums_overlap", "location": loc, "dbnums": [6000, 6001]})
        );
    }

    #[test]
    fn flapping_keyed_by_role_and_location() {
        let _guard = test_lock();
        let loc = "unit-flap-location";
        record_mqtt_flapping("publisher", loc, 3, "Connection closed by peer abruptly");
        record_mqtt_flapping("publisher", loc, 4, "Connection closed by peer abruptly");
        record_mqtt_flapping("subscriber", loc, 3, "x");
        let list: Vec<Conflict> = active().into_iter().filter(|c| c.location == loc).collect();
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|c| c.kind == "mqtt_flapping"));
        assert_eq!(list.iter().find(|c| c.source == "publisher").unwrap().count, 2);
    }
}
