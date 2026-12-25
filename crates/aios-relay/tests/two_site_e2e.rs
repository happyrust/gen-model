//! 异地协同双站点端到端测试：通过公开 `Relay` API 与内存适配器验证全链路行为。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use aios_relay::{
    ArchiveTransfer, BrokerInput, InMemoryBroker, LocalDirTransfer, ManualClock, MqttBus,
    PutConfigInput, Relay, RelayInit, RelayPaths, ResumeState,
};
use chrono::{DateTime, Utc};
use e3d_io::write::{write_element_session, ElementWrite, RecordDraft, SessionRequest};
use e3d_io::{ReadOnlyEngine, RefNo};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const TEST_SECRET: &str = "0123456789abcdef0123456789abcdef";

#[derive(Clone)]
struct ClusterEnv {
    clock: Arc<ManualClock>,
    broker: Arc<InMemoryBroker>,
    transfer: Arc<LocalDirTransfer>,
}

impl ClusterEnv {
    fn new(start_utc: DateTime<Utc>) -> Self {
        Self {
            clock: Arc::new(ManualClock::new(start_utc)),
            broker: Arc::new(InMemoryBroker::new()),
            transfer: Arc::new(LocalDirTransfer::new()),
        }
    }
}

struct TestSite {
    _temp: TempDir,
    project_root: PathBuf,
    relay: Relay,
    advertise_base: String,
    location: String,
    location_dbs: Vec<u32>,
}

impl TestSite {
    fn new(env: &ClusterEnv, name: &str, location: &str, location_dbs: Vec<u32>, port: u16) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let paths = RelayPaths::under(temp.path().join("relay"));
        paths.ensure_dirs().unwrap();
        let project_root = temp.path().join("SCB");
        std::fs::create_dir_all(project_root.join("scb000")).unwrap();

        let advertise_base = format!("http://{name}.local:{port}");
        let archives_url = format!("{advertise_base}/api/v1/collab/archives");
        env.transfer.register_site(&archives_url, paths.archives.clone());

        let roots_root = project_root.clone();
        let mut init = RelayInit::with_adapters(
            paths.clone(),
            "SCB",
            Arc::new(move || vec![("SCB".to_string(), roots_root.clone())]),
            env.clock.clone(),
            env.broker.clone() as Arc<dyn MqttBus>,
            Arc::new(TimeTransfer {
                inner: env.transfer.clone(),
                clock: env.clock.clone(),
                name: name.to_string(),
                hits: std::sync::atomic::AtomicU32::new(0),
            }) as Arc<dyn ArchiveTransfer>,
        );
        init.poll_interval = Duration::from_millis(20);
        init.detect_interval_override = Some(Duration::from_millis(25));
        init.resume_retry_interval = Duration::from_millis(20);

        Self {
            _temp: temp,
            project_root,
            relay: Relay::new(init),
            advertise_base,
            location: location.to_string(),
            location_dbs,
        }
    }

    fn db_path(&self, file_name: &str) -> PathBuf {
        self.project_root.join("scb000").join(file_name)
    }

    fn put_config_input(&self, group_id: &str) -> PutConfigInput {
        PutConfigInput {
            group_id: group_id.to_string(),
            project_code: "SCB".to_string(),
            location: self.location.clone(),
            location_dbs: self.location_dbs.clone(),
            broker: BrokerInput {
                host: "memory".to_string(),
                port: Some(1883),
                username: format!("collab-{group_id}"),
                password: Some("pw".to_string()),
            },
            shared_secret: Some(TEST_SECRET.to_string()),
            advertise_base: self.advertise_base.clone(),
            manifest_interval_secs: Some(10),
            detect_interval_secs: Some(1),
            require_signature: Some(true),
            readonly_copies: Some(true),
            backup_keep: Some(2),
            inbox_max_attempts: Some(3),
            check_only: false,
        }
    }

    async fn configure_and_activate(&self, group_id: &str) -> aios_relay::ActivateOutcome {
        self.relay.put_config(self.put_config_input(group_id)).await.unwrap();
        self.relay.activate().await.unwrap()
    }
}

