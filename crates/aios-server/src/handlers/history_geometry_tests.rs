use super::{model_history_geometry, model_history_geometry_batch};
use crate::ServiceIdentity;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use serde_json::{Value, json};
use tower::ServiceExt;

const GEOMETRY: &str = "/api/v1/model/history/geometry";

fn routes() -> Router {
    Router::new()
        .route(GEOMETRY, get(model_history_geometry))
        .route(
            "/api/v1/model/history/geometry/batch",
            post(model_history_geometry_batch),
        )
        .with_state(ServiceIdentity::new("AvevaMarineSample", "/ALL", "1516"))
}

async fn batch(value: Value) -> Response {
    let request = Request::post(format!("{GEOMETRY}/batch"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(value.to_string()))
        .unwrap();
    routes().oneshot(request).await.unwrap()
}

async fn body(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), 32 * 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn history_batch_rejects_mismatched_identity_and_duplicate_units() {
    let mut data = json!({
        "dbnum":8000, "sesno":645, "manifest_revision":"revision",
        "unit_refnos":["24384_23257","24384/23257"], "project":"other"
    });
    let mismatch = batch(data.clone()).await;
    assert_eq!(mismatch.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body(mismatch).await["code"], "identity_mismatch");
    data["project"] = "AvevaMarineSample".into();
    let duplicate = batch(data).await;
    assert_eq!(duplicate.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body(duplicate).await["code"], "INVALID_REFNO");
}

#[test]
#[ignore = "requires isolated AvevaMarineSample and its schema"]
fn history_batch_ams_routes_match_get_and_conditional_get() {
    use aios_database::history::history_manifest::manifest;
    use e3d_io::RefNo;
    aios_database::init_host_bridges();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_stack_size(64 * 1024 * 1024)
        .enable_all()
        .build()
        .unwrap();
    let at = 1732;
    let m = manifest(7333, RefNo::new(23717, 2), at, None, 0, 16, None).unwrap();
    let units: Vec<_> = m.units.iter().rev().map(|u| u.unit_refno.clone()).collect();
    assert_eq!(units.len(), 16);
    rt.block_on(async {
        let mut data = json!({
            "dbnum":7333, "sesno":at, "manifest_revision":m.revision,
            "unit_refnos":units, "mdb":"ALL", "project":"AvevaMarineSample"
        });
        let result = batch(data.clone()).await;
        assert_eq!(result.status(), StatusCode::OK);
        assert_eq!(result.headers()[header::CACHE_CONTROL], "no-store");
        let json = body(result).await;
        let items = json["items"].as_array().unwrap();
        assert_eq!(items.len(), units.len());
        for (id, item) in units.iter().zip(items) {
            assert_eq!(item["unit_refno"], *id);
            assert_eq!(item["stats"]["failed"], 0);
            let url = format!(
                "{GEOMETRY}?dbnum=7333&sesno={at}&unit_refno={id}&manifest_revision={}",
                m.revision
            );
            let get = Request::get(&url).body(Body::empty()).unwrap();
            let response = routes().oneshot(get).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let etag = response.headers()[header::ETAG].clone();
            assert_eq!(
                etag.to_str().unwrap(),
                format!("\"{}\"", item["geometryKey"].as_str().unwrap())
            );
            let mut actual = body(response).await;
            let mut expected = item.clone();
            for x in [&mut actual, &mut expected] {
                x["stats"].as_object_mut().unwrap().remove("elapsed_ms");
            }
            assert_eq!(actual, expected);
            let conditional = Request::get(&url)
                .header(header::IF_NONE_MATCH, etag)
                .body(Body::empty())
                .unwrap();
            let response = routes().oneshot(conditional).await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
            assert!(to_bytes(response.into_body(), 1).await.unwrap().is_empty());
        }
        data["manifest_revision"] = "stale".into();
        let stale = batch(data.clone()).await;
        assert_eq!(stale.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body(stale).await["code"], "SOURCE_CHANGED");
        data["manifest_revision"] = m.revision.into();
        data["unit_refnos"][5] = "23717_2".into();
        let invalid = batch(data).await;
        assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body(invalid).await["code"], "NOT_A_DELIVERY_UNIT_ROOT");
    });
}
