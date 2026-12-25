//! `GET /api/mbd/v2/pipe/{refno}` 的 HTTP 层门（计划 `2026-09-06-plant-mbd-pipe-dimension` Phase 2，D6）。
//! 起一个真 axum 服务在回环随机端口上，用 reqwest 打三条路径——等价于计划 §5 的三条 `curl`：

#[path = "../../../tests/common/mbd_db.rs"]
mod mbd_db;

use std::path::PathBuf;
use std::sync::Arc;

use aios_database::model::service::parse_refno;
use aios_server::mbd::respond;
use axum::Router;
use axum::extract::Path as AxumPath;
use axum::response::IntoResponse;
use axum::routing::get;
use e3d_io::db_element::DbSet;

async fn serve(set: Arc<DbSet>) -> String {
    let app = Router::new().route(
        "/api/mbd/v2/pipe/{refno}",
        get(move |AxumPath(refno): AxumPath<String>| {
            let set = set.clone();
            async move {
                match parse_refno(&refno) {
                    Ok(parsed) => respond(set, parsed, refno).await.into_response(),
                    Err(error) => aios_server::ApiError::bad_request(format!(
                        "refno `{refno}` 无法解析：{error:#}"
                    ))
                    .into_response(),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    format!("http://{addr}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn three_curl_paths_plus_bad_request() {
    let Some(set) = mbd_db::open(&["ams7999_0001"]) else {
        return;
    };
    let base = serve(set.clone()).await;
    let client = reqwest::Client::new();
    let ok = client.get(format!("{base}/api/mbd/v2/pipe/24383_99996")).send().await.expect("GET 200");
    assert_eq!(ok.status(), 200);
    let body: serde_json::Value = ok.json().await.expect("json body");
    assert_eq!(body["version"], "v2");
    assert_eq!(body["branch_refno"], "24383_99996");
    assert_eq!(body["input_refno"], "24383_99996");
    assert_eq!(body["meta"]["geometry_space"], "source_mm");
    assert_eq!(body["meta"]["source_to_design"].as_array().map(Vec::len), Some(16));
    let linear = body["primitives"]
        .as_array()
        .expect("primitives")
        .iter()
        .filter(|primitive| primitive["kind"] == "linear_dim")
        .count();
    assert!(linear >= 2, "expected several linear_dim primitives, got {linear}");
    assert!(body["issues"].is_array());
    if let Some(dir) = std::env::var_os("MBD_DUMP_DIR") {
        let dir = PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("dump dir");
        std::fs::write(dir.join("24383_99996.json"), serde_json::to_string_pretty(&body).expect("pretty"))
        .expect("write dump");
    }
    let parsed: plant_mbd::MbdV2PipeData = serde_json::from_value(body).expect("body is MbdV2PipeData");
    assert_eq!(parsed.meta.layout_mode.as_deref(), Some(plant_mbd::LAYOUT_MODE_ISODIM_MAIN));
    let slash = client.get(format!("{base}/api/mbd/v2/pipe/24383%2F99996")).send().await.expect("GET slash");
    assert_eq!(slash.status(), 200);
    let slash: serde_json::Value = slash.json().await.expect("json");
    assert_eq!(slash["input_refno"], "24383/99996");
    assert_eq!(slash["branch_refno"], "24383_99996");
    let missing = client.get(format!("{base}/api/mbd/v2/pipe/24383_999999999")).send().await.expect("GET 404");
    assert_eq!(missing.status(), 404);
    let missing: serde_json::Value = missing.json().await.expect("json");
    assert_eq!(missing["code"], "not_found");
    let bran = set.element(e3d_io::refno::RefNo::new(24383, 99996));
    let pipe = bran.owner().expect("owner").expect("BRAN has an owner");
    let pipe_refno = format!("{}_{}", pipe.refno().word0, pipe.refno().word1 as i32);
    let container = client.get(format!("{base}/api/mbd/v2/pipe/{pipe_refno}")).send().await.expect("GET 422");
    assert_eq!(container.status(), 422, "owner {pipe_refno} must be rejected as a non-route container");
    let container: serde_json::Value = container.json().await.expect("json");
    assert_eq!(container["code"], "precondition");
    let garbage = client.get(format!("{base}/api/mbd/v2/pipe/not-a-refno")).send().await.expect("GET 400");
    assert_eq!(garbage.status(), 400);
    let garbage: serde_json::Value = garbage.json().await.expect("json");
    assert_eq!(garbage["code"], "bad_request");
}
