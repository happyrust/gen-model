//! 真实保存与人工触发并行。采样只作诊断，断言由回执、三水位和原用例结果决定。
use super::Service;
use crate::{auth, run_named};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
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
        // 受控请求拒绝授权时保留原始诊断并终止发压，丢弃其余在途任务。
        let result = result.unwrap_or_else(|e| {
            if e.is_panic() {
                std::panic::resume_unwind(e.into_panic());
            }
            Err(e.to_string())
        });
        match result {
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
    ticket_file: Option<&Path>,
) -> Result<(u128, usize), String> {
    let start = Instant::now();
    let mut retries = 0;
    loop {
        let reply = auth::attach_from(client.post(&url), ticket_file)
            .json(&body)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = reply.status().as_u16();
        auth::assert_authorized(status, "update/execute");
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
        Self::spawn(
            service.runtime.handle(),
            service.client.clone(),
            format!("{}/update/execute", service.base),
            dbnums,
            auth::ticket_file(),
        )
    }

    fn spawn(
        runtime: &tokio::runtime::Handle,
        client: reqwest::Client,
        url: String,
        dbnums: Vec<u32>,
        ticket_file: Option<PathBuf>,
    ) -> Self {
        let (stop, mut stopped) = watch::channel(false);
        let task = runtime.spawn(async move {
            let mut requests = tokio::task::JoinSet::new();
            let mut tick = tokio::time::interval(Duration::from_millis(125));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut receipts = Receipts::default();
            loop {
                tokio::select! {
                    biased;
                    _ = stopped.changed() => break,
                    Some(result) = requests.join_next() => receipts.record(result),
                    _ = tick.tick() => {
                        let client = client.clone();
                        let url = url.clone();
                        let body = json!({"dbnums":dbnums,"allow_degraded_rooms":true});
                        let ticket_file = ticket_file.clone();
                        requests.spawn(async move {
                            tokio::time::timeout(
                                Duration::from_secs(90),
                                submit(client, url, body, ticket_file.as_deref()),
                            )
                            .await
                            .map_err(|_| "等待受理超过 90 秒".to_string())?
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

    fn join(&mut self, service: &Service) -> Receipts {
        match service.runtime.block_on(&mut self.task) {
            Ok(receipts) => receipts,
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            Err(e) => panic!("并发回放任务被取消：{e}"),
        }
    }

    pub(crate) fn assert_running(&mut self, service: &Service) {
        if self.task.is_finished() {
            self.join(service);
            panic!("并发回放任务提前退出");
        }
    }

    pub(crate) fn finish(mut self, service: &mut Service) {
        self.stop.send_replace(true);
        let receipts = self.join(service);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::timeout;

    async fn fixture() -> (reqwest::Client, String, TcpListener) {
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let url = format!("http://{}/update/execute", server.local_addr().unwrap());
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        (client, url, server)
    }

    async fn receive(server: &TcpListener, expected: Option<&str>) -> TcpStream {
        let (peer, _) = timeout(Duration::from_secs(5), server.accept())
            .await
            .expect("未收到回放请求")
            .unwrap();
        let mut reader = BufReader::new(peer);
        let mut ticket = None;
        let mut size = 0;
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("authorization") {
                    assert!(ticket.replace(value.trim().to_owned()).is_none());
                } else if name.eq_ignore_ascii_case("content-length") {
                    size = value.trim().parse::<usize>().unwrap();
                }
            }
        }
        assert!(ticket.as_deref() == expected, "回放请求票据不符");
        reader.read_exact(&mut vec![0; size]).await.unwrap();
        reader.into_inner()
    }

    #[tokio::test]
    async fn room_loading_retry_reads_the_rotated_ticket_and_checks_the_receipt() {
        let (client, url, server) = fixture().await;
        let file = tempfile::NamedTempFile::new().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(file.path(), fs::Permissions::from_mode(0o600)).unwrap();
        }
        let path = file.path().to_owned();
        fs::write(&path, "first").unwrap();
        let request = tokio::spawn(async move {
            submit(client, url, json!({"dbnums":[8000]}), Some(&path)).await
        });
        let mut first = receive(&server, Some("Bearer first")).await;
        fs::write(file.path(), "second").unwrap();
        first.write_all(b"HTTP/1.1 409 Conflict\r\nRetry-After: 1\r\nConnection: close\r\n\r\n{\"code\":\"room_init_loading\"}").await.unwrap();
        drop(first);
        let mut second = receive(&server, Some("Bearer second")).await;
        second.write_all(b"HTTP/1.1 202 Accepted\r\nConnection: close\r\n\r\n{\"blocked\":[8000],\"unselected\":[]}").await.unwrap();
        drop(second);
        let err = request.await.unwrap().unwrap_err();
        assert!(err.contains("blocked") && err.contains("8000"));
    }

    #[tokio::test]
    async fn a_non_json_denial_stops_the_driver_without_a_stop_signal() {
        for code in [401, 403] {
            let (client, url, server) = fixture().await;
            let load = Load::spawn(
                &tokio::runtime::Handle::current(),
                client,
                url,
                vec![8000],
                None,
            );
            let mut peer = receive(&server, None).await;
            let response =
                format!("HTTP/1.1 {code} Denied\r\nConnection: close\r\n\r\nprivate reply");
            peer.write_all(response.as_bytes()).await.unwrap();
            drop(peer);
            let result = timeout(Duration::from_secs(5), load.task)
                .await
                .expect("授权已拒绝，仍在发压");
            let failure = result.err().expect("拒绝授权必须判为失败").into_panic();
            let msg = failure.downcast_ref::<String>().expect("授权失败诊断");
            assert!(msg.contains(&code.to_string()) && msg.contains("AIOS_REPLAY_TICKET_FILE"));
            assert!(!msg.contains("private reply"));
            // 返回拒绝前可能已有别的请求在途，终止条件是驱动自行退出。
            assert!(load.stop.is_closed());
        }
    }
}
