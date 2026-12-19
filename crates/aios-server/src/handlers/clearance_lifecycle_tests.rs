use super::*;
use aios_database::spatial::rule_check::store::CheckRunSummary;
use aios_review::integration::{CreateRuleReviewIssueParams, create_review_issue_from_finding_on};
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

fn link(id: &str, previous: Option<&str>) -> Link {
    Link {
        id_str: id.into(),
        rule_run_id: "origin".into(),
        rule_seq: Some(0),
        rule_fingerprint: "v1:abcdef0123456789abcdef01".into(),
        clearance_recheck_run: previous.map(str::to_owned),
        clearance_recheck_state: previous.map(|_| "pending".into()),
    }
}

fn record(run_id: &str, session: i32, violations: usize) -> CheckRunRecord {
    let report=serde_json::from_value(json!({
        "engine":"spatial","rule_id":"layout-001","title":"间距","discipline":"布置",
        "violation_total":violations,"truncated":false,"effective_requirement":"100 mm",
        "verdict":if violations>0 {"violated"} else {"passed"},"retained_count":violations,
        "coverage":{"unit":"items","applicable":1,"checked":1,"measured":1,"unchecked":0,"not_applicable":0,"pending":0,"reasons":{}},
        "reason_codes":[]
    })).unwrap();
    CheckRunRecord {
        run_id: run_id.into(),
        project: "CLEARANCE_TEST".into(),
        mdb: "demo".into(),
        namespace: "isolated".into(),
        status: CheckRunStatus::Completed,
        durable: true,
        precise: true,
        respect_scope: false,
        engines: vec!["spatial".into()],
        rules: Some(vec!["layout-001".into()]),
        scope: None,
        attr_refnos: None,
        bran_refno: None,
        readiness_status: readiness::ReadinessStatus::Passed,
        watermarks: vec![readiness::DbnumWatermarkSnapshot {
            dbnum: 7997,
            owner_project: "CLEARANCE_TEST".into(),
            db_type: "DESI".into(),
            initialized: true,
            applied_sesno: session,
            model_sesno: session,
            file_latest_sesno: session,
            write_status: None,
        }],
        summary: CheckRunSummary {
            geometry_coverage_version:
                aios_database::spatial::rule_check::store::GEOMETRY_COVERAGE_VERSION,
            rules_run: 1,
            rule_results: vec![report],
            total_findings: violations,
            details_complete: true,
            ..Default::default()
        },
        warnings: vec![],
        error: None,
        rule_pack_revision: 0,
        rule_pack_checksum: None,
        parent_run_id: None,
        delta_stats: None,
        created_at: "2020-01-01T00:00:00Z".into(),
        started_at: None,
        finished_at: None,
        elapsed_ms: 0,
    }
}

fn violation() -> CheckRunFinding {
    CheckRunFinding {
        evidence: None,
        exact_surface_mm: Some(30.),
        highlight_color: None,
        copy_named: false,
        margin_mm: Some(-70.),
        kind: "violation".into(),
        effective_requirement: "100 mm".into(),
        reason: None,
        run_id: "origin".into(),
        seq: 0,
        engine: "spatial".into(),
        rule_id: "layout-001".into(),
        issue: 178,
        discipline: "布置".into(),
        severity: "error".into(),
        fingerprint: link("a", None).rule_fingerprint,
        source_refno: "7997/100".into(),
        target_refno: Some("7997/200".into()),
        room_num: None,
        branch_refno: None,
        highlight_refnos: vec!["7997_100".into(), "7997_200".into()],
        measured_mm: Some(30.),
        threshold_mm: Some(100.),
        accuracy: "exact-surface".into(),
        detail: "测试管道至墙体 30 mm".into(),
        witness: None,
    }
}

#[test]
fn independent_pending_groups_and_stale_runs() {
    let tasks = [
        link("a", Some("first")),
        link("b", None),
        link("c", Some("second")),
        link("d", Some("first")),
    ];
    let groups = batches(&tasks);
    assert_eq!(groups.len(), 3);
    assert_eq!(groups[&("origin", Some("first"))].len(), 2);
    let original = record("origin", 1, 1);
    let mut later = record("later", 2, 0);
    assert!(same_request(&original, &later));
    assert!(valid_origin(&tasks[0], &original, &later, &violation()));
    later.scope = Some(vec!["7997_1".into()]);
    assert!(!same_request(&original, &later));
    later.status = CheckRunStatus::Failed;
    assert!(retry_due(&later));
    later.status = CheckRunStatus::Running;
    assert!(retry_due(&later));
    later.created_at = chrono::Utc::now().to_rfc3339();
    assert!(!retry_due(&later));
    later.status = CheckRunStatus::Cancelled;
    assert!(!retry_due(&later));
    later.summary.rule_results[0].assessment.coverage.checked = 0;
    assert!(!valid_origin(&tasks[0], &original, &later, &violation()));
    assert!(!complete_findings(&original, &[]));
    let mut bad = violation();
    bad.seq = 1;
    assert!(!valid_origin(&tasks[0], &original, &later, &bad));
    assert!(!complete_findings(
        &record("origin", 1, 2),
        &[violation(), bad]
    ));
}