fn put_u32(page: &mut [u8], offset: usize, value: u32) {
    page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

fn primary_refno(dbnum: u32) -> u32 {
    (dbnum & 0x1FFF) | (1 << 13) | ((dbnum & 0x3E000) << 13)
}

fn write_synthetic_e3d_db(path: &Path, dbnum: u32, sesno: u32) {
    const WORDS_PER_PAGE: u32 = 512;
    const PAGE_BYTES: usize = WORDS_PER_PAGE as usize * 4;
    let primary = primary_refno(dbnum);
    let mut pages = vec![vec![0_u8; PAGE_BYTES]; 5];
    // Page 0: 文件描述符，最新会话页在 Page 2，主区 ext=1，最早会话页在 Page 2
    put_u32(&mut pages[0], 0x08, dbnum);
    put_u32(&mut pages[0], 0x28, 2);
    put_u32(&mut pages[0], 0x2C, 1);
    put_u32(&mut pages[0], 0x30, 2);
    put_u32(&mut pages[0], 0x34, WORDS_PER_PAGE);
    put_u32(&mut pages[0], 0x38, primary);

    // Page 1: FileInfo 页签名（0xFFFFFFFF）
    put_u32(&mut pages[1], 0x04, u32::MAX);

    // Page 2: 初始会话页（index_root 在 Page 3，end 在 Page 4）
    put_u32(&mut pages[2], 0x00, 3);
    put_u32(&mut pages[2], 0x04, u32::MAX);
    put_u32(&mut pages[2], 0x0C, sesno);
    put_u32(&mut pages[2], 0x14, 4);
    put_u32(&mut pages[2], 0x18, 1);
    put_u32(&mut pages[2], 0x1C, 3);
    put_u32(&mut pages[2], 0x20, 1);

    // Page 3: B+ 树索引页，唯一元素 WORL 在 Page 4
    put_u32(&mut pages[3], 0x00, 5);
    for (index, value) in [13_387_743_u32, 0, 2, 2, 0, 53].into_iter().enumerate() {
        put_u32(&mut pages[3], (index + 1) * 4, value);
    }
    for (index, value) in [primary, 0, 4, (20_u32 << 12) | 1].into_iter().enumerate() {
        put_u32(&mut pages[3], (7 + index) * 4, value);
    }

    // Page 4: WORL 元素数据页
    put_u32(&mut pages[4], 0x00, 7);
    for (index, value) in [11, primary, 0, 818_429, 0, 0, 0, 0, 0, 0, 0].into_iter().enumerate() {
        put_u32(&mut pages[4], 40 + index * 4, value);
    }

    let mut bytes = Vec::with_capacity(pages.len() * PAGE_BYTES);
    for page in pages {
        bytes.extend_from_slice(&page);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

fn append_element_session(path: &Path, dbnum: u32, word1: u32) -> u32 {
    let primary = primary_refno(dbnum);
    let mut implicit = vec![0_u32; 11];
    implicit[10] = 0x2000_0000;
    let draft = RecordDraft::new(
        RefNo::new(primary, word1),
        639_367,
        RefNo::new(primary, 0),
        implicit,
        Vec::new(),
        Vec::new(),
    )
    .expect("构造元素草稿");
    let report = write_element_session(
        path,
        &SessionRequest { user: "e2e", comment: "append element", clock: None },
        &[ElementWrite::Insert(draft)],
        &[],
    )
    .expect("写入新 E3D 会话");
    ReadOnlyEngine::open(path).expect("写后立即重开应成功");
    report.written.sesno
}

fn latest_sesno(path: &Path) -> Option<u32> {
    let engine = ReadOnlyEngine::open(path).ok()?;
    Some(engine.session().sesno)
}

fn sha256_of(path: &Path) -> String {
    let bytes = std::fs::read(path).unwrap();
    let digest = Sha256::digest(&bytes);
    format!("{digest:x}")
}

async fn wait_until<F, Fut>(timeout: Duration, desc: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if cond().await {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "等待超时: {desc}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_baseline(site: &TestSite) {
    wait_until(Duration::from_secs(3), "watch 完成首轮基准扫描", || async {
        site.relay
            .status()
            .await
            .watch
            .and_then(|w| w.last_round_at)
            .is_some()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_1_bidirectional_sync_and_readonly_copies() {
    let t0 = DateTime::<Utc>::from_timestamp(1_750_000_000, 0).unwrap();
    let env = ClusterEnv::new(t0);
    let site_a = TestSite::new(&env, "site-a", "site-a", vec![6000], 9101);
    let site_b = TestSite::new(&env, "site-b", "site-b", vec![6001], 9102);

    write_synthetic_e3d_db(&site_a.db_path("scb6000_0001"), 6000, 7);
    write_synthetic_e3d_db(&site_a.db_path("scb6001_0001"), 6001, 7);
    std::fs::copy(site_a.db_path("scb6000_0001"), site_b.db_path("scb6000_0001")).unwrap();
    std::fs::copy(site_a.db_path("scb6001_0001"), site_b.db_path("scb6001_0001")).unwrap();

    site_a.configure_and_activate("scb-s1").await;
    site_b.configure_and_activate("scb-s1").await;
    wait_baseline(&site_a).await;
    wait_baseline(&site_b).await;

    let sesno_a = append_element_session(&site_a.db_path("scb6000_0001"), 6000, 10);
    assert_eq!(sesno_a, 8);
    wait_until(Duration::from_secs(5), "B 收到 scb6000_0001 s8", || async {
        latest_sesno(&site_b.db_path("scb6000_0001")) == Some(8)
    })
    .await;
    assert_eq!(
        sha256_of(&site_a.db_path("scb6000_0001")),
        sha256_of(&site_b.db_path("scb6000_0001"))
    );
    assert!(
        std::fs::metadata(site_b.db_path("scb6000_0001"))
            .unwrap()
            .permissions()
            .readonly(),
        "B 上非本地管辖的库应置为只读"
    );

    let sesno_b = append_element_session(&site_b.db_path("scb6001_0001"), 6001, 20);
    assert_eq!(sesno_b, 8);
    wait_until(Duration::from_secs(5), "A 收到 scb6001_0001 s8", || async {
        latest_sesno(&site_a.db_path("scb6001_0001")) == Some(8)
    })
    .await;
    assert_eq!(
        sha256_of(&site_a.db_path("scb6001_0001")),
        sha256_of(&site_b.db_path("scb6001_0001"))
    );
    assert!(
        std::fs::metadata(site_a.db_path("scb6001_0001"))
            .unwrap()
            .permissions()
            .readonly()
    );

    let act_a = site_a.relay.activity(Some(10)).await.unwrap();
    let act_b = site_b.relay.activity(Some(10)).await.unwrap();
    assert!(!act_a.published.is_empty());
    assert!(!act_b.landed.is_empty());

    site_a.relay.stop().await.unwrap();
    site_b.relay.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_2_offline_site_onboarding_catches_up_via_retained_manifest() {
    let t0 = DateTime::<Utc>::from_timestamp(1_750_001_000, 0).unwrap();
    let env = ClusterEnv::new(t0);
    let site_a = TestSite::new(&env, "site-a", "site-a", vec![6000], 9201);
    write_synthetic_e3d_db(&site_a.db_path("scb6000_0001"), 6000, 7);

    site_a.configure_and_activate("scb-s2").await;
    wait_baseline(&site_a).await;

    assert_eq!(append_element_session(&site_a.db_path("scb6000_0001"), 6000, 11), 8);
    wait_until(Duration::from_secs(5), "A 广播 scb6000_0001 并发布清单", || async {
        let act = site_a.relay.activity(Some(5)).await.unwrap();
        let st = site_a.relay.status().await;
        act.published.iter().any(|p| p.sesno_to == Some(8))
            && st.manifest.as_ref().map(|m| m.owned_count).unwrap_or(0) >= 1
    })
    .await;
    site_a.relay.push().await.unwrap();

    let site_b = TestSite::new(&env, "site-b", "site-b", vec![6001], 9202);
    let b_target = site_b.db_path("scb6000_0001");
    assert!(!b_target.exists());

    site_b.configure_and_activate("scb-s2").await;
    wait_until(Duration::from_secs(5), "B 通过 retained Manifest 补齐缺失库", || async {
        latest_sesno(&b_target) == Some(8)
    })
    .await;
    assert_eq!(sha256_of(&site_a.db_path("scb6000_0001")), sha256_of(&b_target));

    site_a.relay.stop().await.unwrap();
    site_b.relay.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_3_download_failure_backoff_to_dead_and_manual_retry_recovers() {
    let t0 = DateTime::<Utc>::from_timestamp(1_750_002_000, 0).unwrap();
    let env = ClusterEnv::new(t0);
    let site_a = TestSite::new(&env, "site-a", "site-a", vec![6000], 9301);
    let site_b = TestSite::new(&env, "site-b", "site-b", vec![6001], 9302);

    write_synthetic_e3d_db(&site_a.db_path("scb6000_0001"), 6000, 7);
    std::fs::copy(site_a.db_path("scb6000_0001"), site_b.db_path("scb6000_0001")).unwrap();

    site_a.configure_and_activate("scb-s3").await;
    site_b.configure_and_activate("scb-s3").await;
    wait_baseline(&site_a).await;
    wait_baseline(&site_b).await;

    // 注入 3 次下载失败（inbox_max_attempts = 3 -> 4s, 8s 后第 3 次失败进入 Dead）。
    env.transfer.fail_next("scb6000_0001", 3);
    assert_eq!(append_element_session(&site_a.db_path("scb6000_0001"), 6000, 12), 8);

    wait_until(Duration::from_secs(5), "B 完成第 1 次失败尝试", || async {
        let list = site_b.relay.list_inbox(Some("pending"), None).await.unwrap();
        list.items.iter().any(|item| item.attempts == 1)
    })
    .await;

    // 推进 3 秒不足 4 秒退避，不应触发第 2 次重试。
    env.clock.advance(Duration::from_secs(3));
    tokio::time::sleep(Duration::from_millis(80)).await;
    let pending = site_b.relay.list_inbox(Some("pending"), None).await.unwrap();
    assert_eq!(pending.items.len(), 1);
    assert_eq!(pending.items[0].attempts, 1);

    // 跨过 4 秒退避 -> 第 2 次失败（下一次退避 8 秒）。
    env.clock.advance(Duration::from_secs(2));
    wait_until(Duration::from_secs(3), "B 完成第 2 次失败尝试", || async {
        let list = site_b.relay.list_inbox(Some("pending"), None).await.unwrap();
        list.items.iter().any(|item| item.attempts == 2)
    })
    .await;

    // 推进 6 秒不足 8 秒退避，不应提前变 Dead。
    env.clock.advance(Duration::from_secs(6));
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(site_b.relay.list_inbox(Some("dead"), None).await.unwrap().items.len(), 0);

    // 跨过 8 秒退避 -> 第 3 次失败进入 Dead，且不泄露 URL token。
    env.clock.advance(Duration::from_secs(3));
    wait_until(Duration::from_secs(3), "B 进入 Dead 状态", || async {
        !site_b.relay.list_inbox(Some("dead"), None).await.unwrap().items.is_empty()
    })
    .await;
    let dead = site_b.relay.list_inbox(Some("dead"), None).await.unwrap();
    let dead_row = &dead.items[0];
    assert!(!dead_row.url.contains("?t=") && !dead_row.url.contains("&t="), "url 不得含 token: {}", dead_row.url);
    if let Some(err) = &dead_row.last_error {
        assert!(!err.contains("?t=") && !err.contains("&t="), "last_error 不得含 token: {err}");
    }

    site_b.relay.retry_inbox(dead_row.id.clone()).await.unwrap();
    wait_until(Duration::from_secs(5), "retry_inbox 后 B 成功落盘 s8", || async {
        latest_sesno(&site_b.db_path("scb6000_0001")) == Some(8)
    })
    .await;
    assert_eq!(
        sha256_of(&site_a.db_path("scb6000_0001")),
        sha256_of(&site_b.db_path("scb6000_0001"))
    );

    site_a.relay.stop().await.unwrap();
    site_b.relay.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_4_local_ahead_foreign_edit_overwritten_with_backup_and_conflict() {
    let t0 = DateTime::<Utc>::from_timestamp(1_750_003_000, 0).unwrap();
    let env = ClusterEnv::new(t0);
    let site_a = TestSite::new(&env, "site-a", "site-a", vec![6000], 9401);
    let site_b = TestSite::new(&env, "site-b", "site-b", vec![6001], 9402);

    write_synthetic_e3d_db(&site_a.db_path("scb6000_0001"), 6000, 7);
    std::fs::copy(site_a.db_path("scb6000_0001"), site_b.db_path("scb6000_0001")).unwrap();

    site_a.configure_and_activate("scb-s4").await;
    site_b.configure_and_activate("scb-s4").await;
    wait_baseline(&site_a).await;
    wait_baseline(&site_b).await;

    assert_eq!(append_element_session(&site_a.db_path("scb6000_0001"), 6000, 12), 8);
    let b_copy = site_b.db_path("scb6000_0001");
    wait_until(Duration::from_secs(5), "B 先正常收到 A 的 s8 并置为只读", || async {
        latest_sesno(&b_copy) == Some(8)
            && std::fs::metadata(&b_copy).is_ok_and(|m| m.permissions().readonly())
    })
    .await;

    // 显式破坏副本只读属性以模拟误改远端库至 sesno=10（> 水位 8）。
    let mut perms = std::fs::metadata(&b_copy).unwrap().permissions();
    perms.set_readonly(false);
    std::fs::set_permissions(&b_copy, perms).unwrap();
    assert_eq!(append_element_session(&b_copy, 6000, 100), 9);
    assert_eq!(append_element_session(&b_copy, 6000, 101), 10);
    assert_eq!(append_element_session(&site_a.db_path("scb6000_0001"), 6000, 13), 9);

    wait_until(Duration::from_secs(5), "B 被 A s9 覆盖并记录 foreign_edit", || async {
        latest_sesno(&site_b.db_path("scb6000_0001")) == Some(9)
            && site_b
                .relay
                .status()
                .await
                .conflicts
                .iter()
                .any(|c| c.kind == "foreign_edit")
    })
    .await;

    assert_eq!(
        sha256_of(&site_a.db_path("scb6000_0001")),
        sha256_of(&site_b.db_path("scb6000_0001"))
    );
    let entries: Vec<String> = std::fs::read_dir(site_b.project_root.join("scb000"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        entries.iter().any(|name| name.contains(".bak.s10")),
        "应为被覆盖的本地 sesno=10 副本保留 .bak.s10 备份: {entries:?}"
    );

    site_a.relay.stop().await.unwrap();
    site_b.relay.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_5_duplicate_location_conflict_raised_and_cleared_on_rename() {
    let t0 = DateTime::<Utc>::from_timestamp(1_750_004_000, 0).unwrap();
    let env = ClusterEnv::new(t0);
    let site_a = TestSite::new(&env, "site-a", "site-dup", vec![6000], 9501);
    let mut site_b = TestSite::new(&env, "site-b", "SITE-DUP", vec![6001], 9502);

    write_synthetic_e3d_db(&site_a.db_path("scb6000_0001"), 6000, 7);
    write_synthetic_e3d_db(&site_b.db_path("scb6001_0001"), 6001, 7);

    site_a.configure_and_activate("scb-s5").await;
    wait_baseline(&site_a).await;

    site_b.configure_and_activate("scb-s5").await;
    wait_baseline(&site_b).await;
    site_b.relay.push().await.unwrap();

    wait_until(Duration::from_secs(5), "A 检测到 duplicate_location 冲突", || async {
        site_a
            .relay
            .status()
            .await
            .conflicts
            .iter()
            .any(|c| c.kind == "duplicate_location")
    })
    .await;

    site_a.relay.push().await.unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(site_a.relay.status().await.conflicts.iter().any(|c| c.kind == "duplicate_location"));
    site_b.location = "site-b".to_string();
    site_b.configure_and_activate("scb-s5").await;
    site_a.relay.push().await.unwrap();

    wait_until(Duration::from_secs(5), "改名并重推后 A 自动清除 duplicate_location 冲突", || async {
        !site_a
            .relay
            .status()
            .await
            .conflicts
            .iter()
            .any(|c| c.kind == "duplicate_location")
    })
    .await;

    site_a.relay.stop().await.unwrap();
    site_b.relay.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_6_warm_reload_reuses_subscriber_iff_identity_unchanged() {
    let t0 = DateTime::<Utc>::from_timestamp(1_750_005_000, 0).unwrap();
    let env = ClusterEnv::new(t0);
    let mut site_a = TestSite::new(&env, "site-a", "site-a", vec![6000], 9601);
    write_synthetic_e3d_db(&site_a.db_path("scb6000_0001"), 6000, 7);

    let first = site_a.configure_and_activate("scb-s6").await;
    assert!(!first.reused_subscriber, "首次激活无前序订阅者");

    let mut non_id_cfg = site_a.put_config_input("scb-s6");
    non_id_cfg.location_dbs = vec![6000, 6002];
    non_id_cfg.detect_interval_secs = Some(2);
    site_a.relay.put_config(non_id_cfg).await.unwrap();
    let warm = site_a.relay.activate().await.unwrap();
    assert!(warm.reused_subscriber, "6 个 identity 字段未变时应热重载并复用订阅者");

    site_a.location = "site-a-renamed".to_string();
    let cold = site_a.configure_and_activate("scb-s6").await;
    assert!(!cold.reused_subscriber, "identity 变化时不得复用旧订阅者");

    site_a.relay.stop().await.unwrap();
}

#[test]
fn scenario_7_restart_auto_resumes_when_state_intent_is_active() {
    let t0 = DateTime::<Utc>::from_timestamp(1_750_006_000, 0).unwrap();
    let env = ClusterEnv::new(t0);
    let temp = tempfile::tempdir().unwrap();
    let paths = RelayPaths::under(temp.path().join("relay"));
    paths.ensure_dirs().unwrap();
    let project_root = temp.path().join("SCB");
    let db_path = project_root.join("scb000/scb6000_0001");
    write_synthetic_e3d_db(&db_path, 6000, 7);

    let advertise_base = "http://site-a.local:9701";
    env.transfer
        .register_site(&format!("{advertise_base}/api/v1/collab/archives"), paths.archives.clone());

    let build_relay = |p: RelayPaths, r: PathBuf| {
        let mut init = RelayInit::with_adapters(
            p,
            "SCB",
            Arc::new(move || vec![("SCB".to_string(), r.clone())]),
            env.clock.clone(),
            env.broker.clone() as Arc<dyn MqttBus>,
            env.transfer.clone() as Arc<dyn ArchiveTransfer>,
        );
        init.poll_interval = Duration::from_millis(20);
        init.detect_interval_override = Some(Duration::from_millis(25));
        init.resume_retry_interval = Duration::from_millis(20);
        Relay::new(init)
    };

    let rt1 = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt1.block_on(async {
        let relay1 = build_relay(paths.clone(), project_root.clone());
        relay1
            .put_config(PutConfigInput {
                group_id: "scb-s7".to_string(),
                project_code: "SCB".to_string(),
                location: "site-a".to_string(),
                location_dbs: vec![6000],
                broker: BrokerInput {
                    host: "memory".to_string(),
                    port: Some(1883),
                    username: "collab-scb-s7".to_string(),
                    password: Some("pw".to_string()),
                },
                shared_secret: Some(TEST_SECRET.to_string()),
                advertise_base: advertise_base.to_string(),
                manifest_interval_secs: Some(10),
                detect_interval_secs: Some(1),
                require_signature: Some(true),
                readonly_copies: Some(true),
                backup_keep: Some(2),
                inbox_max_attempts: Some(3),
                check_only: false,
            })
            .await
            .unwrap();
        let outcome = relay1.activate().await.unwrap();
        assert!(outcome.active);
        assert_eq!(outcome.status.intent, "active");
    });
    drop(rt1);

    let rt2 = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt2.block_on(async {
        let relay2 = build_relay(paths.clone(), project_root.clone());
        let handle = relay2.spawn_resume();
        wait_until(Duration::from_secs(5), "重启后自动恢复进入 Done 且 active", || async {
            let st = relay2.status().await;
            st.active && st.resume.state == ResumeState::Done
        })
        .await;
        relay2.stop().await.unwrap();
        handle.abort();
    });
}

#[tokio::test]
async fn rotation_preserves_member_options() {
    let t0 = DateTime::<Utc>::from_timestamp(1_750_000_000, 0).unwrap();
    let env = ClusterEnv::new(t0);
    let site = TestSite::new(&env, "alpha", "A", vec![101], 8101);
    let mut first = site.put_config_input("rotation");
    first.detect_interval_secs = Some(15);
    first.manifest_interval_secs = Some(60);
    first.backup_keep = Some(7);
    first.inbox_max_attempts = Some(5);
    site.relay.put_config(first).await.unwrap();
    let mut next = site.put_config_input("rotation");
    next.shared_secret = Some(TEST_SECRET.chars().rev().collect());
    next.detect_interval_secs = None;
    next.manifest_interval_secs = None;
    next.backup_keep = None;
    next.inbox_max_attempts = None;
    next.require_signature = None;
    next.readonly_copies = None;
    let c = site.relay.put_config(next).await.unwrap().config;
    assert_eq!((c.detect_interval_secs, c.manifest_interval_secs, c.backup_keep, c.inbox_max_attempts), (15, 60, 7, 5));
    assert!(c.require_signature && c.readonly_copies);
}

#[tokio::test]
async fn activation_receipt_tracks_disk_and_runtime_with_a_frozen_clock() {
    let env = ClusterEnv::new(DateTime::<Utc>::from_timestamp(1_750_000_000, 0).unwrap());
    let site = TestSite::new(&env, "alpha", "A", vec![101], 8101);
    let ready = site.configure_and_activate("receipt").await.status;
    let old = ready.running_generation.unwrap();
    assert_eq!(ready.config_generation, Some(old));
    assert!(!ready.pending_activation);
    let mut change = site.put_config_input("receipt");
    change.shared_secret = Some(uuid::Uuid::new_v4().simple().to_string());
    change.check_only = true;
    assert!(!site.relay.put_config(change.clone()).await.unwrap().saved);
    assert_eq!(site.relay.status().await.config_generation, Some(old));
    change.check_only = false;
    let saved = site.relay.put_config(change.clone()).await.unwrap();
    assert!(saved.pending_activation);
    let new = saved.config.generation.unwrap();
    assert_ne!(old, new);
    let stale = site.relay.status().await;
    assert!(stale.active && stale.pending_activation);
    assert_eq!(stale.running_generation, Some(old));
    assert_eq!(stale.config_generation, Some(new));
    assert_eq!(site.relay.get_config().await.config.unwrap().generation, Some(new));
    change.location_dbs = vec![102];
    let target = site.relay.put_config(change).await.unwrap().config;
    assert_eq!(target.updated_at, saved.config.updated_at);
    assert_ne!(target.generation, Some(new));
    assert_eq!(site.relay.status().await.location_dbs, Some(vec![101]));
    let current = site.relay.activate().await.unwrap().status;
    assert_eq!(current.location_dbs, Some(vec![102]));
    assert_eq!(current.running_generation, target.generation);
    assert!(!current.pending_activation);
    site.relay.stop().await.unwrap();
    assert_eq!(site.relay.status().await.running_generation, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_session_reaches_peer_without_element_broadcast_or_clock_advance() {
    let env = ClusterEnv::new(DateTime::from_timestamp(1_750_009_000, 0).unwrap());
    let a = TestSite::new(&env, "site-a", "site-a", vec![6000], 9101);
    let b = TestSite::new(&env, "site-b", "site-b", vec![], 9102);
    let src = a.db_path("scb6000_0001");
    let dst = b.db_path("scb6000_0001");
    write_synthetic_e3d_db(&src, 6000, 7);
    std::fs::copy(&src, &dst).unwrap();
    a.configure_and_activate("scb-empty").await;
    b.configure_and_activate("scb-empty").await;
    wait_baseline(&a).await;
    wait_baseline(&b).await;
    wait_until(Duration::from_secs(3), "基线清单送达", || async {
        a.relay.status().await.manifest.is_some_and(|m| m.last_published_at.is_some())
            && b.relay.peers().await.total > 0
    }).await;
    e3d_io::write::write_empty_session(&src, &SessionRequest { user: "e2e", comment: "empty", clock: None }).unwrap();
    wait_until(Duration::from_secs(5), "空差异也要立即推清单", || async {
        latest_sesno(&dst) == Some(8)
    }).await;
    assert_eq!(sha256_of(&src), sha256_of(&dst));
    assert!(!a.relay.events(Default::default()).await.unwrap().events.iter().any(|e| e.kind == "published"));
    assert!(a.relay.events(Default::default()).await.unwrap().events.iter().any(|e| e.kind == "publish_skipped"));
    a.relay.stop().await.unwrap();
    b.relay.stop().await.unwrap();
}

struct TimeTransfer {
    inner: Arc<LocalDirTransfer>,
    clock: Arc<ManualClock>,
    name: String,
    hits: std::sync::atomic::AtomicU32,
}
impl ArchiveTransfer for TimeTransfer {
    fn download_to_file<'a>(
        &'a self,
        url: &'a str,
        seed: Option<&'a Path>,
        incoming: &'a Path,
        progress: Arc<dyn Fn(u64, Option<u64>) + Send + Sync>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            if self.name.starts_with("slow") && url.contains("scb6000_0001") {
                let i = self.hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if self.name == "slowfail" {
                    if i == 0 {
                        self.clock.advance(Duration::from_secs(10));
                    }
                    anyhow::bail!("test-transfer");
                } else if i == 0 {
                    self.clock.advance(Duration::from_secs(70));
                }
            }
            self.inner.download_to_file(url, seed, incoming, progress).await
        })
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_inbox_cannot_cross_membership() {
    let t0 = DateTime::<Utc>::from_timestamp(1750002000, 0).unwrap();
    let env = ClusterEnv::new(t0);
    let a = TestSite::new(&env, "a", "origin", vec![6000], 9301);
    let b = TestSite::new(&env, "b", "receiver", vec![6001], 9302);
    let name = "scb6000_0001";
    write_synthetic_e3d_db(&a.db_path(name), 6000, 7);
    std::fs::copy(a.db_path(name), b.db_path(name)).unwrap();
    a.configure_and_activate("scb-old").await;
    b.configure_and_activate("scb-old").await;
    wait_baseline(&a).await;
    wait_baseline(&b).await;
    env.transfer.fail_next(name, 10);
    assert_eq!(append_element_session(&a.db_path(name), 6000, 12), 8);
    wait_until(Duration::from_secs(6), "pending", || async {
        b.relay
            .list_inbox(Some("pending"), None)
            .await
            .unwrap()
            .items
            .iter()
            .any(|r| r.attempts >= 1 && r.declared_sesno == Some(8))
    })
    .await;
    assert_eq!(latest_sesno(&b.db_path(name)), Some(7));
    b.relay.stop().await.unwrap();
    b.relay.delete_config().await.unwrap();
    let mut cfg = b.put_config_input("scb-new");
    cfg.shared_secret = Some(uuid::Uuid::new_v4().to_string());
    b.relay.put_config(cfg).await.unwrap();
    b.relay.activate().await.unwrap();
    env.transfer.fail_next(name, 0);
    env.clock.advance(Duration::from_secs(6));
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let value = latest_sesno(&b.db_path(name));
    let changed = sha256_of(&a.db_path(name)) == sha256_of(&b.db_path(name));
    assert_eq!(value, Some(7));
    assert!(!changed);
    assert!(
        b.relay
            .list_inbox(None, None)
            .await
            .unwrap()
            .items
            .iter()
            .any(|r| r.state.as_str() == "quarantined")
    );
    a.relay.stop().await.unwrap();
    b.relay.stop().await.unwrap();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settlement_resumes_without_a_second_swap() {
    let t0 = DateTime::<Utc>::from_timestamp(1750002000, 0).unwrap();
    let env = ClusterEnv::new(t0);
    let a = TestSite::new(&env, "a", "origin", vec![6000], 9351);
    let b = TestSite::new(&env, "b", "receiver", vec![6001], 9352);
    let name = "scb6000_0001";
    write_synthetic_e3d_db(&a.db_path(name), 6000, 7);
    std::fs::copy(a.db_path(name), b.db_path(name)).unwrap();
    a.configure_and_activate("scb-io").await;
    b.configure_and_activate("scb-io").await;
    wait_baseline(&a).await;
    wait_baseline(&b).await;
    let db_path = RelayPaths::under(b._temp.path().join("relay")).sqlite;
    assert!(db_path.exists());
    let conn = rusqlite::Connection::open(db_path).unwrap();
    conn.busy_timeout(Duration::from_secs(4)).unwrap();
    conn.execute_batch("CREATE TRIGGER fail_settle BEFORE UPDATE OF state ON relay_inbox WHEN NEW.state='done' AND OLD.declared_sesno=8 BEGIN SELECT RAISE(ABORT, 'review settlement'); END;").unwrap();
    assert_eq!(append_element_session(&a.db_path(name), 6000, 12), 8);
    wait_until(Duration::from_secs(6), "file 8", || async {
        latest_sesno(&b.db_path(name)) == Some(8)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    conn.execute_batch("DROP TRIGGER fail_settle;").unwrap();
    let get_count = || {
        conn.query_row(
            "SELECT COUNT(*) FROM relay_inbox WHERE state='running' AND declared_sesno=8",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    let first = get_count();
    let id: Option<String> = conn
        .query_row(
            "SELECT id FROM relay_inbox WHERE state='running' AND declared_sesno=8 LIMIT 1",
            [],
            |r| r.get(0),
        )
        .ok();
    let manual = if let Some(id) = id {
        b.relay.retry_inbox(id).await.is_ok()
    } else {
        false
    };
    env.clock.advance(Duration::from_secs(150));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let still = get_count();
    b.relay.stop().await.unwrap();
    b.relay.activate().await.unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let after = get_count();
    assert!(!manual);
    assert_eq!(still, 0, "first={first}, after activation={after}");
    assert_eq!(latest_sesno(&b.db_path(name)), Some(8));
    assert!(
        b.relay
            .activity(None)
            .await
            .unwrap()
            .landed
            .iter()
            .any(|r| r.sesno == Some(8) && r.outcome == "landed")
    );
    a.relay.stop().await.unwrap();
    b.relay.stop().await.unwrap();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timestamps_and_backoff_start_at_transfer_completion() {
    for label in ["slowok", "slowfail"] {
        let t0 = DateTime::<Utc>::from_timestamp(1750002000, 0).unwrap();
        let env = ClusterEnv::new(t0);
        let a = TestSite::new(&env, "a", "origin", vec![6000], 9301);
        let b = TestSite::new(&env, label, "receiver", vec![6001], 9302);
        let name = "scb6000_0001";
        write_synthetic_e3d_db(&a.db_path(name), 6000, 7);
        std::fs::copy(a.db_path(name), b.db_path(name)).unwrap();
        a.configure_and_activate("scb-time").await;
        b.configure_and_activate("scb-time").await;
        wait_baseline(&a).await;
        wait_baseline(&b).await;
        assert_eq!(append_element_session(&a.db_path(name), 6000, 12), 8);
        wait_until(Duration::from_secs(6), "simulated delay", || async {
            b.relay
                .activity(Some(20))
                .await
                .unwrap()
                .landed
                .iter()
                .any(|x| x.sesno == Some(8))
        })
        .await;
        tokio::time::sleep(Duration::from_millis(350)).await;
        let act = b.relay.activity(Some(20)).await.unwrap();
        let r = act.landed.iter().find(|x| x.sesno == Some(8)).unwrap();
        let finish = DateTime::parse_from_rfc3339(&r.finished_at).unwrap().timestamp() - t0.timestamp();
        let current = aios_relay::Clock::now_utc(&*env.clock).timestamp() - t0.timestamp();
        let rows = b.relay.list_inbox(None, None).await.unwrap();
        let item = rows.items.iter().find(|r| r.declared_sesno == Some(8)).unwrap();
        assert_eq!(finish, current);
        if label == "slowfail" {
            assert_eq!(item.attempts, 1);
            assert_eq!(
                DateTime::parse_from_rfc3339(&item.next_retry_at).unwrap().timestamp() - t0.timestamp(),
                14
            );
        } else {
            assert_eq!(current, 70);
            assert_eq!(r.outcome, "landed");
        }
        a.relay.stop().await.unwrap();
        b.relay.stop().await.unwrap();
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn newest_backup_is_selected_by_swap_order() {
    let t0 = DateTime::<Utc>::from_timestamp(1750002000, 0).unwrap();
    let env = ClusterEnv::new(t0);
    let a = TestSite::new(&env, "a", "origin", vec![6000], 9301);
    let b = TestSite::new(&env, "b", "receiver", vec![6001], 9302);
    let name = "scb6000_0001";
    let file = b.db_path(name);
    write_synthetic_e3d_db(&a.db_path(name), 6000, 7);
    std::fs::copy(a.db_path(name), &file).unwrap();
    a.configure_and_activate("scb-keep").await;
    let mut cfg = b.put_config_input("scb-keep");
    cfg.backup_keep = Some(1);
    b.relay.put_config(cfg).await.unwrap();
    b.relay.activate().await.unwrap();
    wait_baseline(&a).await;
    wait_baseline(&b).await;
    assert_eq!(append_element_session(&a.db_path(name), 6000, 12), 8);
    wait_until(Duration::from_secs(6), "first swap", || async {
        latest_sesno(&file) == Some(8)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(180)).await;
    let old_time = std::time::UNIX_EPOCH + Duration::from_secs(1700000000);
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
        options.access_mode(FILE_WRITE_ATTRIBUTES);
    }
    options.open(&file).unwrap().set_modified(old_time).unwrap();
    let metadata = std::fs::metadata(&file).unwrap();
    assert_eq!(metadata.modified().unwrap(), old_time);
    assert!(metadata.permissions().readonly());
    env.clock.advance(Duration::from_secs(2));
    assert_eq!(append_element_session(&a.db_path(name), 6000, 13), 9);
    wait_until(Duration::from_secs(6), "second swap", || async {
        latest_sesno(&file) == Some(9)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(180)).await;
    assert!(!b.db_path("scb6000_0001.bak.s7").exists());
    assert_eq!(latest_sesno(&b.db_path("scb6000_0001.bak.s8")), Some(8));
    a.relay.stop().await.unwrap();
    b.relay.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_appended_session_header_is_seen_even_when_file_metadata_is_unchanged() {
    use std::io::Write;

    let env = ClusterEnv::new(DateTime::from_timestamp(1750002000, 0).unwrap());
    let a = TestSite::new(&env, "a", "origin", vec![6000], 9301);
    let b = TestSite::new(&env, "b", "receiver", vec![], 9302);
    let name = "scb6000_0001";
    let source = a.db_path(name);
    let dest = b.db_path(name);
    write_synthetic_e3d_db(&source, 6000, 7);
    std::fs::copy(&source, &dest).unwrap();

    let final_file = a._temp.path().join("saved");
    std::fs::copy(&source, &final_file).unwrap();
    assert_eq!(append_element_session(&final_file, 6000, 12), 8);
    let saved = std::fs::read(&final_file).unwrap();
    let initial = std::fs::read(&source).unwrap();
    let mut staged = saved.clone();
    staged[..2048].copy_from_slice(&initial[..2048]);
    std::fs::write(&source, staged).unwrap();
    assert_eq!(latest_sesno(&source), Some(7));
    let time = std::fs::metadata(&source).unwrap().modified().unwrap();
    a.configure_and_activate("scb-header").await;
    b.configure_and_activate("scb-header").await;
    wait_baseline(&a).await;
    wait_baseline(&b).await;
    let mut file = std::fs::OpenOptions::new().write(true).open(&source).unwrap();
    file.write_all(&saved[..2048]).unwrap();
    file.sync_all().unwrap();
    file.set_modified(time).unwrap();
    drop(file);
    assert_eq!(std::fs::metadata(&source).unwrap().modified().unwrap(), time);
    assert_eq!(latest_sesno(&source), Some(8));
    env.clock.advance(Duration::from_secs(1));
    wait_until(Duration::from_secs(8), "同长度、同修改时间的会话头更新", || async {
        latest_sesno(&dest) == Some(8)
            && b.relay.activity(Some(10)).await.unwrap().landed.iter()
                .any(|r| r.sesno == Some(8) && r.outcome == "landed")
    }).await;
    assert_eq!(sha256_of(&source), sha256_of(&dest));
    assert!(std::fs::metadata(&dest).unwrap().permissions().readonly());
    a.relay.stop().await.unwrap();
    b.relay.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_saves_preserve_the_previous_two_sessions() {
    let env = ClusterEnv::new(DateTime::from_timestamp(1750002000, 0).unwrap());
    let a = TestSite::new(&env, "a", "origin", vec![6000], 9301);
    let b = TestSite::new(&env, "b", "receiver", vec![], 9302);
    let name = "scb6000_0001";
    let src = a.db_path(name);
    let dst = b.db_path(name);
    write_synthetic_e3d_db(&src, 6000, 7);
    std::fs::copy(&src, &dst).unwrap();
    a.configure_and_activate("scb-pressure").await;
    b.configure_and_activate("scb-pressure").await;
    wait_baseline(&a).await;
    wait_baseline(&b).await;
    for sn in 8..=207 {
        let old = sha256_of(&dst);
        env.clock.advance(Duration::from_secs(1));
        assert_eq!(append_element_session(&src, 6000, sn + 100), sn);
        wait_until(Duration::from_secs(8), "换入并完成结算", || async {
            latest_sesno(&dst) == Some(sn)
                && b.relay
                    .activity(Some(10))
                    .await
                    .unwrap()
                    .landed
                    .iter()
                    .any(|r| r.sesno == Some(sn) && r.outcome == "landed")
        })
        .await;
        assert_eq!(sha256_of(&src), sha256_of(&dst));
        assert!(std::fs::metadata(&dst).unwrap().permissions().readonly());
        let backup = b.db_path(&format!("{name}.bak.s{}", sn - 1));
        assert_eq!(sha256_of(&backup), old);
        assert!(!b.db_path(&format!("{name}.incoming")).exists());
        if sn > 9 {
            wait_until(Duration::from_secs(2), "备份清理", || async {
                !b.db_path(&format!("{name}.bak.s{}", sn - 3)).exists()
            })
            .await;
        }
    }
    assert_eq!(b.relay.status().await.inbox.dead, 0);
    a.relay.stop().await.unwrap();
    b.relay.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_session_header_change_repairs_peer_via_manifest_then_advances() {
    let env = ClusterEnv::new(DateTime::from_timestamp(1_750_019_000, 0).unwrap());
    let a = TestSite::new(&env, "site-a", "origin", vec![6000], 9101);
    let b = TestSite::new(&env, "site-b", "receiver", vec![], 9102);
    let name = "scb6000_0001";
    let src = a.db_path(name);
    let dst = b.db_path(name);
    write_synthetic_e3d_db(&src, 6000, 7);
    std::fs::copy(&src, &dst).unwrap();
    let initial = sha256_of(&src);
    a.configure_and_activate("scb-header").await;
    b.configure_and_activate("scb-header").await;
    wait_baseline(&a).await;
    wait_baseline(&b).await;
    wait_until(Duration::from_secs(4), "基线对账已结束", || async {
        b.relay.status().await.inbox.done >= 1
    }).await;

    let mut changed = std::fs::read(&src).unwrap();
    changed[383] ^= 1;
    std::fs::write(&src, changed).unwrap();
    let file = std::fs::File::options().write(true).open(&src).unwrap();
    file.set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_001)).unwrap();
    drop(file);
    let repaired = sha256_of(&src);
    assert_ne!(initial, repaired);
    env.clock.advance(Duration::from_secs(15));
    wait_until(Duration::from_secs(5), "同会话头部更新到达", || async {
        dst.is_file() && sha256_of(&dst) == repaired
    }).await;
    assert_eq!(latest_sesno(&dst), Some(7));
    assert!(dst.metadata().unwrap().permissions().readonly());
    assert_eq!(sha256_of(&b.db_path("scb6000_0001.bak.s7")), initial);
    assert!(!a.relay.events(Default::default()).await.unwrap().events.iter().any(|e| e.kind == "published"));

    assert_eq!(append_element_session(&src, 6000, 10), 8);
    wait_until(Duration::from_secs(5), "修复后仍能正常升版", || async {
        latest_sesno(&dst) == Some(8)
    }).await;
    assert_eq!(sha256_of(&src), sha256_of(&dst));
    let backups: Vec<_> = std::fs::read_dir(dst.parent().unwrap()).unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("scb6000_0001.bak."))
        .map(|e| sha256_of(&e.path()))
        .collect();
    assert_eq!(backups.len(), 2);
    assert!(backups.contains(&initial) && backups.contains(&repaired));
    a.relay.stop().await.unwrap();
    b.relay.stop().await.unwrap();
}
