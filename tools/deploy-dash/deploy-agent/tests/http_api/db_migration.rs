//! 迁移走与网页相同的鉴权、站点路由和任务 API。真库测试仅创建本机临时内存库。
use super::*;
use deploy_agent::db_access::{self, Auth, DbTarget};
use deploy_agent::proto::paths::{
    DB_MIGRATION_COMPARE as COMPARE, DB_MIGRATION_CONNECT as CONNECT,
    DB_MIGRATION_DISCONNECT as DISCONNECT, DB_MIGRATION_START as START,
};
use deploy_agent::surreal_cbor::{Cbor, RpcReply};
use serde_json::json;

async fn compare(addr: SocketAddr, session: &str) -> proto::DbMigrationPlan {
    let r = post(addr, COMPARE, &json!({"session": session}).to_string()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    r.json()
}

async fn submit(addr: SocketAddr, session: &str, plan: &str, names: &[(&str, bool)]) -> Resp {
    let tables = names
        .iter()
        .map(|(name, replace)| json!({"name": name, "replace": replace}))
        .collect::<Vec<_>>();
    post(
        addr,
        START,
        &json!({"session": session, "plan": plan, "tables": tables, "confirm": true}).to_string(),
    )
    .await
}

fn row<'a>(plan: &'a proto::DbMigrationPlan, name: &str) -> &'a proto::DbMigrationTable {
    plan.tables
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("未列出 {name}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn migration_protects_tables_rejects_stale_plans_and_supports_cancel_and_retry() {
    let root = temp_root("migration");
    let mut cfg = test_config(&root);
    cfg.no_auth = true;
    let h = start_mock_with(cfg, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();
    assert!(
        get(addr, "/v1/info")
            .await
            .json::<proto::AgentInfo>()
            .caps
            .iter()
            .any(|c| c == proto::CAP_DB_MIGRATION)
    );
    for path in [CONNECT, COMPARE, START, DISCONNECT] {
        assert_eq!(
            call(addr, "POST", path, None, Some("{}"), None)
                .await
                .status,
            401
        );
        assert_eq!(get(addr, path).await.status, 405);
    }
    let session = post(addr, CONNECT, "{}")
        .await
        .json::<proto::DbMigrationConnected>()
        .session;
    let plan = compare(addr, &session).await;
    for name in [
        "pe",
        "pe_stats",
        "USER",
        "pe_owner",
        "inst_relate",
        "queue_control",
    ] {
        assert!(!row(&plan, name).eligible);
        assert_eq!(
            submit(addr, &session, &plan.plan, &[(name, true)])
                .await
                .status,
            409
        );
    }
    assert!(row(&plan, "review_tasks").selected && row(&plan, "datacenter_version").selected);
    assert!(!row(&plan, "parse_error").selected && row(&plan, "parse_error").eligible);
    assert_eq!(
        post(
            addr,
            START,
            &json!({"session": session, "plan": plan.plan, "tables": []}).to_string()
        )
        .await
        .error(),
        "confirm_required"
    );
    assert_eq!(
        submit(
            addr,
            &session,
            &plan.plan,
            &[("review_tasks", true), ("review_tasks", false)]
        )
        .await
        .status,
        400
    );
    assert_eq!(
        post(
            addr,
            "/v1/jobs",
            r#"{"kind":"db_migration","args":{},"confirm":true}"#
        )
        .await
        .status,
        400
    );
    let next = compare(addr, &session).await;
    let other = post(addr, CONNECT, "{}")
        .await
        .json::<proto::DbMigrationConnected>()
        .session;
    let concurrent_plan = compare(addr, &other).await;
    let other_choices = [("datacenter_version", false)];
    let choices = [("review_tasks", false)];
    assert_eq!(
        submit(addr, &session, &plan.plan, &choices).await.status,
        409
    );
    let r = submit(addr, &session, &next.plan, &choices).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json::<proto::JobAccepted>().job_id;
    let busy = submit(addr, &other, &concurrent_plan.plan, &other_choices).await;
    assert_eq!(busy.status, 409);
    assert_eq!(busy.error(), "busy");
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let current = get(addr, &format!("/v1/jobs/{id}"))
            .await
            .json::<proto::JobDetail>()
            .job;
        if current.migration.unwrap().tables[0].inserted > 0 {
            break;
        }
        assert!(Instant::now() < end);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        post(addr, &format!("/v1/jobs/{id}/cancel"), "{}")
            .await
            .status,
        202
    );
    let cancelled = wait_job(addr, id, 5).await.job;
    assert_eq!(cancelled.state, JobState::Cancelled);
    let copied = cancelled.migration.unwrap().tables[0].inserted;
    assert!((1..401).contains(&copied));
    let other_job = submit(addr, &other, &concurrent_plan.plan, &other_choices).await;
    assert_eq!(other_job.status, 202, "{}", other_job.body);
    let other_id = other_job.json::<proto::JobAccepted>().job_id;
    assert_eq!(wait_job(addr, other_id, 5).await.job.exit_code, Some(0));
    assert_eq!(
        submit(addr, &session, &next.plan, &choices).await.status,
        409
    );
    let retry = compare(addr, &session).await;
    let id = submit(addr, &session, &retry.plan, &choices)
        .await
        .json::<proto::JobAccepted>()
        .job_id;
    let done = wait_job(addr, id, 5).await.job;
    assert_eq!(done.exit_code, Some(0));
    let t = &done.migration.as_ref().unwrap().tables[0];
    assert_eq!(
        (t.inserted, t.skipped, t.replaced),
        (401 - copied, copied, 0)
    );
    let request = json!({"session":session}).to_string();
    assert_eq!(post(addr, DISCONNECT, &request).await.status, 200);
    assert_eq!(post(addr, COMPARE, &request).await.status, 409);
    let audit = std::fs::read_to_string(root.join("logs/gui/agent-audit.jsonl")).unwrap();
    assert!(audit.contains("db.migration.start") && audit.contains("review_tasks"));
    let events: Vec<serde_json::Value> = audit
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let finished = events
        .iter()
        .find(|e| e["action"] == "db.migration.finish" && e["job_id"] == id)
        .unwrap();
    assert_eq!(finished["client"], done.by);
    assert_eq!(finished["from_ip"], done.from);
    assert_eq!(finished["result"], "succeeded");
    assert!(
        events
            .iter()
            .any(|e| e["action"] == "db.migration.finish" && e["result"] == "cancelled")
    );
    assert!(!audit.contains(&session) && !audit.contains(&retry.plan));
    h.shutdown().await;
    let h = start_mock(&root, FixtureName::RunningHealthy).await;
    assert_eq!(
        wait_job(h.local_addr(), id, 2).await.job.migration,
        done.migration
    );
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn migration_requires_write_enabled_and_a_writable_site() {
    for watch in [false, true] {
        let root = temp_root(if watch {
            "migration-watch"
        } else {
            "migration-disabled"
        });
        let mut cfg = test_config(&root);
        cfg.db_write = watch;
        let h = if watch {
            start_agent(cfg, Box::new(ReadOnlyBackend(Script::default())))
                .await
                .unwrap()
        } else {
            start_mock_with(cfg, FixtureName::RunningHealthy).await
        };
        let r = submit(
            h.local_addr(),
            "invalid",
            "invalid",
            &[("review_tasks", false)],
        )
        .await;
        assert_eq!(r.status, 403, "{}", r.body);
        assert_eq!(
            r.error(),
            if watch {
                "not_supported"
            } else {
                "db_write_disabled"
            }
        );
        h.shutdown().await;
        let _ = std::fs::remove_dir_all(&root);
    }
}

pub(super) struct MemoryDb {
    process: std::process::Child,
    admin: DbTarget,
    pub(super) port: u16,
}

impl Drop for MemoryDb {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl MemoryDb {
    pub(super) async fn start(root: &PathBuf, name: &str) -> Self {
        use std::net::Ipv4Addr;
        let addr = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap();
        let pass = Token::generate().unwrap();
        let mut cmd = std::process::Command::new(
            std::env::var_os("SURREAL_BIN")
                .expect("set SURREAL_BIN to a local SurrealDB 2.1.4 binary"),
        );
        cmd.args([
            "start",
            "--bind",
            &addr.to_string(),
            "--no-banner",
            "memory",
        ])
        .current_dir(root)
        .env("SURREAL_USER", "test_admin")
        .env("SURREAL_PASS", pass.expose())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        std::fs::create_dir_all(root.join("work/backend")).unwrap();
        std::fs::write(
            root.join("stack.toml"),
            format!("[database]\nport = {}\n", addr.port()),
        )
        .unwrap();
        std::fs::write(root.join("work/backend/DbOption.toml"),
            format!("surreal_ns = 'sandbox'\nproject_name = '{name}'\nv_user = 'test_admin'\nv_password = '{}'\n",pass.expose())).unwrap();
        let mut db = Self {
            admin: db_access::target(root).unwrap(),
            port: addr.port(),
            process: cmd.spawn().unwrap(),
        };
        for _ in 0..100 {
            assert!(db.process.try_wait().unwrap().is_none(), "临时库启动失败");
            if db_access::version(&db.admin).await.is_ok() {
                return db;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("临时数据库未就绪")
    }

    pub(super) async fn sql(&self, sql: &str) -> Cbor {
        let reply = db_access::rpc(
            &self.admin,
            &Auth::Root,
            sql,
            vec![],
            Duration::from_secs(20),
        )
        .await
        .unwrap();
        let RpcReply::Statements(mut s) = reply else {
            panic!("临时库 SQL 解析失败")
        };
        assert!(s.iter().all(|r| r.ok), "临时库语句执行失败");
        s.pop().unwrap().result
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "需要 SURREAL_BIN，临时启动两个独立的本地内存库"]
async fn migration_real_surreal_typed_records_edges_rollback_and_schema_drift() {
    let root = temp_root("migration-real");
    let src = MemoryDb::start(&root, "project").await;
    let dst = MemoryDb::start(&root, "project").await;
    let password = Token::generate().unwrap();
    src.sql(&format!("DEFINE USER reader ON DB PASSWORD '{}' ROLES VIEWER; DEFINE USER writer ON DB PASSWORD '{}' ROLES EDITOR;", password.expose(),password.expose())).await;
    let common = "DEFINE TABLE review_tasks SCHEMALESS;
        DEFINE TABLE review_links TYPE RELATION FROM review_tasks TO review_tasks;
        DEFINE TABLE conflicts SCHEMALESS; DEFINE INDEX ix_unique ON conflicts FIELDS seq UNIQUE;
        DEFINE TABLE notes SCHEMAFULL; DEFINE FIELD value ON notes TYPE string;";
    src.sql(common).await;
    dst.sql(common).await;
    src.sql("CREATE pe:1 SET noun='XOTHER'; CREATE XOTHER:1 SET x='x'; CREATE PIPE:1 SET name='p';
        CREATE inst_relate:1; CREATE storage_version:current; CREATE datacenter_delete:1;
        CREATE review_tasks:1 SET value='from source'; CREATE review_tasks:2 SET value='two';
        CREATE review_tasks:[1, 'b'] SET d=12.345dec, i=9007199254740993, t=d'2026-10-01T00:00:00Z', ref=pe:1, elapsed=2h, nested=[1f, 5dec, NULL];
        RELATE review_tasks:1->review_links:[1, 2]->review_tasks:2 SET active=true;
        RELATE review_tasks:2->flex_links:edge->review_tasks:1;
        CREATE flex_links:ordinary SET in=review_tasks:1, out=review_tasks:2;
        CREATE target_edge:1 SET n='discard'; CREATE target_edge:2 SET in=review_tasks:1, out=review_tasks:2;
        CREATE source_edge:1 SET n='discard'; RELATE review_tasks:1->source_edge:2->review_tasks:2;
        CREATE conflicts:1 SET seq=1; CREATE conflicts:2 SET seq=2;
        DEFINE TABLE missing_full SCHEMAFULL; DEFINE TABLE missing_edge TYPE RELATION;
        DEFINE TABLE missing_index; DEFINE INDEX ix ON missing_index FIELDS n;
        DEFINE TABLE review_view AS SELECT * FROM review_tasks;
        DEFINE INDEX ix_note ON notes FIELDS value;
        DEFINE TABLE mismatch; DEFINE FIELD value ON mismatch TYPE int;
        DEFINE TABLE index_diff; DEFINE INDEX idx ON index_diff FIELDS value UNIQUE;
        FOR $i IN 1..=432 { CREATE type::thing('history_rows', [$i, 'a']) SET seq=$i; };").await;
    dst.sql("CREATE pe:1 SET noun='PIPE', name='keep'; CREATE review_tasks:1 SET value='target', obsolete=true;
        CREATE review_tasks:99 SET value='keep'; CREATE conflicts:99 SET seq=2;
        RELATE review_tasks:99->review_links:[1, 2]->review_tasks:1;
        RELATE review_tasks:1->target_edge:2->review_tasks:99;
        CREATE source_edge:2 SET in=review_tasks:1, out=review_tasks:99, keep=true;
        RELATE review_tasks:1->flex_links:keep->review_tasks:99;
        RELATE review_tasks:1->flex_links:edge->review_tasks:99;
        DEFINE TABLE mismatch; DEFINE FIELD value ON mismatch TYPE string; DEFINE TABLE index_diff;").await;
    let source_users = src.sql("INFO FOR DB;").await;
    let (h, _script) = start_scripted(&root).await;
    let addr = h.local_addr();
    let connect = |port: u16, user: &str| {
        json!({"host":std::net::Ipv4Addr::LOCALHOST.to_string(),"port":port,"ns":"sandbox","db":"project","user":user,"password":password.expose()}).to_string()
    };
    assert_eq!(
        post(addr, CONNECT, &connect(dst.port, "reader"))
            .await
            .status,
        409
    );
    assert_eq!(
        post(addr, CONNECT, &connect(src.port, "writer"))
            .await
            .status,
        409
    );
    let connected = post(addr, CONNECT, &connect(src.port, "reader")).await;
    assert_eq!(connected.status, 200, "{}", connected.body);
    assert!(!connected.body.contains(password.expose()));
    let session = connected.json::<proto::DbMigrationConnected>().session;
    let plan = compare(addr, &session).await;
    for name in [
        "pe",
        "PIPE",
        "XOTHER",
        "inst_relate",
        "storage_version",
        "missing_full",
        "missing_edge",
        "missing_index",
        "review_view",
        "mismatch",
        "index_diff",
    ] {
        assert!(!row(&plan, name).eligible, "不能自动迁移 {name}");
    }
    assert!(row(&plan, "notes").selected && !row(&plan, "notes").indexes.is_empty());
    assert_eq!(
        row(&plan, "history_rows").source.as_ref().unwrap().count,
        Some(432)
    );
    dst.sql(&format!("REMOVE USER {} ON DB;", db_access::VIEWER_USER))
        .await;
    let plan = compare(addr, &session).await;
    assert!(row(&plan, "notes").eligible);
    dst.sql("DEFINE FIELD changed ON notes TYPE string;").await;
    assert_eq!(
        submit(addr, &session, &plan.plan, &[("notes", false)])
            .await
            .status,
        409
    );
    let plan = compare(addr, &session).await;
    let choices = [
        ("review_links", true),
        ("review_tasks", false),
        ("conflicts", false),
        ("flex_links", true),
        ("history_rows", false),
        ("datacenter_delete", false),
        ("source_edge", true),
        ("target_edge", true),
    ];
    let r = submit(addr, &session, &plan.plan, &choices).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let job = wait_job(addr, r.json::<proto::JobAccepted>().job_id, 40)
        .await
        .job;
    assert_eq!(
        job.exit_code,
        Some(proto::EXIT_PARTIAL),
        "{:?}",
        job.migration
    );
    let report = job.migration.unwrap();
    assert_eq!(report.tables.last().unwrap().name, "review_links");
    for t in &report.tables {
        let expect = if matches!(t.name.as_str(), "conflicts" | "source_edge" | "target_edge") {
            proto::DbMigrationState::Failed
        } else {
            proto::DbMigrationState::Succeeded
        };
        assert_eq!(t.state, expect, "{t:?}");
    }
    assert_eq!(
        dst.sql("SELECT * FROM history_rows ORDER BY seq;").await,
        src.sql("SELECT * FROM history_rows ORDER BY seq;").await
    );
    assert_eq!(
        dst.sql("SELECT * FROM review_tasks:[1, 'b'];").await,
        src.sql("SELECT * FROM review_tasks:[1, 'b'];").await
    );
    assert_eq!(
        dst.sql("SELECT VALUE value FROM review_tasks:1;").await,
        Cbor::Array(vec![Cbor::Text("target".into())])
    );
    assert_eq!(
        dst.sql("SELECT VALUE name FROM pe:1;").await,
        Cbor::Array(vec![Cbor::Text("keep".into())])
    );
    assert_eq!(
        dst.sql("SELECT VALUE seq FROM conflicts;").await,
        Cbor::Array(vec![Cbor::Int(2)])
    );
    for sql in [
        "SELECT VALUE ->review_links->review_tasks FROM review_tasks:1;",
        "SELECT VALUE ->flex_links->review_tasks FROM review_tasks:2;",
        "SELECT * FROM flex_links:ordinary;",
    ] {
        assert_eq!(dst.sql(sql).await, src.sql(sql).await);
    }
    assert_eq!(
        dst.sql("SELECT VALUE ->review_links->review_tasks FROM review_tasks:99;")
            .await,
        Cbor::Array(vec![Cbor::Array(vec![])])
    );
    assert_eq!(
        dst.sql("SELECT VALUE ->flex_links FROM review_tasks:1;")
            .await,
        dst.sql("RETURN [[flex_links:keep]];").await
    );
    assert_eq!(
        dst.sql("SELECT VALUE ->target_edge FROM review_tasks:1;")
            .await,
        dst.sql("RETURN [[target_edge:2]];").await
    );
    assert_eq!(
        dst.sql("SELECT VALUE keep FROM source_edge:2;").await,
        Cbor::Array(vec![Cbor::Bool(true)])
    );
    assert_eq!(
        dst.sql("SELECT * FROM target_edge:1, source_edge:1;").await,
        Cbor::Array(vec![])
    );
    let plan = compare(addr, &session).await;
    let r = submit(
        addr,
        &session,
        &plan.plan,
        &[("review_tasks", true), ("history_rows", false)],
    )
    .await;
    let job = wait_job(addr, r.json::<proto::JobAccepted>().job_id, 40)
        .await
        .job;
    assert_eq!(job.exit_code, Some(0), "{:?}", job.migration);
    assert_eq!(job.migration.unwrap().tables[1].skipped, 432);
    assert_eq!(
        dst.sql("SELECT * FROM review_tasks:1;").await,
        src.sql("SELECT * FROM review_tasks:1;").await
    );
    assert_eq!(
        dst.sql("SELECT VALUE value FROM review_tasks:99;").await,
        Cbor::Array(vec![Cbor::Text("keep".into())])
    );
    assert_eq!(source_users, src.sql("INFO FOR DB;").await);
    let plan = compare(addr, &session).await;
    src.sql(&format!(
        "DEFINE USER OVERWRITE reader ON DB PASSWORD '{}' ROLES EDITOR;",
        password.expose()
    ))
    .await;
    let rejected = submit(addr, &session, &plan.plan, &[("review_tasks", true)]).await;
    assert_eq!(rejected.status, 409);
    assert!(!rejected.body.contains(password.expose()));
    let audit = std::fs::read_to_string(root.join("logs/gui/agent-audit.jsonl")).unwrap();
    assert!(
        audit
            .lines()
            .any(|line| line.contains("db.migration.finish") && line.contains("partial"))
    );
    assert!(
        !audit.contains(password.expose())
            && !audit.contains(&session)
            && !audit.contains("from source")
    );
    h.shutdown().await;
    drop((src, dst));
    let _ = std::fs::remove_dir_all(&root);
}