async fn state(db: &Db, id: &str) -> (String, String) {
    let mut res = db
        .query("SELECT VALUE [status,clearance_recheck_state] FROM review_tasks WHERE id_str=$id")
        .bind(("id", id.to_string()))
        .await
        .unwrap()
        .check()
        .unwrap();
    let mut rows: Vec<(String, String)> = res.take(0).unwrap();
    rows.pop().unwrap()
}

async fn lifecycle(db: Db) {
    let store = RuleCheckStore::new(db.clone());
    store.apply_schema().await.unwrap();
    let review = aios_review::db::ReviewStore::from_db(db.clone());
    review.db().await.unwrap();
    let mut original = record("origin", 1, 1);
    let pack = store.get_active_rule_pack(&original.project).await.unwrap();
    original.rule_pack_checksum = Some(pack.checksum);
    original.rule_pack_revision = pack.revision;
    store.create_run(&original).await.unwrap();
    let finding = violation();
    store
        .insert_findings_batch(std::slice::from_ref(&finding))
        .await
        .unwrap();
    let params = CreateRuleReviewIssueParams {
        project_id: "CLEARANCE_TEST".into(),
        model_name: original.project.clone(),
        requester_id: "10001".into(),
        requester_name: "编制".into(),
        title: None,
        description: None,
        priority: "high".into(),
        create_waiver: false,
        waiver_reason: None,
    };
    let issue = create_review_issue_from_finding_on(&db, &finding, &params)
        .await
        .unwrap();
    let stayed = create_review_issue_from_finding_on(&db, &finding, &params)
        .await
        .unwrap();
    let id = issue.task_id;
    db.query("CREATE pe:7997_100 SET deleted=false;CREATE pe:7997_200 SET deleted=false;")
        .await
        .unwrap()
        .check()
        .unwrap();
    let mut current = original.clone();
    current.run_id = "same".into();
    current.watermarks = record("same", 2, 1).watermarks;
    store.create_run(&current).await.unwrap();
    let mut continued = finding.clone();
    continued.run_id = current.run_id.clone();
    store.insert_findings_batch(&[continued]).await.unwrap();
    let mut task = link(&id, None);
    bind_pending(&db, &[&task], &original, &current, None)
        .await
        .unwrap();
    task = link(&id, Some("same"));
    save_outcome_on(
        &db,
        &store,
        &[&task],
        &original,
        &current,
        &current.watermarks,
    )
    .await
    .unwrap();
    assert_eq!(state(&db, &id).await, ("draft".into(), "persistent".into()));
    let mut resolved = current.clone();
    resolved.run_id = "clear".into();
    resolved.summary = record("clear", 3, 0).summary;
    resolved.watermarks = record("clear", 3, 0).watermarks;
    store.create_run(&resolved).await.unwrap();
    bind_pending(&db, &[&task], &original, &resolved, Some("same"))
        .await
        .unwrap();
    let mut task = link(&id, Some("clear"));
    for mode in 0..6 {
        let mut candidate = resolved.clone();
        let mut marks = resolved.watermarks.clone();
        match mode {
            0 => candidate.rule_pack_revision += 1,
            1 => candidate.summary.details_complete = false,
            2 => marks[0].model_sesno += 1,
            3 => candidate.scope = Some(vec!["7997_1".into()]),
            4 => {
                db.query("UPDATE pe:7997_200 SET deleted=true")
                    .await
                    .unwrap()
                    .check()
                    .unwrap();
            }
            5 => {
                db.query("UPDATE pe:7997_200 SET deleted=false")
                    .await
                    .unwrap()
                    .check()
                    .unwrap();
            }
            _ => unreachable!(),
        }
        bind_pending(&db, &[&task], &original, &resolved, Some("clear"))
            .await
            .unwrap();
        save_outcome_on(&db, &store, &[&task], &original, &candidate, &marks)
            .await
            .unwrap();
        let expected = if mode == 5 {
            "pending_confirmation"
        } else {
            "uncheckable"
        };
        assert_eq!(
            state(&db, &id).await,
            ("draft".into(), expected.into()),
            "mode {mode}"
        );
    }
    let mut other = db
        .query("SELECT VALUE clearance_recheck_run IS NONE FROM review_tasks WHERE id_str=$id")
        .bind(("id", stayed.task_id))
        .await
        .unwrap()
        .check()
        .unwrap();
    assert_eq!(other.take::<Vec<bool>>(0).unwrap(), [true]);
    db.query("UPDATE review_tasks SET checker_id='10002',approver_id='10003' WHERE id_str=$id")
        .bind(("id", id.clone()))
        .await
        .unwrap()
        .check()
        .unwrap();
    let app = aios_review::router_with_store::<()>(review);
    let call = |actor: &'static str,
                role: &'static str,
                path: String,
                payload: Value,
                expected: StatusCode| {
        let app = app.clone();
        async move {
            let (token, _) = aios_review::auth::create_token(
                "CLEARANCE_TEST",
                actor,
                None,
                Some(role),
                Some("internal"),
            )
            .unwrap();
            let request = Request::post(path.clone())
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            let code = response.status();
            let body = axum::body::to_bytes(response.into_body(), 65536)
                .await
                .unwrap();
            let content: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(code, expected, "{path} {content}");
            content
        }
    };
    let submit = format!("/api/review/tasks/{id}/submit");
    let approve = format!("/api/review/tasks/{id}/approve");
    let note = json!({"comment":"人工核对测试"});
    let annotation = |action: &str| {
        json!({"taskId":id,"formId":issue.form_id,
        "annotationId":format!("ann-{}",finding.fingerprint),"annotationType":"text","action":action,"note":"核对复核批次及模型"})
    };
    let apply = "/api/review/annotation-states/apply";
    call(
        "10001",
        "sj",
        submit.clone(),
        note.clone(),
        StatusCode::CONFLICT,
    )
    .await;
    call(
        "10001",
        "sj",
        apply.into(),
        annotation("fixed"),
        StatusCode::OK,
    )
    .await;
    call("10001", "sj", submit.clone(), note.clone(), StatusCode::OK).await;
    call(
        "10002",
        "jd",
        submit.clone(),
        note.clone(),
        StatusCode::CONFLICT,
    )
    .await;
    let accepted = call(
        "10002",
        "jd",
        apply.into(),
        annotation("agree"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(accepted["state"]["decisionStatus"], "agreed");
    call("10002", "jd", submit.clone(), note.clone(), StatusCode::OK).await;
    call("10003", "sh", submit, note.clone(), StatusCode::OK).await;
    call(
        "10001",
        "pz",
        approve.clone(),
        note.clone(),
        StatusCode::FORBIDDEN,
    )
    .await;
    call("10003", "pz", approve, note, StatusCode::OK).await;
    task.clearance_recheck_state = Some("pending".into());
    persist_outcome(&db, &task, &resolved, RecheckState::Persistent)
        .await
        .unwrap();
    bind_pending(&db, &[&task], &original, &current, Some("clear"))
        .await
        .unwrap();
    assert_eq!(
        state(&db, &id).await,
        ("approved".into(), "pending_confirmation".into())
    );
    println!(
        "CLEARANCE_LIFECYCLE persistent changed_rule missing_details stale_watermark changed_scope deleted pending_confirmation forbidden approved late_result_ignored"
    );
}

#[tokio::test]
async fn durable_evidence_gate_and_approval_on_injected_store() {
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("isolated").use_db("clearance").await.unwrap();
    lifecycle(db).await;
}

#[tokio::test]
#[ignore = "须设置独立的本地 RocksDB 测试实例和一次性登录信息"]
async fn isolated_clearance_lifecycle() {
    let port = std::env::var("CLEARANCE_ISOLATED_PORT")
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let url = format!("ws://{}:{port}", std::net::Ipv4Addr::LOCALHOST);
    let db = surrealdb::engine::any::connect(url.as_str()).await.unwrap();
    let user = std::env::var("CLEARANCE_ISOLATED_USER").unwrap();
    let pass = std::env::var("CLEARANCE_ISOLATED_PASS").unwrap();
    db.signin(surrealdb::opt::auth::Root {
        username: &user,
        password: &pass,
    })
    .await
    .unwrap();
    let namespace = format!(
        "isolated_clearance_{}",
        chrono::Utc::now().timestamp_micros()
    );
    db.use_ns(&namespace).use_db("clearance").await.unwrap();
    lifecycle(db.clone()).await;
    if let Some(path) = std::env::var_os("CLEARANCE_ISOLATED_BRIDGE") {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let file = std::path::PathBuf::from(path);
        let port = listener.local_addr().unwrap().port();
        std::fs::write(
            &file,
            json!({"port":port,"namespace":namespace}).to_string(),
        )
        .unwrap();
        let app = aios_review::router_with_store::<()>(aios_review::db::ReviewStore::from_db(db));
        let done = async move {
            for _ in 0..3000 {
                if !file.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        axum::serve(listener, app)
            .with_graceful_shutdown(done)
            .await
            .unwrap();
    }
}
