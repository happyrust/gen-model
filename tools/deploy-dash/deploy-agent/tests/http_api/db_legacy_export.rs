use super::*;
use deploy_agent::proto::paths::{
    DB_LEGACY_EXPORT_CANCEL as CANCEL, DB_LEGACY_EXPORT_PREVIEW as PREVIEW,
    DB_LEGACY_EXPORT_PROGRESS as PROGRESS, DB_LEGACY_EXPORT_START as START,
};
use serde_json::json;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_export_requires_preview_confirmation_and_exclusive_ownership() {
    let root = temp_root("legacy-export");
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
            .any(|cap| cap == proto::CAP_DB_LEGACY_EXPORT)
    );
    for path in [PREVIEW, START, CANCEL] {
        assert_eq!(
            call(addr, "POST", path, None, Some("{}"), None)
                .await
                .status,
            401
        );
        assert_eq!(get(addr, path).await.status, 405);
    }
    assert_eq!(
        call(addr, "GET", PROGRESS, None, None, None).await.status,
        401
    );
    assert_eq!(post(addr, PROGRESS, "{}").await.status, 405);

    for bad in [
        r#"{"mode":"incremental"}"#,
        r#"{"mode":"full","sql":"RETURN 1"}"#,
    ] {
        assert_eq!(post(addr, PREVIEW, bad).await.status, 400);
    }
    let plan = post(addr, PREVIEW, "{}")
        .await
        .json::<proto::DbLegacyExportPlan>();
    assert!(plan.tables.iter().any(|r| r.name == "pe"));
    assert_ne!(plan.source, plan.target);
    assert!(!plan.trial);
    let mut body = json!({"plan":plan.plan,"confirm":true,"confirm_cleanup":true,"writes_paused":true,"backup_confirmed":true});
    for field in [
        "confirm",
        "confirm_cleanup",
        "writes_paused",
        "backup_confirmed",
    ] {
        body[field] = json!(false);
        assert_eq!(post(addr, START, &body.to_string()).await.status, 409);
        body[field] = json!(true);
    }
    let mut old = body.clone();
    old["tables"] = json!(["pe"]);
    assert_eq!(post(addr, START, &old.to_string()).await.status, 400);
    let again = post(addr, PREVIEW, "{}")
        .await
        .json::<proto::DbLegacyExportPlan>();
    assert_eq!(post(addr, START, &body.to_string()).await.status, 409);
    body["plan"] = json!(again.plan);
    let request = body.to_string();
    let accepted = post(addr, START, &request).await;
    assert_eq!(accepted.status, 202, "{}", accepted.body);
    let job = accepted.json::<proto::JobAccepted>();
    assert_eq!(job.job.kind, proto::JobKindName::DbLegacyExport);
    assert_eq!(post(addr, START, &request).await.status, 409);
    let path = format!("{PROGRESS}?job_id={}", job.job_id);
    let status = get(addr, &path).await.json::<serde_json::Value>();
    assert_eq!(status["progress"]["trial"], false);
    assert_eq!(status["progress"]["state"], "running");
    assert_eq!(
        post(addr, CANCEL, &json!({"job_id":job.job_id}).to_string())
            .await
            .status,
        409
    );
    assert_eq!(
        post(
            addr,
            CANCEL,
            &json!({"job_id":job.job_id,"confirm":true}).to_string()
        )
        .await
        .status,
        200
    );
    for _ in 0..50 {
        let status = get(addr, &path).await.json::<serde_json::Value>();
        if status["progress"]["state"] == "cancelled" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        get(addr, &path).await.json::<serde_json::Value>()["progress"]["state"],
        "cancelled"
    );
    assert_eq!(post(addr, START, &request).await.status, 409);
    h.shutdown().await;
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_export_honors_write_disable() {
    let root = temp_root("legacy-disabled");
    let mut cfg = test_config(&root);
    cfg.db_write = false;
    let h = start_mock_with(cfg, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();
    let p = post(addr, PREVIEW, "{}")
        .await
        .json::<proto::DbLegacyExportPlan>();
    assert!(!p.writable);
    assert_eq!(
        post(
            addr,
            START,
            &json!({"plan":p.plan, "confirm":true}).to_string()
        )
        .await
        .status,
        403
    );
    assert_eq!(
        post(addr, CANCEL, r#"{"job_id":1,"confirm":true}"#)
            .await
            .status,
        403
    );
    h.shutdown().await;
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn read_only_site_rejects_legacy_export_before_consuming_a_plan() {
    let root = temp_root("legacy-watch");
    let h = start_agent(
        test_config(&root),
        Box::new(ReadOnlyBackend(Script::default())),
    )
    .await
    .unwrap();
    let response = post(
        h.local_addr(),
        START,
        r#"{"plan":"unknown","confirm":true}"#,
    )
    .await;
    assert_eq!(response.status, 403);
    assert_eq!(response.error(), "not_supported");
    h.shutdown().await;
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "需要 SURREAL_BIN，临时启动独立的本地内存库"]
async fn legacy_export_http_round_trip_with_old_reader_queries() {
    use deploy_agent::surreal_cbor::{Cbor, parse_literal};
    let root = temp_root("legacy-http-live");
    let old_root = temp_root("legacy-http-dst");
    let src = super::db_migration::MemoryDb::start(&root, "legacy_http").await;
    let db = super::db_migration::MemoryDb::start(&old_root, "legacy_http").await;
    let pass = Token::generate().unwrap();
    db.sql(&format!(
        "DEFINE USER importer ON DB PASSWORD '{}' ROLES OWNER;",
        pass.expose()
    ))
    .await;
    let target = json!({"host":std::net::Ipv4Addr::LOCALHOST.to_string(),"port":db.port,"db":"legacy_http",
        "ns":"sandbox","user":"importer","password":pass.expose()});
    src.sql(r#"
        CREATE pe:8000_1; CREATE pe:8000_500;
        CREATE pe:8000_20 SET refno = BRAN:8000_20, noun = 'BRAN', owner = pe:8000_1, dbnum = 7997, sesno = 51;
        RELATE pe:8000_20->pe_owner:edge->pe:8000_1;
        CREATE BRAN:8000_20 SET DIAMETER = 100, MATERIAL = 'CS';
        CREATE ATT_UDA:8000_20 SET refno = pe:8000_20;
        CREATE inst_geo:mesh SET meshed = true, visible = true;
        CREATE inst_info:8000_20 SET dbnum = 7997, model_sesno = 42, noun = 'BRAN';
        CREATE pe_ptset:8000_20 SET ptset = {'2':{pt:[1,2,3]}, '10':{pt:[4,5,6]}};
        RELATE inst_info:8000_20->geo_relate:edge->inst_geo:mesh
            SET visible=true, geo_type='Pos', transform={translation:[0,0,0], rotation:[0,0,0,1], scale:[1,1,1]};
        INSERT INTO inst_relate [{
            id:inst_relate:8000_20, in:pe:8000_20, out:inst_info:8000_20,
            generic:'BRAN', dbnum:7997, model_sesno:42, booled:false,
            aabb_d:{mins:[1,2,3650], maxs:[10,20,3700]},
            world_trans_d:{translation:[5,6,7], rotation:[0,0,0,1], scale:[1,1,1]}
        }];
        RELATE pe:8000_500->room_relate:8000_500_8000_20->pe:8000_20
            SET room_num='1RX-R420', overlap_fraction=0.75, inside_count=8, center_dist=12.5;
        CREATE dbnum_watermark:7997 SET applied_sesno=11;
    "#).await;

    let original = "SELECT * FROM pe, BRAN, inst_relate, room_relate, dbnum_watermark ORDER BY id;";
    let before = src.sql(original).await;
    let (h, _script) = start_scripted(&root).await;
    let addr = h.local_addr();
    let mut same = target.clone();
    same["port"] = json!(src.port);
    assert_eq!(
        post(addr, PREVIEW, &json!({"target":same}).to_string())
            .await
            .status,
        409
    );
    let reply = post(addr, PREVIEW, &json!({"target":target}).to_string()).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert!(!reply.body.contains(pass.expose()));
    let plan = reply.json::<proto::DbLegacyExportPlan>();
    assert!(plan.trial);
    assert!(!plan.tables.iter().any(|x| x.name == "dbnum_watermark"));
    let mut body = json!({"plan":plan.plan,"confirm":true,"confirm_cleanup":true,"writes_paused":true,"backup_confirmed":true});
    assert_eq!(post(addr, START, &body.to_string()).await.status, 409);
    body["confirm_trial"] = json!(true);
    let accepted = post(addr, START, &body.to_string()).await;
    assert_eq!(accepted.status, 202, "{}", accepted.body);
    let id = accepted.json::<proto::JobAccepted>().job_id;
    let job = wait_job(addr, id, 60).await.job;
    assert_eq!(job.exit_code, Some(0), "{}", job.message);
    let receipt = job.legacy_export.unwrap();
    assert!(
        receipt.progress.verified && receipt.progress.trial && !receipt.progress.cleanup_pending
    );
    assert!(receipt.progress.target.is_empty() && receipt.progress.source.is_empty());
    assert_eq!(receipt.progress.commit, proto::MirrorCommit::Committed);
    assert_eq!(src.sql(original).await, before);
    assert_eq!(
        db.sql("SELECT VALUE id FROM pe:8000_20->inst_relate;")
            .await,
        parse_literal("[inst_relate:8000_20]").unwrap()
    );
    assert_eq!(
        db.sql("RETURN inst_relate:8000_20.aabb.d.mins[2];").await,
        Cbor::Int(3650)
    );
    assert_eq!(
        db.sql("RETURN inst_relate:8000_20.out.ptset.d.pt;").await,
        parse_literal("[[1,2,3],[4,5,6]]").unwrap()
    );
    let previous = db.sql(original).await;
    assert_eq!(
        post(addr, PREVIEW, &json!({"target":target}).to_string())
            .await
            .status,
        409
    );
    assert_eq!(db.sql(original).await, previous);
    h.shutdown().await;
    drop(db);
    drop(src);
    std::fs::remove_dir_all(old_root).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
