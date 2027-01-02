//! 迁移走与网页相同的鉴权、站点路由和任务 API。真库测试仅创建本机临时内存库。
use super::*;
use deploy_agent::db_access::{self, Auth, DbTarget};
use deploy_agent::proto::paths::{
    DB_MIGRATION_COMPARE as COMPARE, DB_MIGRATION_CONNECT as CONNECT,
    DB_MIGRATION_DISCONNECT as DISCONNECT, DB_MIGRATION_PREFLIGHT as CHECK,
    DB_MIGRATION_START as START, DB_MIGRATION_VERIFY as VERIFY,
};
use deploy_agent::surreal_cbor::{Cbor, RpcReply};
use serde_json::json;

async fn compare(addr: SocketAddr, session: &str) -> proto::DbMigrationPlan {
    let r = post(addr, COMPARE, &json!({"session": session}).to_string()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    r.json()
}

fn choices(plan: &proto::DbMigrationPlan, names: &[&str]) -> serde_json::Value {
    let tables:Vec<_>=plan.tables.iter().filter(|t|t.eligible).map(|t|json!({"name":t.name,"action":if !names.contains(&t.name.as_str()){"skip"}else if t.target.is_some(){"clear_import"}else{"create_import"}})).collect();
    json!(tables)
}
async fn submit(
    addr: SocketAddr,
    session: &str,
    plan: &proto::DbMigrationPlan,
    names: &[&str],
) -> Resp {
    let tables = choices(plan, names);
    let mut body = json!({"session":session,"plan":plan.plan,"tables":tables});
    let result = post(addr, CHECK, &body.to_string()).await;
    if result.status != 200 {
        return result;
    }
    let checked = result.json::<proto::DbMigrationChecked>();
    assert!(checked.blocked.is_empty(), "{:?}", checked.blocked);
    body["preflight"] = json!(checked.preflight);
    body["backup_and_paused"] = json!(true);
    body["confirm"] = json!(true);
    post(addr, START, &body.to_string()).await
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
    for path in [CONNECT, COMPARE, CHECK, START, VERIFY, DISCONNECT] {
        assert_eq!(
            call(addr, "POST", path, None, Some("{}"), None)
                .await
                .status,
            401
        );
        assert_eq!(get(addr, path).await.status, 405);
    }
    assert!(
        get(addr, "/v1/info")
            .await
            .json::<proto::AgentInfo>()
            .caps
            .iter()
            .any(|c| c == proto::CAP_DB_MIGRATION_VERIFY)
    );
    assert_eq!(
        post(addr, VERIFY, r#"{"job_id":123,"tables":[]}"#)
            .await
            .status,
        400
    );
    assert_eq!(post(addr, VERIFY, r#"{"job_id":123}"#).await.status, 404);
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
            post(addr,CHECK,&json!({"session":session,"plan":plan.plan,"tables":[{"name":name,"action":"clear_import"}]}).to_string())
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
        post(addr,CHECK,&json!({"session":session,"plan":plan.plan,"tables":[{"name":"review_tasks","action":"skip"},{"name":"review_tasks","action":"create_import"}]}).to_string()).await.status,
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
    let other_choices = ["datacenter_version"];
    let choices = ["review_tasks"];
    assert_eq!(submit(addr, &session, &plan, &choices).await.status, 409);
    let r = submit(addr, &session, &next, &choices).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json::<proto::JobAccepted>().job_id;
    let busy = submit(addr, &other, &concurrent_plan, &other_choices).await;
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
    assert_eq!(
        post(addr, VERIFY, &json!({"job_id":id}).to_string())
            .await
            .status,
        409
    );
    let copied = cancelled.migration.unwrap().tables[0].inserted;
    assert!((1..401).contains(&copied));
    let other_job = submit(addr, &other, &concurrent_plan, &other_choices).await;
    assert_eq!(other_job.status, 202, "{}", other_job.body);
    let other_id = other_job.json::<proto::JobAccepted>().job_id;
    assert_eq!(
        wait_job(addr, other_id, 5).await.job.exit_code,
        Some(proto::EXIT_PARTIAL)
    );
    assert_eq!(submit(addr, &session, &next, &choices).await.status, 409);
    let retry = compare(addr, &session).await;
    let id = submit(addr, &session, &retry, &choices)
        .await
        .json::<proto::JobAccepted>()
        .job_id;
    let done = wait_job(addr, id, 5).await.job;
    assert_eq!(done.exit_code, Some(proto::EXIT_PARTIAL));
    let t = &done.migration.as_ref().unwrap().tables[0];
    assert_eq!(t.cleared, Some(copied));
    assert_eq!((t.inserted, t.skipped, t.replaced), (401, 0, 0));
    let request = json!({"session":session}).to_string();
    assert_eq!(post(addr, DISCONNECT, &request).await.status, 200);
    assert_eq!(post(addr, COMPARE, &request).await.status, 409);
    let sample = verify_job(addr, id).await;
    assert!(!sample.passed && sample.matched == 1 && sample.apis.is_empty());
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
    assert_eq!(finished["result"], "partial");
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
        let r = post(
            h.local_addr(),
            START,
            &json!({"session":"invalid","plan":"invalid","tables":[],"confirm":true}).to_string(),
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
async fn migration_real_surreal_typed_records_edges_clear_and_schema_drift() {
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
    assert_eq!(submit(addr, &session, &plan, &["notes"]).await.status, 409);
    let plan = compare(addr, &session).await;
    assert_eq!(
        submit(addr, &session, &plan, &["review_tasks"])
            .await
            .status,
        409
    );
    // A relationship can be cleared without deleting either endpoint.
    // The source also requires review_tasks:2 in the unselected target.
    let missing = submit(addr, &session, &plan, &["review_links"]).await;
    assert_eq!(missing.status, 409, "{}", missing.body);
    dst.sql("CREATE review_tasks:2 SET value='kept endpoint';")
        .await;
    let plan = compare(addr, &session).await;
    let before = dst.sql("SELECT * FROM review_tasks;").await;
    let edges = submit(addr, &session, &plan, &["review_links"]).await;
    assert_eq!(edges.status, 202, "{}", edges.body);
    let edge_job = wait_job(addr, edges.json::<proto::JobAccepted>().job_id, 35)
        .await
        .job;
    let report = edge_job.migration.unwrap();
    assert_eq!(
        report.tables[0].state,
        proto::DbMigrationState::Succeeded,
        "{report:?}"
    );
    assert_eq!(dst.sql("SELECT * FROM review_tasks;").await, before);
    let plan = compare(addr, &session).await;
    let choices = [
        "review_links",
        "review_tasks",
        "conflicts",
        "flex_links",
        "history_rows",
        "datacenter_delete",
        "source_edge",
        "target_edge",
        "missing_full",
        "missing_edge",
        "missing_index",
    ];
    let r = submit(addr, &session, &plan, &choices).await;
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
    for t in &report.tables {
        assert_eq!(t.state, proto::DbMigrationState::Succeeded, "{report:?}");
    }
    assert_eq!(
        dst.sql("INFO FOR TABLE missing_index;").await,
        src.sql("INFO FOR TABLE missing_index;").await
    );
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
        Cbor::Array(vec![Cbor::Text("from source".into())])
    );
    assert_eq!(
        dst.sql("SELECT VALUE name FROM pe:1;").await,
        Cbor::Array(vec![Cbor::Text("keep".into())])
    );
    assert_eq!(
        dst.sql("SELECT VALUE seq FROM conflicts ORDER BY seq;")
            .await,
        Cbor::Array(vec![Cbor::Int(1), Cbor::Int(2)])
    );
    for sql in [
        "SELECT VALUE ->review_links->review_tasks FROM review_tasks:1;",
        "SELECT VALUE ->flex_links->review_tasks FROM review_tasks:2;",
        "SELECT * FROM flex_links:ordinary;",
    ] {
        assert_eq!(dst.sql(sql).await, src.sql(sql).await);
    }
    assert_eq!(
        dst.sql("SELECT * FROM review_tasks:99, flex_links:keep;")
            .await,
        Cbor::Array(vec![])
    );
    assert_eq!(
        dst.sql("SELECT * FROM source_edge, target_edge;").await,
        src.sql("SELECT * FROM source_edge, target_edge;").await
    );
    assert_eq!(source_users, src.sql("INFO FOR DB;").await);
    let plan = compare(addr, &session).await;
    src.sql(&format!(
        "DEFINE USER OVERWRITE reader ON DB PASSWORD '{}' ROLES EDITOR;",
        password.expose()
    ))
    .await;
    let rejected = submit(addr, &session, &plan, &["review_tasks"]).await;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "需要 SURREAL_BIN，仅两个本地临时库"]
async fn migration_real_empty_target_constraints_attachment_and_consent() {
    let root = temp_root("migration-files");
    let src = MemoryDb::start(&root, "project").await;
    let dst = MemoryDb::start(&root, "project").await;
    let password = Token::generate().unwrap();
    src.sql(&format!(
        "DEFINE USER reader ON DB PASSWORD '{}' ROLES VIEWER;",
        password.expose()
    ))
    .await;
    src.sql("DEFINE TABLE review_forms SCHEMALESS;
        DEFINE INDEX idx_id ON review_forms FIELDS form_id UNIQUE;
        DEFINE TABLE review_workflow_history SCHEMAFULL;
        DEFINE FIELD task_id ON review_workflow_history TYPE string;
        DEFINE FIELD tags ON review_workflow_history TYPE array<string>;
        DEFINE FIELD seq ON review_workflow_history TYPE int DEFAULT 0 ASSERT $value >= 0;
        DEFINE FIELD stamp ON review_workflow_history TYPE option<datetime> DEFAULT time::now();
        DEFINE INDEX idx_task ON review_workflow_history FIELDS task_id;
        DEFINE TABLE reviews TYPE RELATION FROM review_forms TO review_workflow_history;
        CREATE review_forms:a SET form_id='a';
        CREATE review_workflow_history:b SET task_id='b', tags=['tag'];
        RELATE review_forms:a->reviews:edge->review_workflow_history:b;
        CREATE review_attachment:one SET file_id='att-a', file_ext='.pdf',file_size=9,download_url='/files/review_attachments/att-a.pdf';
        CREATE review_tasks:one SET attachments=[{url:'/files/review_attachments/att-a.pdf',size:9},{url:'/files/review_attachments/att-b.pdf'}];
        DEFINE TABLE existing;
        DEFINE TABLE empty;
        CREATE existing:one SET n=42;
        CREATE pe:1 SET noun='EQUI';
        CREATE room_relate:1;CREATE queue_control:q;").await;
    dst.sql("CREATE existing:old SET n=7; DEFINE TABLE empty; CREATE pe:1 SET noun='EQUI',name='keep'; CREATE room_relate:42; CREATE queue_control:r;").await;
    let keep = dst
        .sql("SELECT * FROM pe, room_relate, queue_control;")
        .await;
    let inbox = root.join("run/gui/migration-import/review_attachments");
    let target = root.join("work/backend/assets/attachments_v2");
    std::fs::create_dir_all(&inbox).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    let config = root.join("work/backend/DbOption.toml");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str("\n[review_attachments]\ndir='attachments_v2'\n");
    std::fs::write(&config, text).unwrap();
    for dir in [&inbox, &target] {
        std::fs::write(dir.join("att-b.pdf"), b"%PDF-same").unwrap();
    }
    let (h, _script) = start_scripted(&root).await;
    let addr = h.local_addr();
    let connected=post(addr,CONNECT,&json!({"host":std::net::Ipv4Addr::LOCALHOST.to_string(),"port":src.port,"ns":"sandbox","db":"project","user":"reader","password":password.expose()}).to_string()).await;
    let session = connected.json::<proto::DbMigrationConnected>().session;
    let plan = compare(addr, &session).await;
    let chosen = [
        "existing",
        "empty",
        "review_tasks",
        "review_forms",
        "review_workflow_history",
        "review_attachment",
        "reviews",
    ];
    for name in chosen {
        assert!(row(&plan, name).eligible, "{:?}", row(&plan, name));
    }
    let mut input = json!({"session":session,"plan":plan.plan,"tables":choices(&plan,&chosen)});
    let legacy = json!({"session":session,"plan":plan.plan,"tables":[{"name":"existing","replace":true}],"confirm":true});
    assert_ne!(post(addr, START, &legacy.to_string()).await.status, 202);
    let mut wrong = input.clone();
    wrong["tables"][0]["action"] = json!("clear_import");
    if input["tables"][0]["action"] == "clear_import" {
        wrong["tables"][0]["action"] = json!("create_import");
    }
    assert_eq!(post(addr, CHECK, &wrong.to_string()).await.status, 409);
    let first = post(addr, CHECK, &input.to_string()).await;
    assert_eq!(first.status, 200, "{}", first.body);
    assert!(first.json::<proto::DbMigrationChecked>().blocked[0].contains("att-a"));
    std::fs::write(inbox.join("att-a.pdf"), b"%PDF-good").unwrap();
    std::fs::write(target.join("att-a.pdf"), b"%PDF-diff").unwrap();
    let conflict = post(addr, CHECK, &input.to_string()).await;
    assert!(conflict.json::<proto::DbMigrationChecked>().blocked[0].contains("同名"));
    assert_eq!(
        std::fs::read(target.join("att-a.pdf")).unwrap(),
        b"%PDF-diff"
    );
    std::fs::remove_file(target.join("att-a.pdf")).unwrap();
    let ready = post(addr, CHECK, &input.to_string())
        .await
        .json::<proto::DbMigrationChecked>();
    assert_eq!((ready.files, ready.reuse, ready.bytes), (2, 1, 9));
    input["preflight"] = json!(ready.preflight);
    input["confirm"] = json!(true);
    assert_eq!(post(addr, START, &input.to_string()).await.status, 409);
    input["backup_and_paused"] = json!(true);
    std::fs::write(inbox.join("att-a.pdf"), b"%PDF-more").unwrap();
    assert_eq!(post(addr, START, &input.to_string()).await.status, 409);
    assert_eq!(
        dst.sql("SELECT VALUE n FROM existing:old;").await,
        Cbor::Array(vec![Cbor::Int(7)])
    );
    dst.sql("CREATE existing:late SET n=8;").await;
    assert_eq!(submit(addr, &session, &plan, &chosen).await.status, 409);
    let plan = compare(addr, &session).await;
    let accepted = submit(addr, &session, &plan, &chosen).await;
    assert_eq!(accepted.status, 202, "{}", accepted.body);
    let job = wait_job(addr, accepted.json::<proto::JobAccepted>().job_id, 45)
        .await
        .job;
    assert_eq!(job.exit_code, Some(0), "{:?}", job.migration);
    let report = job.migration.unwrap();
    assert_eq!(report.files, ["att-a.pdf"]);
    assert_eq!(
        std::fs::read(target.join("att-a.pdf")).unwrap(),
        b"%PDF-more"
    );
    assert_eq!(
        keep,
        dst.sql("SELECT * FROM pe, room_relate, queue_control;")
            .await
    );
    assert_eq!(
        report
            .tables
            .iter()
            .find(|t| t.name == "existing")
            .unwrap()
            .cleared,
        Some(2)
    );
    assert_eq!(
        report
            .tables
            .iter()
            .find(|t| t.name == "empty")
            .unwrap()
            .cleared,
        Some(0)
    );
    for n in chosen {
        for q in [
            format!("SELECT * FROM {n};"),
            format!("INFO FOR TABLE {n};"),
        ] {
            assert_eq!(dst.sql(&q).await, src.sql(&q).await, "{q}");
        }
    }
    dst.sql("CREATE existing:extra SET n=5; CREATE empty:obsolete;")
        .await;
    let plan = compare(addr, &session).await;
    let r = submit(addr, &session, &plan, &["empty"]).await;
    let job = wait_job(addr, r.json::<proto::JobAccepted>().job_id, 20)
        .await
        .job;
    assert_eq!(job.exit_code, Some(proto::EXIT_PARTIAL));
    assert_eq!(
        dst.sql("SELECT VALUE n FROM existing:extra;").await,
        Cbor::Array(vec![Cbor::Int(5)])
    );
    assert_eq!(dst.sql("SELECT * FROM empty;").await, Cbor::Array(vec![]));
    h.shutdown().await;
    drop((src, dst));
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "需要 SURREAL_BIN，使用仓库实际校审 DDL 和两个隔离的本机库"]
async fn migration_real_production_review_schema_and_protected_ams() {
    let root = temp_root("migration-review-ddl");
    let src = MemoryDb::start(&root, "project").await;
    let dst = MemoryDb::start(&root, "project").await;
    let password = Token::generate().unwrap();
    src.sql(&format!(
        "DEFINE USER reader ON DB PASSWORD '{}' ROLES VIEWER;",
        password.expose()
    ))
    .await;
    src.sql(include_str!(
        "../../../../../rs_surreal/review/review_tables.surql"
    ))
    .await;
    src.sql(
        "CREATE review_forms:form SET form_id='test-form';
             CREATE review_tasks:task SET form_id='test-form', status='open';
             CREATE review_records:issue SET form_id='test-form',task_id='task';
             CREATE review_workflow_history:step SET task_id='task',node='review',action='open';
             CREATE inst_info:old;CREATE storage_version:current SET version=1;",
    )
    .await;
    dst.sql("CREATE pe:1 SET noun='PIPE';CREATE inst_info:new;CREATE storage_version:current SET version=2;").await;
    let protected = "SELECT * FROM pe,inst_info,storage_version;";
    let before = dst.sql(protected).await;
    let (h, _script) = start_scripted(&root).await;
    let addr = h.local_addr();
    let input = json!({"host":std::net::Ipv4Addr::LOCALHOST.to_string(),"port":src.port,
        "ns":"sandbox","db":"project","user":"reader","password":password.expose()});
    let session = post(addr, CONNECT, &input.to_string())
        .await
        .json::<proto::DbMigrationConnected>()
        .session;
    let plan = compare(addr, &session).await;
    let review: Vec<_> = plan
        .tables
        .iter()
        .filter(|t| t.name.starts_with("review_"))
        .map(|t| {
            assert!(t.eligible && t.selected && t.target.is_none(), "{t:?}");
            t.name.as_str()
        })
        .collect();
    assert_eq!(review.len(), 10);
    let accepted = submit(addr, &session, &plan, &review).await;
    assert_eq!(accepted.status, 202, "{}", accepted.body);
    let job = wait_job(addr, accepted.json::<proto::JobAccepted>().job_id, 60)
        .await
        .job;
    assert_eq!(job.exit_code, Some(0), "{:?}", job.migration);
    for name in review {
        for q in [
            format!("INFO FOR TABLE {name};"),
            format!("SELECT * FROM {name};"),
        ] {
            assert_eq!(src.sql(&q).await, dst.sql(&q).await, "{name}");
        }
    }
    assert_eq!(before, dst.sql(protected).await);
    h.shutdown().await;
    drop((src, dst));
    let _ = std::fs::remove_dir_all(root);
}

// 本机只读接口替身：确认请求确实发到了站点端口，不得转发代理凭据。
async fn hole_server(
    replies: Vec<(&'static str, u16, Vec<u8>)>,
) -> (u16, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        for (path, status, body) in replies {
            let (mut socket, _) = tokio::time::timeout(Duration::from_secs(20), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") && request.len() < 8192 {
                request.push(socket.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with(&format!("GET {path} HTTP/1.1\r\n")));
            assert!(!request.to_lowercase().contains("authorization"));
            let mime = if path == "/get_hole_record" {
                "application/zip"
            } else {
                "text/plain; charset=utf-8"
            };
            let head = format!(
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nContent-Type: {mime}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(&body).await.unwrap();
        }
    });
    (port, task)
}

fn record_zip_with(data: &str) -> Vec<u8> {
    use std::io::{Cursor, Write};
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        "hole_record_data.json",
        zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated),
    )
    .unwrap();
    zip.write_all(
        json!([{"_key":"record-A","type":"HOLE","data":data,"code":"original"}])
            .to_string()
            .as_bytes(),
    )
    .unwrap();
    zip.finish().unwrap().into_inner()
}

fn record_zip() -> Vec<u8> {
    record_zip_with("classified-body")
}

async fn verify_job(addr: SocketAddr, id: u64) -> proto::DbMigrationAcceptance {
    let resp = post(addr, VERIFY, &json!({"job_id":id}).to_string()).await;
    assert_eq!(resp.status, 200, "{}", resp.body);
    let job = resp.json::<proto::JobDetail>().job;
    assert_eq!(job.id, id);
    let check = job.migration_acceptance.unwrap();
    assert_ne!(check.checked_at, "");
    assert!(!resp.body.contains("classified-body"));
    check
}

async fn with_hole_port(root: &PathBuf, port: u16) -> AgentHandle {
    let script = Script::default();
    let h = start_agent(test_config(root), Box::new(ScriptedBackend(script.clone())))
        .await
        .unwrap();
    let mut state = stack_state(true);
    let rs = state
        .services
        .iter_mut()
        .find(|s| s.svc == SvcName::RsServer)
        .unwrap();
    rs.port = port;
    rs.state = SvcState::Ok;
    rs.ours = true;
    script.push(BackendEvent::Snapshot(Box::new(state)));
    wait_ready(h.local_addr()).await;
    h
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "需要 SURREAL_BIN，两个临时库和动态端口的本机孔洞接口"]
async fn migration_real_verification_recounts_and_checks_both_hole_apis_after_disconnect() {
    let root = temp_root("migration-verify");
    let src = MemoryDb::start(&root, "project").await;
    let dst = MemoryDb::start(&root, "project").await;
    let password = Token::generate().unwrap();
    src.sql(&format!(
        "DEFINE USER reader ON DB PASSWORD '{}' ROLES VIEWER;
        DEFINE TABLE empty_table; CREATE hole_data:one SET _key='hole-A', Code='X';
        CREATE HOLE_RECORD:⟨record-A⟩ SET type='HOLE', data='classified-body';
        CREATE history_rows:1 SET seq=1; CREATE pe:1 SET noun='PIPE';",
        password.expose()
    ))
    .await;
    dst.sql("CREATE hole_data:two SET _key='old', Code='Y'; CREATE only_target:1;")
        .await;
    let all = "/get_hole_data_all";
    let archive = "/get_hole_record";
    let good = br#"[{"_key":"hole-A","Code":"X"}]"#.to_vec();
    let mut replies = vec![];
    for (code, body, zip) in [
        (200, good.clone(), record_zip()),
        (200, good.clone(), record_zip()),
        (
            200,
            br#"[{"_key":"stale","Code":"X"}]"#.to_vec(),
            record_zip(),
        ),
        (200, good.clone(), b"PK-not-a-zip".to_vec()),
        (200, good.clone(), record_zip_with("stale-content")),
        (
            200,
            br#"[{"_key":"hole-A","Code":"stale"}]"#.to_vec(),
            record_zip(),
        ),
        (
            200,
            br#"{"error":"classified-body"}"#.to_vec(),
            record_zip(),
        ),
        (503, b"classified-body".to_vec(), record_zip()),
        (200, b"[]".to_vec(), record_zip()),
        (200, good.clone(), record_zip()),
    ] {
        replies.extend([(archive, 200, zip), (all, code, body)]);
    }
    let (port, server) = hole_server(replies).await;
    let h = with_hole_port(&root, port).await;
    let addr = h.local_addr();
    let args = json!({"host":std::net::Ipv4Addr::LOCALHOST.to_string(),"port":src.port,"ns":"sandbox","db":"project","user":"reader","password":password.expose()});
    let session = post(addr, CONNECT, &args.to_string())
        .await
        .json::<proto::DbMigrationConnected>()
        .session;
    let plan = compare(addr, &session).await;
    let r = submit(
        addr,
        &session,
        &plan,
        &["hole_data", "HOLE_RECORD", "empty_table", "history_rows"],
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json::<proto::JobAccepted>().job_id;
    let done = wait_job(addr, id, 25).await.job;
    assert_eq!(done.exit_code, Some(0), "{done:?}");
    assert!(done.migration_acceptance.is_none());
    assert!(done.message.contains("已写入") && !done.message.contains("已完成"));
    assert_eq!(
        post(addr, DISCONNECT, &json!({"session":session}).to_string())
            .await
            .status,
        200
    );
    drop(src);
    let viewer = dst.sql("INFO FOR DB;").await;
    let first = verify_job(addr, id).await;
    assert!(first.passed, "{first:?}");
    assert_eq!((first.matched, first.expected), (4, 4));
    assert_eq!(first.apis.len(), 2);
    assert!(
        first
            .apis
            .iter()
            .all(|a| a.passed && a.rows == Some(1) && a.status == Some(200))
    );
    assert_eq!(dst.sql("INFO FOR DB;").await, viewer);
    h.shutdown().await;
    let h = with_hole_port(&root, port).await;
    let addr = h.local_addr();
    assert_eq!(
        wait_job(addr, id, 2).await.job.migration_acceptance,
        Some(first)
    );
    let list = get(addr, "/v1/jobs").await.json::<proto::JobList>();
    let summary = list.jobs[0].migration_acceptance.as_ref().unwrap();
    assert!(summary.passed && summary.tables.is_empty() && summary.apis.is_empty());
    dst.sql("REMOVE TABLE empty_table; CREATE history_rows:2 SET seq=2;")
        .await;
    let mismatch = verify_job(addr, id).await;
    assert!(!mismatch.passed);
    assert_eq!(mismatch.matched, 2);
    assert!(
        mismatch
            .tables
            .iter()
            .any(|t| t.name == "empty_table" && !t.passed && t.actual.is_none())
    );
    assert!(
        mismatch
            .tables
            .iter()
            .any(|t| t.name == "history_rows" && !t.passed && t.actual == Some(2))
    );
    assert!(mismatch.apis.iter().all(|a| a.passed));
    assert_eq!(
        wait_job(addr, id, 2).await.job.migration_acceptance,
        Some(mismatch)
    );
    dst.sql("DEFINE TABLE empty_table; DELETE history_rows:2;")
        .await;
    for (idx, status, rows) in [
        (0, 200, Some(1)),
        (1, 200, None),
        (1, 200, Some(1)),
        (0, 200, Some(1)),
        (0, 200, None),
        (0, 503, None),
        (0, 200, Some(0)),
    ] {
        let check = verify_job(addr, id).await;
        assert!(
            !check.passed && check.matched == 4 && !check.apis[idx].passed,
            "{check:?}"
        );
        assert_eq!(
            (check.apis[idx].status, check.apis[idx].rows),
            (Some(status), rows)
        );
    }
    assert!(verify_job(addr, id).await.passed);
    server.await.unwrap();
    let offline = verify_job(addr, id).await;
    assert!(!offline.passed && offline.apis.iter().all(|a| a.status.is_none()));
    let opt = root.join("work/backend/DbOption.toml");
    let config = std::fs::read_to_string(&opt).unwrap();
    std::fs::write(&opt, config.replace("'project'", "'other'")).unwrap();
    let changed = verify_job(addr, id).await;
    assert!(!changed.passed && changed.message.contains("目标库已改变") && changed.apis.is_empty());
    let audit = std::fs::read_to_string(root.join("logs/gui/agent-audit.jsonl")).unwrap();
    assert!(
        audit.contains("db.migration.verify")
            && audit.contains("passed")
            && audit.contains("failed")
    );
    for secret in [
        "classified-body",
        "hole-A",
        "record-A",
        password.expose(),
        &session,
    ] {
        assert!(!audit.contains(secret));
    }
    h.shutdown().await;
    drop(dst);
    std::fs::remove_dir_all(root).unwrap();
}
