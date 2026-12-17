//! 真实保存与人工触发并行。采样只作诊断，断言由回执、三水位和原用例结果决定。
use super::Service;
use crate::run_named;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::sync::watch;

#[test]
#[ignore = "需要隔离工程与三库真实会话夹具，串行运行"]
fn continuous_updates_during_multi_db_saves() {
    run_named("ams8000-stress-multi-db-concurrent-burst.json", true);
}

#[test]
#[ignore = "需要隔离工程与房间会话夹具，串行运行"]
fn continuous_updates_during_room_saves() {
    run_named("ams8000-stress-room-structure-burst-merge.json", true);
}

#[derive(Default)]
struct Receipts {
    ms: Vec<u128>,
    retried: usize,
    loading: usize,
    failures: usize,
    first_error: Option<String>,
}

impl Receipts {
    fn record(&mut self, result: Result<Result<(u128, usize), String>, tokio::task::JoinError>) {
        match result.map_err(|e| e.to_string()).and_then(|r| r) {
            Ok((ms, retries)) => {
                self.retried += usize::from(retries > 0);
                self.loading += retries;
                self.ms.push(ms);
            }
            Err(message) => {
                self.failures += 1;
                if self.first_error.is_none() {
                    eprintln!("首次异常回执 {message}");
                    self.first_error = Some(message);
                }
            }
        }
    }
}

async fn submit(
    client: reqwest::Client,
    url: String,
    body: Value,
) -> Result<(u128, usize), String> {
    let start = Instant::now();
    let mut retries = 0;
    loop {
        let reply = client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = reply.status().as_u16();
        let retry = reply
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        let receipt = reply.json::<Value>().await.map_err(|e| e.to_string())?;
        if status == 409 && receipt["code"] == "room_init_loading" {
            let delay = retry
                .filter(|n| *n > 0 && *n < 90)
                .ok_or("房间加载没有有效的 Retry-After")?;
            retries += 1;
            tokio::time::sleep(Duration::from_secs(delay)).await;
            continue;
        }
        if status != 202
            || !receipt["blocked"].as_array().is_some_and(Vec::is_empty)
            || !receipt["unselected"].as_array().is_some_and(Vec::is_empty)
        {
            return Err(format!("{status} {receipt}"));
        }
        return Ok((start.elapsed().as_millis(), retries));
    }
}

pub(crate) struct Load {
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<Receipts>,
}

impl Load {
    pub(crate) fn start(service: &Service, dbnums: Vec<u32>) -> Self {
        let (stop, mut stopped) = watch::channel(false);
        let client = service.client.clone();
        let url = format!("{}/update/execute", service.base);
        let task = service.runtime.spawn(async move {
            let mut requests = tokio::task::JoinSet::new();
            let mut tick = tokio::time::interval(Duration::from_millis(125));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut receipts = Receipts::default();
            loop {
                tokio::select! {
                    _ = stopped.changed() => break,
                    Some(result) = requests.join_next() => receipts.record(result),
                    _ = tick.tick() => {
                        let client = client.clone();
                        let url = url.clone();
                        let body = json!({"dbnums":dbnums,"allow_degraded_rooms":true});
                        requests.spawn(async move {
                            tokio::time::timeout(Duration::from_secs(90), submit(client,url,body))
                                .await.map_err(|_| "等待受理超过 90 秒".to_string())?
                        });
                    }
                }
            }
            while let Some(reply) = requests.join_next().await {
                receipts.record(reply);
            }
            receipts
        });
        Self { stop, task }
    }

    pub(crate) fn finish(self, service: &mut Service) {
        self.stop.send_replace(true);
        let receipts = service.runtime.block_on(self.task).expect("load driver");
        let mut ms = receipts.ms;
        assert_eq!(
            receipts.failures,
            0,
            "成功 {}，失败 {}，首个错误 {:?}",
            ms.len(),
            receipts.failures,
            receipts.first_error
        );
        assert!(ms.len() >= 8, "负载过短，只有 {} 个回执", ms.len());
        eprintln!(
            "首次受理 {}，重试后受理 {}，加载冲突 {} 次",
            ms.len() - receipts.retried,
            receipts.retried,
            receipts.loading
        );
        ms.sort_unstable();
        let p = |q: usize| ms[(ms.len() * q).div_ceil(100) - 1];
        eprintln!(
            "回执 {} 次，P50/P95/P99/最大值 = {}/{}/{}/{} ms",
            ms.len(),
            p(50),
            p(95),
            p(99),
            p(100)
        );
        let started = Instant::now();
        loop {
            service.assert_alive("drain");
            let queue = service.get("queue?compact=true").expect("queue");
            let work = &queue["update_work"];
            if queue["rows"].as_array().is_some_and(Vec::is_empty)
                && ["scans", "generator", "catalogue", "read_through"]
                    .iter()
                    .all(|&k| work[k]["active_scopes"] == 0 && work[k]["pending_rounds"] == 0)
            {
                for k in ["scans", "generator", "catalogue", "read_through"] {
                    assert_eq!(work[k]["failed"], 0, "{work}");
                    assert_eq!(work[k]["rejected"], 0, "{work}");
                    assert_eq!(work[k]["started"], work[k]["completed"], "{work}");
                }
                let scans = &work["scans"];
                // 入口拒绝不占扫描轮，第二次检查拒绝则已经在轮内。两种情况都没有启动后台核对。
                let rounds = |k: &str| work[k]["completed"].as_u64().unwrap();
                let calls = |k: &str| rounds(k) + work[k]["merged"].as_u64().unwrap();
                let accepted = ms.len() as u64;
                assert!(
                    (accepted..=accepted + receipts.loading as u64).contains(&calls("scans")),
                    "{scans}"
                );
                assert_eq!(calls("catalogue"), calls("generator"));
                assert!(calls("generator") > 0 && calls("generator") <= rounds("scans"));
                assert!(rounds("scans") - calls("generator") <= receipts.loading as u64);
                eprintln!("末次回执后 {:?} 排空 {work}", started.elapsed());
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(180),
                "未排空 {queue}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

pub(crate) fn sample(service: &Service, dir: &Path) -> tokio::task::JoinHandle<()> {
    let client = service.client.clone();
    let url = format!("{}/queue?compact=true", service.base);
    let mut file = fs::File::create(dir.join("queue-samples.jsonl")).expect("samples");
    service.runtime.spawn(async move {
        loop {
            let sent = chrono::Utc::now().timestamp_millis();
            if let Ok(response) = client
                .get(&url)
                .timeout(Duration::from_secs(5))
                .send()
                .await
                && let Ok(q) = response.json::<Value>().await
                && let Some(rows) = q["rows"].as_array()
            {
                let received = chrono::Utc::now().timestamp_millis();
                let time = sent + (received - sent) / 2;
                let entries: Vec<_> = rows
                    .iter()
                    .map(|r| {
                        json!({
                            "id":r["task_id"],"db":r["dbnum"],"end":r["end_sesno"],
                            "state":r["state"],"reason":r["wait_reason"],"ms":r["queued_ms"],
                            "stage_idle_ms":r["stage_idle_ms"],"units_done":r["units_done"]
                        })
                    })
                    .collect();
                writeln!(
                    file,
                    "{}",
                    json!({"time":time,"rtt_ms":received-sent,"rows":entries})
                )
                .expect("queue sample");
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
}

pub(crate) fn stop_samples(service: &Service, samples: tokio::task::JoinHandle<()>) {
    samples.abort();
    assert!(
        service
            .runtime
            .block_on(samples)
            .unwrap_err()
            .is_cancelled()
    );
}
