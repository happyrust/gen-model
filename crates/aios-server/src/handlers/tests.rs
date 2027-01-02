use std::time::Duration;

use aios_core::pdms_types::{RefU64, RefnoEnum};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use serde_json::{Value, json};

use aios_database::runtime_exec::increment_host::InitializationNotReady;
use aios_database::runtime_exec::on_demand_model::{
    ModelGenerationInProgress, ModelStaleAfterGeneration,
};
use aios_database::spatial::query;
use crate::{ApiError, AppState, ServiceIdentity};
use super::*;

/// `GET /api/v1/datacenter/deletes` 的查询串校验（spec §4.14）：逗号分隔的 ZONE 两种写法都收、
/// `reason` 大小写不敏感、缺省全空；refno 解不出 / `reason` 不认 / `since_sesno` 缺 `dbnum`
/// → 400 `bad_request`。
#[test]
fn datacenter_deletes_filter_validates_the_query_string() {
    use aios_database::model::datacenter_delete_reader::{DeleteReason, DeleteRecordFilter};
    let empty = datacenter_deletes_filter(&DatacenterDeletesReq::default()).expect("empty ok");
    assert_eq!(empty, DeleteRecordFilter::default());
    let full = datacenter_deletes_filter(&DatacenterDeletesReq {
        zone_refno: Some(" 7997/5, 7997_6 ,".into()),
        dbnum: Some(7997),
        reason: Some("Renamed".into()),
        since_sesno: Some(12),
        limit: Some(20),
        start: Some(40),
        ..Default::default()
    })
    .expect("full ok");
    assert_eq!(
        full,
        DeleteRecordFilter {
            zone_refnos: vec![RefU64((7997u64 << 32) | 5), RefU64((7997u64 << 32) | 6)],
            zone_unassigned: false,
            dbnum: Some(7997),
            reason: Some(DeleteReason::Renamed),
            since_sesno: Some(12),
            from: None,
            to: None,
            superseded: None,
            start: 40,
            limit: 20,
        }
    );
    let bad_zone = datacenter_deletes_filter(&DatacenterDeletesReq {
        zone_refno: Some("not-a-refno".into()),
        ..Default::default()
    })
    .expect_err("bad zone rejected");
    assert_eq!(bad_zone.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_zone.code, "bad_request");
    let bad_reason = datacenter_deletes_filter(&DatacenterDeletesReq { reason: Some("dropped".into()),..Default::default() })
    .expect_err("bad reason rejected");
    assert_eq!(bad_reason.status, StatusCode::BAD_REQUEST);
    assert!(bad_reason.message.contains("deleted / renamed"), "{}", bad_reason.message);
    let since_without_dbnum = datacenter_deletes_filter(&DatacenterDeletesReq { since_sesno: Some(12),..Default::default() })
    .expect_err("since_sesno without dbnum rejected");
    assert_eq!(since_without_dbnum.status, StatusCode::BAD_REQUEST);
    assert_eq!(since_without_dbnum.code, "bad_request");
    assert!(since_without_dbnum.message.contains("dbnum"), "{}", since_without_dbnum.message);
    let date_only = datacenter_deletes_filter(&DatacenterDeletesReq {
        from: Some("2026-09-21".into()),
        to: Some("2026-09-28".into()),
        ..Default::default()
    })
    .expect("date-only ok");
    let explicit = datacenter_deletes_filter(&DatacenterDeletesReq {
        from: Some("2026-09-21T00:00:00+08:00".into()),
        to: Some("2026-09-27T16:00:00Z".into()),
        ..Default::default()
    })
    .expect("rfc3339 ok");
    assert_eq!((date_only.from, date_only.to), (explicit.from, explicit.to), "纯日期 = 北京时间零点");
    assert_eq!(
        date_only.from.map(|time| time.to_rfc3339()).as_deref(),
        Some("2026-09-20T16:00:00+00:00")
    );
    let unencoded_plus = datacenter_deletes_filter(&DatacenterDeletesReq {
        from: Some("2026-09-21T00:00:00 08:00".into()),
        ..Default::default()
    })
    .expect_err("a + decoded into a space is rejected");
    assert_eq!(unencoded_plus.status, StatusCode::BAD_REQUEST);
    assert!(unencoded_plus.message.contains("%2B"), "{}", unencoded_plus.message);
    let empty_interval = datacenter_deletes_filter(&DatacenterDeletesReq {
        from: Some("2026-09-22".into()),
        to: Some("2026-09-22".into()),
        ..Default::default()
    })
    .expect_err("from >= to rejected");
    assert_eq!(empty_interval.status, StatusCode::BAD_REQUEST);
    assert!(empty_interval.message.contains("[from, to)"), "{}", empty_interval.message);
}

/// `zone_unassigned`、与 `zone_refno` 同给 → 400；树只收 `dbnum` / `reason`，`reason` 同一道校验。
#[test]
fn datacenter_delete_tree_and_unassigned_filters() {
    use aios_database::model::datacenter_delete_reader::{DeleteReason, DeleteRecordFilter};
    let unassigned = datacenter_deletes_filter(&DatacenterDeletesReq {
        unassigned: Some(true),
        dbnum: Some(7997),
        ..Default::default()
    })
    .expect("unassigned ok");
    assert_eq!(
        unassigned,
        DeleteRecordFilter { zone_unassigned: true, dbnum: Some(7997),..Default::default() }
    );
    let not_unassigned = datacenter_deletes_filter(&DatacenterDeletesReq {
        unassigned: Some(false),
        zone_refno: Some("7997/5".into()),
        ..Default::default()
    })
    .expect("unassigned=false is the default");
    assert!(!not_unassigned.zone_unassigned);
    let both = datacenter_deletes_filter(&DatacenterDeletesReq {
        unassigned: Some(true),
        zone_refno: Some("7997/5".into()),
        ..Default::default()
    })
    .expect_err("unassigned with zone_refno rejected");
    assert_eq!(both.status, StatusCode::BAD_REQUEST);
    assert!(both.message.contains("zone_refno"), "{}", both.message);
    let tree = datacenter_delete_tree_filter(&DatacenterDeleteTreeReq {
        dbnum: Some(7997),
        reason: Some(" Deleted ".into()),
        ..Default::default()
    })
    .expect("tree ok");
    assert_eq!(
        tree,
        DeleteRecordFilter { dbnum: Some(7997), reason: Some(DeleteReason::Deleted),..Default::default() }
    );
    assert_eq!(
        datacenter_delete_tree_filter(&DatacenterDeleteTreeReq::default()).expect("empty ok"),
        DeleteRecordFilter::default()
    );
    let bad_reason = datacenter_delete_tree_filter(&DatacenterDeleteTreeReq {
        reason: Some("dropped".into()),
        ..Default::default()
    })
    .expect_err("bad reason rejected");
    assert_eq!(bad_reason.code, "bad_request");
    let Query(page) = Query::<DatacenterDeletesReq>::try_from_uri(
        &"http://local/api/v1/datacenter/deletes?project=P&unassigned=true&dbnum=7997&limit=200&superseded=false"
            .parse().expect("uri"),
    )
    .expect("deletes query parses");
    assert_eq!((page.unassigned, page.dbnum, page.limit, page.superseded), (Some(true), Some(7997), Some(200), Some(false)));
    assert_eq!(datacenter_deletes_filter(&page).expect("filter").superseded, Some(false), "superseded 原样进过滤条件（#138）");
    assert_eq!(page.identity.project.as_deref(), Some("P"));
    let Query(tree) = Query::<DatacenterDeleteTreeReq>::try_from_uri(
        &"http://local/api/v1/datacenter/deletes/tree?dbnum=7997&reason=renamed"
            .parse().expect("uri"),
    )
    .expect("tree query parses");
    assert_eq!((tree.dbnum, tree.reason.as_deref()), (Some(7997), Some("renamed")));
}

/// `GET /api/v1/name-diff` 的查询串（spec §4.17）：`refno` 可重复也可逗号分隔、两种写法都收；`a` / `b`
/// 只给一个、类别写错、缺 `dbnum` → 400；`rows=0` 只出单元汇总。
#[test]
fn name_diff_request_validates_the_query_string() {
    use aios_database::history::name_diff::Category;
    use aios_database::history::name_diff_source::UnchangedRows;
    let uri = "http://local/api/v1/name-diff?project=P&dbnum=8000&a=787&b=788\
               &refno=24384/26600&refno=24384_26601,24384/26602&category=added,Modified\
               &unchanged=all&rows=0&limit=20&cursor=40";
    let Query(req) = Query::<NameDiffReq>::try_from_uri(&uri.parse().expect("uri")).expect("query parses");
    let raw = uri.split_once('?').map(|(_, query)| query);
    let request = name_diff_request(&req, raw).expect("valid request");
    assert_eq!(request.dbnum, 8000);
    assert_eq!(request.sessions, Some((787, 788)));
    assert_eq!(
        request
            .scope
            .iter()
            .map(|refno| (refno.word0, refno.word1))
            .collect::<Vec<_>>(),
        vec![(24384, 26600), (24384, 26601), (24384, 26602)]
    );
    assert_eq!(request.query.categories.iter().copied().collect::<Vec<_>>(), vec![Category::Added, Category::Modified]);
    assert_eq!(request.query.unchanged, UnchangedRows::All);
    assert!(!request.query.rows);
    assert_eq!((request.query.limit, request.query.cursor), (Some(20), 40));
    let default_entry = name_diff_request(
        &NameDiffReq { dbnum: Some(8000),..Default::default() },
        None,
    )
    .expect("no sessions = default entry");
    assert_eq!((default_entry.sessions, default_entry.window), (None, None));
    assert!(default_entry.query.rows);
    assert_eq!(default_entry.query.unchanged, UnchangedRows::Renumbered);
    let window = name_diff_request(
        &NameDiffReq { dbnum: Some(8000), from: Some(788), b: Some(790),..Default::default() },
        None,
    )
    .expect("from + b = batch window");
    assert_eq!((window.sessions, window.window), (None, Some((788, 790))));
    for bad in [
        NameDiffReq { dbnum: Some(8000), a: Some(787), from: Some(788), b: Some(790),..Default::default() },
        NameDiffReq { dbnum: Some(8000), from: Some(788),..Default::default() },
    ] {
        assert_eq!(name_diff_request(&bad, None).expect_err("a 与 from 同给、from 没带 b 都拒绝").status, StatusCode::BAD_REQUEST);
    }

    let reject = |req: NameDiffReq, raw: Option<&str>| {
        name_diff_request(&req, raw).expect_err("rejected")
    };
    let missing_db = reject(NameDiffReq::default(), None);
    assert_eq!(missing_db.status, StatusCode::BAD_REQUEST);
    assert_eq!(missing_db.code, "bad_request");
    let half_pair = reject(
        NameDiffReq { dbnum: Some(8000), a: Some(1),..Default::default() },
        None,
    );
    assert_eq!(half_pair.status, StatusCode::BAD_REQUEST);
    let bad_category = reject(
        NameDiffReq { dbnum: Some(8000), category: Some("renamed".into()),..Default::default() },
        None,
    );
    assert!(bad_category.message.contains("category"), "{}", bad_category.message);
    let bad_refno = reject(
        NameDiffReq { dbnum: Some(8000),..Default::default() },
        Some("dbnum=8000&refno=nope"),
    );
    assert_eq!(bad_refno.code, "INVALID_REFNO");
}

fn roots(names: &[&str]) -> Vec<String> { names.iter().map(|name| name.to_string()).collect() }

/// spec §4.5.2：`generation_root` / `generation_roots` 二选一；批量 1..=64 条、不重复。
#[test]
fn model_records_request_takes_exactly_one_root_form_and_bounds_the_batch() {
    assert_eq!(
        requested_generation_roots(Some("24381/145018"), None),
        Ok((roots(&["24381/145018"]), false)),
        "单根请求：batch=false，响应保持原有形状"
    );
    let batch = roots(&["24381/145018", "24381/145052"]);
    assert_eq!(requested_generation_roots(None, Some(batch.as_slice())), Ok((batch.clone(), true)));
    let both = requested_generation_roots(Some("24381/145018"), Some(batch.as_slice())).unwrap_err();
    assert!(both.contains("mutually exclusive"), "{both}");
    let neither = requested_generation_roots(None, None).unwrap_err();
    assert!(neither.contains("required"), "{neither}");
    let none: Vec<String> = Vec::new();
    let empty = requested_generation_roots(None, Some(none.as_slice())).unwrap_err();
    assert!(empty.contains("must not be empty"), "{empty}");
    let too_many = (0..=MAX_MODEL_RECORDS_ROOTS)
        .map(|index| format!("24381/{index}"))
        .collect::<Vec<_>>();
    assert_eq!(too_many.len(), MAX_MODEL_RECORDS_ROOTS + 1);
    let over = requested_generation_roots(None, Some(too_many.as_slice())).unwrap_err();
    assert!(over.contains("at most 64"), "{over}");
    let exactly_max = &too_many[..MAX_MODEL_RECORDS_ROOTS];
    assert!(requested_generation_roots(None, Some(exactly_max)).is_ok(), "64 条正好在上限内");
    let repeated = roots(&["24381/145018", "24381/145052", "24381/145018"]);
    let duplicate = requested_generation_roots(None, Some(repeated.as_slice())).unwrap_err();
    assert!(duplicate.contains("repeats 24381/145018"), "{duplicate}");
}

#[test]
fn model_records_pages_flatten_across_roots_with_a_continuous_cursor() {
    let per_root = || {
        vec![("a".to_string(), vec!["a0", "a1", "a2"]), ("b".to_string(), vec![]), ("c".to_string(), vec!["c0", "c1"]),]
    };
    let first = page_records_across_roots(per_root(), 0, 2);
    assert_eq!(first.items, vec!["a0", "a1"]);
    assert_eq!(first.total, 5);
    assert_eq!(first.next_cursor, Some(2));
    assert_eq!(
        first.per_root_total,
        vec![("a".to_string(), 3), ("b".to_string(), 0), ("c".to_string(), 2)],
        "逐根总数是整批的，不随页变；0 条的根显式在列"
    );
    let across = page_records_across_roots(per_root(), 2, 2);
    assert_eq!(across.items, vec!["a2", "c0"], "一页可以跨根边界，空根不占位");
    assert_eq!(across.next_cursor, Some(4));
    assert_eq!(across.per_root_total, first.per_root_total);
    let last = page_records_across_roots(per_root(), 4, 2);
    assert_eq!(last.items, vec!["c1"]);
    assert_eq!(last.total, 5);
    assert_eq!(last.next_cursor, None, "翻完了就没有下一页");
    let beyond = page_records_across_roots(per_root(), 9, 2);
    assert!(beyond.items.is_empty());
    assert_eq!(beyond.total, 5);
    assert_eq!(beyond.next_cursor, None);
    let single = page_records_across_roots(vec![("a".to_string(), vec![1, 2, 3])], 1, 5);
    assert_eq!(single.items, vec![2, 3]);
    assert_eq!(single.total, 3);
    assert_eq!(single.next_cursor, None);
}

#[test]
fn plant_ui_web_bundle_contains_bootstrap_and_runtime_assets() {
    let expected = [
        "index.html",
        "pkg/rs-plant.js",
        "pkg/rs-plant_bg.wasm",
        "pkg/first-frame.js",
        "pkg/rs-plant-webgl2.js",
        "pkg/rs-plant-webgl2.d.ts",
        "pkg/rs-plant-webgpu.js",
        "pkg/rs-plant-webgpu.d.ts",
        "pkg/rs-plant-webgpu_bg.wasm",
        "pkg/rs-plant-webgpu_bg.wasm.d.ts",
        "assets/fonts/AlibabaPuHuiTi-2-55-Regular.ttf",
        "assets/textures/viewport-placeholder.jpg",
    ];
    for path in expected {
        let asset = embedded_web_asset(path).unwrap_or_else(|| panic!("内嵌 plant-ui 缺少 {path}"));
        assert!(!asset.bytes.is_empty(), "内嵌 plant-ui 资源为空: {path}");
    }
    let index = std::str::from_utf8(embedded_web_asset("index.html").unwrap().bytes).expect("index.html 必须是 UTF-8");
    assert!(index.contains("./pkg/rs-plant.js"), "入口页必须加载内嵌 WASM 启动器");
    assert!(index.contains("./pkg/first-frame.js"));
    let loader = std::str::from_utf8(embedded_web_asset("pkg/rs-plant.js").unwrap().bytes).unwrap();
    for binding in ["rs-plant-webgl2.js", "rs-plant-webgpu.js"] {
        assert!(loader.contains(binding), "入口没有引用 {binding}");
        assert_eq!(web_content_type(&format!("pkg/{binding}")), "text/javascript; charset=utf-8");
    }
    for wasm in ["pkg/rs-plant_bg.wasm", "pkg/rs-plant-webgpu_bg.wasm"] {
        let asset = embedded_web_asset(wasm).unwrap();
        assert_eq!(asset.content_type, "application/wasm");
        assert!(asset.bytes.starts_with(b"\0asm"), "{wasm} 不是有效的 WASM 包");
    }
    // the embedded page supports both legacy and current config shapes.
    // (plant-ui 工作线 2026-10-16 把 data_api_url 的 trim+fallback 拆成了
    // const + 赋值两行，钉串跟着拆成两段；语义不变：读出来先 trim，空则回退 origin。)
    assert!(index.contains("configuredModelUrl !== \"http://127.0.0.1:8022\""));
    assert!(index.contains("const configuredDataUrl = current.data_api_url?.trim()"));
    assert!(index.contains("current.data_api_url = configuredDataUrl || window.location.origin"));
    assert!(index.contains(": window.location.origin"));
}

#[tokio::test]
async fn plant_ui_web_serves_both_renderers_without_a_disk_bundle() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = test_app_state(dir.path());
    state.ui_root = dir.path().join("no-web-directory");
    for path in [
        "index.html", "pkg/rs-plant.js", "pkg/first-frame.js",
        "pkg/rs-plant-webgl2.js", "pkg/rs-plant_bg.wasm",
        "pkg/rs-plant-webgpu.js", "pkg/rs-plant-webgpu_bg.wasm",
    ] {
        let url = if path == "index.html" {
            "/?renderer=webgl2".to_owned()
        } else {
            format!("/{path}")
        };
        let req = axum::extract::Request::builder()
            .uri(url)
            .body(axum::body::Body::empty())
            .unwrap();
        let response = plant_ui_web(State(state.clone()), req).await;
        let asset = embedded_web_asset(path).unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()[header::CONTENT_TYPE], asset.content_type);
        let body = axum::body::to_bytes(response.into_body(), asset.bytes.len()).await.unwrap();
        assert_eq!(body.len(), asset.bytes.len(), "{path}");
        assert!(body.as_ref() == asset.bytes, "内嵌内容不一致：{path}");
        if path.ends_with(".wasm") {
            let req = axum::extract::Request::builder()
                .uri(format!("/{path}"))
                .header(header::ACCEPT_ENCODING, "gzip, br")
                .body(axum::body::Body::empty())
                .unwrap();
            let response = plant_ui_web(State(state.clone()), req).await;
            assert_eq!(response.headers()[header::CONTENT_ENCODING], "br");
            assert_eq!(response.headers()[header::VARY], "accept-encoding");
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/wasm");
            let expected = if path == PLANT_UI_WEBGPU_PATH { PLANT_UI_WEBGPU_BR } else { PLANT_UI_WASM_BR };
            let body = axum::body::to_bytes(response.into_body(), expected.len()).await.unwrap();
            assert!(body.as_ref() == expected, "压缩包与请求后端不一致：{path}");
        }
    }
}

#[test]
fn plant_ui_wasm_accept_encoding_brotli_parsing() {
    let headers = |value: Option<&str>| {
        let mut map = axum::http::HeaderMap::new();
        if let Some(value) = value {
            map.insert(header::ACCEPT_ENCODING, HeaderValue::from_str(value).unwrap());
        }
        map
    };
    assert!(accepts_brotli(&headers(Some("gzip, deflate, br, zstd"))));
    assert!(accepts_brotli(&headers(Some("gzip;q=1.0, BR;q=0.5"))));
    assert!(!accepts_brotli(&headers(None)));
    assert!(!accepts_brotli(&headers(Some("gzip"))));
    assert!(!accepts_brotli(&headers(Some("gzip, br;q=0"))));
    assert!(!accepts_brotli(&headers(Some("gzip, br;q=0.000"))));
    assert!(!accepts_brotli(&headers(Some("brotli"))));
}

async fn plant_ui_wasm_parts(
    response: axum::response::Response,
) -> (Option<String>, Option<String>, Option<String>, Vec<u8>) {
    let headers = response.headers().clone();
    let get = |name| headers.get(name).map(|v: &HeaderValue| v.to_str().unwrap().to_string());
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap().to_vec();
    (get(header::CONTENT_ENCODING), get(header::VARY), get(header::CONTENT_TYPE), body)
}

#[tokio::test]
async fn plant_ui_wasm_embedded_brotli_only_when_accepted() {
    let raw = embedded_web_asset(PLANT_UI_WASM_PATH).unwrap().bytes;
    let (encoding, vary, content_type, body) =
        plant_ui_wasm_parts(plant_ui_wasm_response(PLANT_UI_WASM_PATH, None, true)).await;
    assert_eq!(encoding.as_deref(), Some("br"));
    assert_eq!(vary.as_deref(), Some("accept-encoding"));
    assert_eq!(content_type.as_deref(), Some("application/wasm"));
    assert_eq!(body, PLANT_UI_WASM_BR);

    let (encoding, vary, content_type, body) =
        plant_ui_wasm_parts(plant_ui_wasm_response(PLANT_UI_WASM_PATH, None, false)).await;
    assert_eq!(encoding, None);
    assert_eq!(vary.as_deref(), Some("accept-encoding"));
    assert_eq!(content_type.as_deref(), Some("application/wasm"));
    assert_eq!(body, raw);
}

#[tokio::test]
async fn plant_ui_wasm_disk_brotli_must_not_be_older_than_disk_wasm() {
    let dir = tempfile::tempdir().unwrap();
    let wasm = dir.path().join("rs-plant_bg.wasm");
    let br = dir.path().join("rs-plant_bg.wasm.br");
    std::fs::write(&wasm, b"disk-raw").unwrap();
    std::fs::write(&br, b"disk-br").unwrap();
    let wasm_time = std::fs::metadata(&wasm).unwrap().modified().unwrap();
    let set_br_time = |time| {
        std::fs::OpenOptions::new().write(true).open(&br).unwrap().set_modified(time).unwrap();
    };

    set_br_time(wasm_time - Duration::from_secs(60));
    let (encoding, vary, _, body) =
        plant_ui_wasm_parts(plant_ui_wasm_response(PLANT_UI_WASM_PATH, Some(&wasm), true)).await;
    assert_eq!(encoding, None, "旧的磁盘 .br 不得配新的磁盘 .wasm");
    assert_eq!(vary.as_deref(), Some("accept-encoding"));
    assert_eq!(body, b"disk-raw");

    set_br_time(wasm_time + Duration::from_secs(60));
    let (encoding, _, _, body) =
        plant_ui_wasm_parts(plant_ui_wasm_response(PLANT_UI_WASM_PATH, Some(&wasm), true)).await;
    assert_eq!(encoding.as_deref(), Some("br"));
    assert_eq!(body, b"disk-br");

    let (encoding, _, _, body) =
        plant_ui_wasm_parts(plant_ui_wasm_response(PLANT_UI_WASM_PATH, Some(&wasm), false)).await;
    assert_eq!(encoding, None);
    assert_eq!(body, b"disk-raw");

    std::fs::remove_file(&br).unwrap();
    let (encoding, _, _, body) =
        plant_ui_wasm_parts(plant_ui_wasm_response(PLANT_UI_WASM_PATH, Some(&wasm), true)).await;
    assert_eq!(encoding, None, "磁盘缺 .br 时不得回落到内嵌 br");
    assert_eq!(body, b"disk-raw");
}

#[test]
fn disk_served_virtual_hole_assets_get_executable_mime_types() {
    // 浏览器拒收 application/octet-stream 的 module Worker 脚本与 instantiateStreaming 的
    for path in [
        "virtual-hole/worker.js",
        "virtual-hole/boolean.js",
        "virtual-hole/vendor/manifold.js",
    ] {
        assert_eq!(web_content_type(path), "text/javascript; charset=utf-8", "磁盘副本脚本必须带 JS MIME: {path}");
    }
    assert_eq!(
        web_content_type("virtual-hole/vendor/manifold.wasm"),
        "application/wasm",
        "磁盘副本 wasm 必须带 application/wasm（instantiateStreaming 要求）"
    );
    assert_eq!(web_content_type("index.html"), "text/html; charset=utf-8", "内嵌入口页仍走清单里的显式类型");
    assert_eq!(web_content_type("assets/meshes/11649145690927941167.mesh"), "application/octet-stream", "mesh 仍按二进制兜底");
}

#[test]
fn embedded_plant_ui_does_not_inherit_legacy_project_config() {
    let root = tempfile::tempdir().expect("temporary UI root");
    let ui_root = root.path().join("web");
    let asset_root = root.path().join("assets");
    assert_eq!(
        disk_web_asset_path(&ui_root, &asset_root, "assets/config/e3d.project.ron"),
        None,
        "embedded UI must fall back to its dynamic config.json"
    );
    assert_eq!(
        disk_web_asset_path(&ui_root, &asset_root, "assets/logo.png"),
        Some(asset_root.join("logo.png")),
        "ordinary shared assets remain available"
    );
    std::fs::create_dir_all(&ui_root).expect("create disk UI root");
    std::fs::write(ui_root.join("index.html"), "disk UI").expect("write disk UI entry");
    assert_eq!(
        disk_web_asset_path(&ui_root, &asset_root, "assets/config/e3d.project.ron"),
        Some(asset_root.join("config/e3d.project.ron")),
        "a deployed disk UI keeps its matching legacy project config"
    );
}

#[test]
fn browser_config_hands_db_credentials_only_to_local_peers() {
    let mut option = aios_core::options::DbOption::default();
    option.v_user = "site-user".to_string();
    option.v_password = "site-secret".to_string();
    let local = browser_config(&option, true);
    assert_eq!(local["db"]["username"], "site-user");
    assert_eq!(local["db"]["password"], "site-secret");
    let remote = browser_config(&option, false);
    assert_eq!(remote["db"]["username"], "", "远程来源拿到的是空串而不是缺键");
    assert_eq!(remote["db"]["password"], "", "远程来源拿到的是空串而不是缺键");
    assert_eq!(remote["db"]["host"], local["db"]["host"], "只摘口令，库地址照给");
    assert_eq!(remote["db"]["database"], local["db"]["database"]);
}

#[test]
fn only_loopback_peers_count_as_local_for_the_browser_config() {
    let from = |peer: Option<&str>| {
        let mut request = axum::extract::Request::new(axum::body::Body::empty());
        if let Some(peer) = peer {
            request.extensions_mut().insert(axum::extract::ConnectInfo(
                peer.parse::<std::net::SocketAddr>().expect("socket address"),
            ));
        }
        request
    };
    assert!(is_local_peer(&from(Some("127.0.0.1:50000"))));
    assert!(is_local_peer(&from(Some("[::1]:50000"))));
    assert!(is_local_peer(&from(Some("[::ffff:127.0.0.1]:50000"))));
    assert!(!is_local_peer(&from(Some("10.30.230.42:41234"))));
    assert!(!is_local_peer(&from(None)), "拿不到来源按非本机处理");
}

/// `ref0s` 按行上的 `dbnum` 取、升序原样写；没有 `dbnum` 的行不碰。
#[test]
fn dbnum_rows_carry_their_ref0s_from_the_skeleton() {
    let mut rows = vec![
        json!({ "dbnum": 7997, "db_type": "DESI" }),
        json!({ "dbnum": 8000, "db_type": "DESI" }),
        json!({ "note": "no dbnum here" }),
    ];
    annotate_ref0s(&mut rows, |dbnum| match dbnum {
        7997 => vec![24381, 24383],
        8000 => vec![24384],
        _ => Vec::new(),
    });
    assert_eq!(rows[0]["ref0s"], json!([24381, 24383]));
    assert_eq!(rows[1]["ref0s"], json!([24384]));
    assert!(rows[2].get("ref0s").is_none(), "没有 dbnum 的行不该被写");
}

/// `/dbnums` 每行的 `model_source` 只由行上的两枚水位与「该库的数据批次任务在不在跑」决定
/// （plan 2026-09-06 §8 R1；ADR-071 D8 水位相等，ADR-073 D2 收成两枚）；没有 `dbnum` 的行不碰；
/// 没有模型判决列的行（非 DESI、普查失败）不判「落后」。
#[test]
fn dbnum_rows_carry_their_model_source_from_the_single_predicate() {
    let mut rows = vec![
        json!({ "dbnum": 7997, "applied_sesno": 264 }),
        json!({ "dbnum": 8000, "applied_sesno": 285 }),
        json!({ "dbnum": 7999, "applied_sesno": 0 }),
        json!({ "note": "no dbnum here" }),
        json!({ "dbnum": 7998, "applied_sesno": 264, "model_sesno": 260 }),
        json!({ "dbnum": 7996, "applied_sesno": 264, "model_sesno": 264 }),
        json!({ "dbnum": 7995, "applied_sesno": 264, "model_sesno": 264 }),
    ];
    annotate_model_source(&mut rows, aios_database::options::DataFace::Ingest, |dbnum| {
        dbnum == 8000
    });
    assert_eq!(rows[0]["model_source"], "memory");
    assert_eq!(rows[0]["model_source_reason"], "model_watermark_unavailable");
    assert_eq!(rows[1]["model_source"], "memory");
    assert_eq!(rows[1]["model_source_reason"], "initialization_publishing");
    assert_eq!(rows[2]["model_source"], "memory");
    assert_eq!(rows[2]["model_source_reason"], "data_watermark_unestablished");
    assert!(rows[3].get("model_source").is_none(), "没有 dbnum 的行不该被写");
    assert_eq!(rows[4]["model_source"], "memory");
    assert_eq!(rows[4]["model_source_reason"], "model_lagging");
    assert_eq!(rows[5]["model_source"], "database");
    assert!(rows[5]["model_source_reason"].is_null());
    assert_eq!(rows[6]["model_source"], "database");
    assert!(rows[6]["model_source_reason"].is_null());
    let mut rows = vec![json!({ "dbnum": 7997, "applied_sesno": 264 })];
    annotate_model_source(&mut rows, aios_database::options::DataFace::ReadThrough, |_| false);
    assert_eq!(rows[0]["model_source"], "memory");
    assert_eq!(rows[0]["model_source_reason"], "read-through");
}

#[test]
fn lod_mesh_dir_maps_lod_to_a_policy_versioned_subdirectory_or_rejects() {
    let base = std::path::PathBuf::from("meshes");
    assert_eq!(lod_mesh_dir(base.clone(), 0).unwrap(), base);
    assert_eq!(lod_mesh_dir(base.clone(), 1).unwrap(), base.join(aios_database::model::mesh_lod1::LOD1_DIR));
    assert_eq!(
        lod_mesh_dir(base.clone(), 1).unwrap(),
        base.join(format!("lod1-v{}", aios_database::model::mesh_lod1::LOD1_POLICY_VERSION))
    );
    for other in [2u8, 7, u8::MAX] {
        let error = lod_mesh_dir(base.clone(), other).unwrap_err();
        assert_eq!(error.status, StatusCode::BAD_REQUEST, "lod={other}");
    }
}

#[test]
fn generation_root_sesnos_line_up_with_the_roots() {
    let roots = vec![
        "24381/100677".to_string(),
        "not-a-refno".to_string(),
        "24381_100700".to_string(),
        "24381/100800".to_string(),
    ];
    let sesnos = generation_root_sesnos(&roots, |known| {
        assert_eq!(
            known,
            [
                e3d_io::refno::RefNo::new(24381, 100677),
                e3d_io::refno::RefNo::new(24381, 100700),
                e3d_io::refno::RefNo::new(24381, 100800),
            ]
        );
        vec![Some(447), None, Some(440)]
    });
    assert_eq!(sesnos, vec![Some(447), None, None, Some(440)]);
    assert_eq!(json!(sesnos), json!([447, null, null, 440]));
}

#[test]
fn model_records_report_read_and_total_time_in_a_server_timing_header() {
    use aios_database::model::read_pool::{ReadReport, ReadTally, ReadVia};
    let [(name, value)] = records_timing(Duration::from_micros(123_456), Duration::from_millis(130), 1888, None);
    assert_eq!(name.as_str(), "server-timing");
    assert_eq!(value, "read;dur=123.5;desc=\"1888 rows\", total;dur=130.0");
    assert!(HeaderValue::from_str(&value).is_ok(), "头的值必须是合法的 HTTP 头: {value}");
    let mut pooled = ReadTally::default();
    pooled.add(ReadReport { via: ReadVia::Pool(4), waited: Duration::from_micros(1_300), });
    let [(_, value)] = records_timing(Duration::from_micros(123_456), Duration::from_millis(130), 1888, Some(&pooled));
    assert_eq!(
        value,
        "read;dur=123.5;desc=\"1888 rows\", total;dur=130.0, conn;dur=1.3;desc=\"pool-4\""
    );
    assert!(HeaderValue::from_str(&value).is_ok(), "{value}");
    let [(_, value)] = records_timing(Duration::from_millis(2), Duration::from_millis(3), 7, Some(&ReadTally::default()));
    assert_eq!(
        value,
        "read;dur=2.0;desc=\"7 rows\", total;dur=3.0, conn;dur=0.0;desc=\"none\""
    );
}

#[test]
fn cold_read_through_dbnums_include_mdb_design_files_without_duplicate_rows() {
    let mut rows = vec![json!({ "dbnum": 7999, "db_type": "DESI" })];
    let databases = vec![
        aios_database::model_domain::direct_tree::TreeDatabase {
            dbnum: 7997,
            db_type: "DESI".into(),
            file: std::path::PathBuf::from("ams7997_0001"),
            sesno: 264,
        },
        aios_database::model_domain::direct_tree::TreeDatabase {
            dbnum: 7999,
            db_type: "ISOD".into(),
            file: std::path::PathBuf::from("ams7999_0001"),
            sesno: 46,
        },
        aios_database::model_domain::direct_tree::TreeDatabase {
            dbnum: 8001,
            db_type: "ISOD".into(),
            file: std::path::PathBuf::from("ams8001_0001"),
            sesno: 8,
        },
    ];
    append_cold_read_through_dbnums(&mut rows, &databases);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["dbnum"], 7997);
    assert_eq!(rows[0]["db_type"], "DESI");
    assert_eq!(rows[0]["file_latest_sesno"], 264);
    assert_eq!(rows[0]["applied_sesno"], 0);
    assert_eq!(rows[1]["dbnum"], 7999);
    assert_eq!(rows[1]["db_type"], "DESI");
    assert_eq!(rows[2]["dbnum"], 8001);
    assert_eq!(rows[2]["db_type"], "ISOD");
}

#[test]
fn skeleton_dbnums_are_sufficient_for_startup_identity() {
    let rows = skeleton_dbnums(&[
        aios_database::model_domain::direct_tree::TreeDatabase {
            dbnum: 8000,
            db_type: "DESI".into(),
            file: std::path::PathBuf::from("ams8000_0001"),
            sesno: 444,
        },
        aios_database::model_domain::direct_tree::TreeDatabase {
            dbnum: 7997,
            db_type: "DESI".into(),
            file: std::path::PathBuf::from("ams7997_0001"),
            sesno: 155,
        },
    ]);
    assert_eq!(rows[0]["dbnum"], 7997);
    assert_eq!(rows[0]["db_type"], "DESI");
    assert_eq!(rows[0]["file_latest_sesno"], 155);
    assert_eq!(rows[1]["dbnum"], 8000);
}

/// 引导形状必须带上队列面板判灰的那一格。少了 `initialized`，`DbnumStatus` 按
#[test]
fn the_bootstrap_shape_carries_the_gate_material() {
    use aios_database::runtime_exec::dbnum_consistency::{ConsistencyObservation, ConsistencyVerdict, RootQuadrants};
    let mut rows = skeleton_dbnums(&[
        aios_database::model_domain::direct_tree::TreeDatabase {
            dbnum: 7352,
            db_type: "DESI".into(),
            file: std::path::PathBuf::from("ams7352_0001"),
            sesno: 50,
        },
        aios_database::model_domain::direct_tree::TreeDatabase {
            dbnum: 5100,
            db_type: "CATA".into(),
            file: std::path::PathBuf::from("ams5100_0001"),
            sesno: 7,
        },
    ]);
    let observations = std::collections::BTreeMap::from([(
        7352,
        ConsistencyObservation {
            applied_sesno: 50,
            initialized: true,
            verdict: ConsistencyVerdict::InSync {
                sesno: 50,
                time: None,
                caught_up_at: None,
                roots: RootQuadrants::default(),
            },
        },
    )]);
    annotate_skeleton_status(&mut rows, &observations);

    // `skeleton_dbnums` 按库号排序，所以按库号取行，不按下标。
    let row = |dbnum: u64| {
        rows.iter()
            .find(|row| row["dbnum"] == dbnum)
            .expect("这一行")
    };
    let desi = row(7352);
    assert_eq!(desi["initialized"], true, "这一格就是按钮的判据");
    assert_eq!(desi["applied_sesno"], 50);
    assert_eq!(desi["model_sesno"], 50);
    assert_eq!(desi["model_verdict"], "in_sync");
    for absent in ["blocked", "excluded", "anomaly"] {
        assert!(desi.get(absent).is_none(), "不补 {absent}");
    }
    let cata = row(5100);
    assert!(cata.get("initialized").is_none());
    assert!(cata.get("applied_sesno").is_none());
}

#[test]
fn the_bootstrap_shape_says_whether_a_library_is_excluded_and_why() {
    use aios_database::runtime_exec::manual_update::Exclusion;
    let mut rows = skeleton_dbnums(&[
        aios_database::model_domain::direct_tree::TreeDatabase {
            dbnum: 7997,
            db_type: "DESI".into(),
            file: std::path::PathBuf::from("ams7997_0001"),
            sesno: 447,
        },
        aios_database::model_domain::direct_tree::TreeDatabase {
            dbnum: 1112,
            db_type: "DESI".into(),
            file: std::path::PathBuf::from("ams1112_0001"),
            sesno: 748,
        },
    ]);
    annotate_exclusion(&mut rows, |db_type, dbnum| {
        assert_eq!(db_type, "DESI", "判定吃的是这一行自己的库类型");
        (dbnum == 1112).then(|| Exclusion {
            reason: "watch_dbnums",
            detail: "监听名单没点它".to_string(),
        })
    });
    let row = |dbnum: u64| {
        rows.iter()
            .find(|row| row["dbnum"] == dbnum)
            .expect("这一行")
    };
    assert_eq!(row(1112)["excluded"], true);
    assert_eq!(row(1112)["excluded_reason"], "watch_dbnums");
    assert_eq!(row(1112)["excluded_detail"], "监听名单没点它");
    assert_eq!(row(1112)["file_latest_sesno"], 748);
    assert_eq!(row(7997)["excluded"], false);
    assert!(row(7997)["excluded_reason"].is_null());
    assert!(row(7997)["excluded_detail"].is_null());
    assert!(row(7997).get("excluded_reason").is_some(), "没被排除也写出这一格（null），不留缺席");
}

#[tokio::test]
async fn timeout_does_not_cancel_background_work() {
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let (completed_tx, completed_rx) = tokio::sync::oneshot::channel();
    let result = await_background_without_cancelling(Duration::from_millis(1), async move {
        let _ = release_rx.await;
        let _ = completed_tx.send(());
    })
    .await;
    assert!(result.is_err(), "the caller should observe the timeout");
    release_tx.send(()).expect("background task should remain alive");
    tokio::time::timeout(Duration::from_secs(1), completed_rx)
        .await
        .expect("background task should complete after caller timeout").expect("background task should signal completion");
}

#[test]
fn health_advertises_the_dbnum_model_capabilities() {
    let capabilities = model_capabilities();
    assert_eq!(capabilities["dbnum_model_ensure"], true);
    assert_eq!(capabilities["dbnum_model_ready_roots"], true);
    assert_eq!(capabilities["model_lines"], true);
    assert_eq!(capabilities["model_records_batch_max_roots"], MAX_MODEL_RECORDS_ROOTS);
    assert_eq!(capabilities["mesh_formats"], json!(["mesh", "glb"]));
    assert_eq!(capabilities["mesh_batch_max_keys"], 1024);
    assert_eq!(capabilities["mesh_batch_max_bytes"], 32 * 1024 * 1024);
    assert_eq!(capabilities["room_complete_publication_ack"], true);
    assert!(
        matches!(
            capabilities["room_rebuild_executor"].as_str(),
            Some("memory" | "durable")
        ),
        "{capabilities}"
    );
}

#[test]
fn health_declares_node_versions_ancestor_placement() {
    let capabilities = model_capabilities();
    assert_eq!(capabilities["node_versions_ancestor_placement"], true);
    assert!(aios_database::history::node_versions::ANCESTOR_PLACEMENT_PROPAGATED);
}

/// `capabilities.mesh_purge_keeps_shared`（spec §4.1，GitHub #142）：清几何不带走别的根、别的库共用的东西。
#[test]
fn health_declares_that_purging_geometry_keeps_what_other_scopes_share() {
    let capabilities = model_capabilities();
    assert_eq!(capabilities["mesh_purge_keeps_shared"], true);
    assert!(aios_database::runtime_exec::mesh_purge::KEEPS_SHARED);
}

#[test]
fn health_declares_node_versions_since_fastpath() {
    let capabilities = model_capabilities();
    assert_eq!(capabilities["node_versions_since_fastpath"], true);
    assert!(aios_database::history::node_versions::SINCE_FASTPATH_ENABLED);
}

#[test]
fn model_cache_health_exposes_complete_memory_ledger() {
    let cache = aios_database::runtime_exec::runtime_status::model_cache_health(false);
    assert!(cache.get("process_memory").is_some(), "{cache}");
    assert!(cache["process_memory"].get("working_set_mb").is_some(), "{cache}");
    assert!(cache["process_memory"].get("commit_mb").is_some(), "{cache}");
    for key in [
        "mdb_read_store",
        "cata_closure_cache",
        "window_plan_cache",
        "resident_rooms",
        "aabb_tree_entries",
        "mdb_memory_store_elements",
    ] {
        assert!(cache.get(key).is_some(), "missing {key} in {cache}");
    }
    // 非阻塞读数：provider 锁被并行测试占住时是 null；读得到时必须带上限。
    match &cache["mdb_read_store"] {
        Value::Null => {}
        Value::Object(mdb_read) => {
            assert!(mdb_read.contains_key("max_entries"), "{cache}");
        }
        other => panic!("mdb_read_store must be null or object, got {other}"),
    }
}

/// AMS 验收第 5 条（2026-11-19）：起进程后、或监听范围 / 数据面 / 模型就绪一变，按库统计要从头采，
/// 头一份样本出来之前 /health 一直报 `degraded`，面板和升级自检把这当成「后端不健康」。
/// 还在采只给 `null`；采样出错、超过分项上限才记 `dbnum_consistency`。
#[test]
fn census_still_sampling_is_not_a_degraded_section() {
    use aios_database::runtime_exec::dbnum_consistency::ConsistencySummary;
    let sampling = HealthCensusCache { pending: true, started: Some(std::time::Instant::now()),..Default::default() };
    let mut degraded = Vec::new();
    assert_eq!(health_census_section(Some(sampling.reading()), &mut degraded), Value::Null);
    assert!(degraded.is_empty(), "头一份样本还在采不是降级: {degraded:?}");
    assert_eq!(health_status(&degraded, &[]), "ok");
    let failed = HealthCensusCache { error: Some("census query failed".into()),..Default::default() };
    let mut degraded = Vec::new();
    assert_eq!(health_census_section(Some(failed.reading()), &mut degraded), Value::Null);
    assert_eq!(degraded, ["dbnum_consistency"], "采样出错照旧记降级");
    let mut degraded = Vec::new();
    assert_eq!(health_census_section(None, &mut degraded), Value::Null);
    assert_eq!(degraded, ["dbnum_consistency"], "超过分项上限照旧记降级");
    let summary = ConsistencySummary::default();
    let refresh_failed = HealthCensusCache {
        value: Some((std::time::Instant::now(), summary.clone())),
        error: Some("a later refresh failed".into()),
        ..Default::default()
    };
    let mut degraded = Vec::new();
    assert_eq!(health_census_section(Some(refresh_failed.reading()), &mut degraded), json!(summary));
    assert!(degraded.is_empty(), "手里有样本时后一次刷新出错仍报这份样本: {degraded:?}");
}

#[test]
fn dbnum_model_roots_ready_flag_accepts_only_explicit_true_values() {
    for value in ["1", "true", "TRUE", " yes ", "on"] {
        assert!(query_flag(Some(value)), "{value:?}");
    }
    for value in ["0", "false", "no", "off", "anything", ""] {
        assert!(!query_flag(Some(value)), "{value:?}");
    }
    assert!(!query_flag(None));
}

/// `model-memory+rocksdb-fallback`。能不能回读只看路由判据。
#[test]
fn lagging_model_records_fall_back_to_durable_rows_per_root() {
    use aios_database::model_domain::model_read_route::{ MemoryReason, ModelReadRoute, ModelReadSource, };
    use e3d_io::refno::RefNo;
    let rn = |word1: u32| RefNo::new(24383, word1);
    let route = |source, reason| ModelReadRoute {
        dbnum: 7330,
        source,
        reason,
    };
    // 投影里：997 自己有回执；ZONE 900 名下有 997 / 998 两根；1013 落在 997 之下；1001 哪儿都没有。
    let has_receipt = |root: RefNo| root == rn(997) || root == rn(998);
    let under = |root: RefNo| {
        if root == rn(900) {
            vec![rn(997), rn(998)]
        } else {
            Vec::new()
        }
    };
    let above = |root: RefNo| (root == rn(1013)).then_some(rn(997));
    let names: Vec<String> = ["24383/997", "24383/900", "24383/1013", "24383/1001"].into_iter().map(String::from).collect();
    let parsed = [rn(997), rn(900), rn(1013), rn(1001)];
    let lagging = route(ModelReadSource::Memory, Some(MemoryReason::ModelLagging));
    let (expanded, fallback) = expand_requested_roots(&lagging, &names, &parsed, has_receipt, under, above);
    assert_eq!(
        expanded,
        vec![
            ("24383/997".to_string(), vec![RecordRead::Root(rn(997))]),
            (
                "24383/900".to_string(),
                vec![
                    RecordRead::DurableOutside { node: rn(900), shadowed: vec![rn(997), rn(998)], },
                    RecordRead::Root(rn(997)),
                    RecordRead::Root(rn(998)),
                ]
            ),
            (
                "24383/1013".to_string(),
                vec![RecordRead::UnderNode { root: rn(997), node: rn(1013), }]
            ),
            ("24383/1001".to_string(), vec![RecordRead::Root(rn(1001))]),
        ],
        "有回执的照读投影；ZONE 名下有回执的两根读投影、其余的读库上让开这两根之后的行；投影里与它无关的根整个回读"
    );
    assert_eq!(fallback, vec!["24383/900".to_string(), "24383/1001".to_string()], "点名读过库的请求节点：整个回读的，和只回读了一部分的");
    assert_eq!(records_source_label(&lagging, false, &fallback), "model-memory+rocksdb-fallback");
    for reason in [
        MemoryReason::InitializationPublishing,
        MemoryReason::DataWatermarkUnestablished,
    ] {
        let other = route(ModelReadSource::Memory, Some(reason));
        assert_eq!(
            expand_requested_roots(&other, &names, &parsed, has_receipt, under, above),
            (expanded.clone(), fallback.clone()),
            "{reason:?}"
        );
    }

    let read_through = route(ModelReadSource::Memory, Some(MemoryReason::ReadThrough));
    let (expanded, fallback) = expand_requested_roots(&read_through, &names, &parsed, has_receipt, under, above);
    assert_eq!(expanded[1], ("24383/900".to_string(), vec![RecordRead::Root(rn(997)), RecordRead::Root(rn(998))]));
    assert_eq!(expanded[3], ("24383/1001".to_string(), Vec::new()));
    assert!(fallback.is_empty());
    assert_eq!(records_source_label(&read_through, false, &fallback), "model-memory");
    let database = route(ModelReadSource::Database, None);
    let (expanded, fallback) = expand_requested_roots(&database, &names, &parsed, has_receipt, under, above);
    assert!(expanded
        .iter()
        .zip(parsed)
        .all(|((_, pieces), root)| pieces == &vec![RecordRead::Root(root)]));
    assert!(fallback.is_empty());
    assert_eq!(records_source_label(&database, false, &fallback), "model-database");
    assert_eq!(records_source_label(&database, true, &fallback), "rocksdb+memory-overlay");
}

#[test]
fn a_node_inside_a_receipted_root_reads_only_what_is_under_it() {
    use aios_database::model_domain::model_read_route::{ MemoryReason, ModelReadRoute, ModelReadSource, };
    use e3d_io::refno::RefNo;
    let rn = |word1: u32| RefNo::new(23714, word1);
    let has_receipt = |root: RefNo| root == rn(804);
    let under = |root: RefNo| {
        if root == rn(812) {
            vec![rn(804)]
        } else {
            Vec::new()
        }
    };
    let above = |root: RefNo| (root == rn(812)).then_some(rn(804));
    let names = vec!["23714/812".to_string()];
    let parsed = [rn(812)];
    for reason in [
        MemoryReason::ModelLagging,
        MemoryReason::InitializationPublishing,
        MemoryReason::DataWatermarkUnestablished,
        MemoryReason::ReadThrough,
    ] {
        let route = ModelReadRoute { dbnum: 7330, source: ModelReadSource::Memory, reason: Some(reason), };
        let (expanded, fallback) = expand_requested_roots(&route, &names, &parsed, has_receipt, under, above);
        assert_eq!(
            expanded,
            vec![(
                "23714/812".to_string(),
                vec![RecordRead::UnderNode { root: rn(804), node: rn(812), }]
            )],
            "{reason:?}"
        );
        assert!(fallback.is_empty(), "那一根的快照是完整的，不用回读：{reason:?}");
    }
}

#[test]
fn a_node_with_some_receipted_roots_reads_the_rest_from_durable_rows() {
    use aios_database::model_domain::model_read_route::{ MemoryReason, ModelReadRoute, ModelReadSource, };
    use e3d_io::refno::RefNo;
    let rn = |word1: u32| RefNo::new(23714, word1);
    let lagging = ModelReadRoute { dbnum: 7330, source: ModelReadSource::Memory, reason: Some(MemoryReason::ModelLagging), };
    let has_receipt = |root: RefNo| root == rn(804);
    let under = |root: RefNo| {
        if root == rn(1) {
            vec![rn(804)]
        } else {
            Vec::new()
        }
    };
    let above = |_: RefNo| None;
    let names: Vec<String> = ["23714/1", "23714/2"].into_iter().map(String::from).collect();
    let (expanded, fallback) = expand_requested_roots(&lagging, &names, &[rn(1), rn(2)], has_receipt, under, above);
    assert_eq!(
        expanded,
        vec![
            (
                "23714/1".to_string(),
                vec![
                    RecordRead::DurableOutside { node: rn(1), shadowed: vec![rn(804)], },
                    RecordRead::Root(rn(804)),
                ]
            ),
            ("23714/2".to_string(), vec![RecordRead::Root(rn(2))]),
        ]
    );
    assert_eq!(fallback, names, "两个节点都读过库");
    assert_eq!(expanded[0].1[0].projection_root(), None);
    assert_eq!(expanded[0].1[1].projection_root(), Some(rn(804)));
}

/// 字段名就是契约：plant-ui 与 plant3d-web 各有一条测试把它们读的字段名硬编码成清单、注释指回
/// 默认只比对、不重写；设环境变量 `UPDATE_GROUP_CONTRACT=1` 跑一次才重写基准。
fn assert_group_contract(name: &str, body: &Value) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/group-contract").join(name);
    let actual = format!("{}\n", serde_json::to_string_pretty(body).unwrap());
    if std::env::var_os("UPDATE_GROUP_CONTRACT").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!("{}: {error}（UPDATE_GROUP_CONTRACT=1 生成基准）", path.display())
    });
    assert_eq!(
        expected.replace("\r\n", "\n"),
        actual,
        "{name} 与基准不一致：回执形状变了，基准和两个前端的字段名清单要一起改"
    );
}

fn group_contract_store() -> aios_database::model_domain::group_membership::fake_store::FakeStore {
    let r = RefU64::from_two_nums;
    let mut store = aios_database::model_domain::group_membership::fake_store::FakeStore::default();
    store.add(r(1, 1), "WORL", &[r(1, 2)]);
    store.add(r(1, 2), "SITE", &[r(1, 3)]);
    store.add(r(1, 3), "ZONE", &[r(1, 4)]);
    store.add(r(1, 4), "BRAN", &[r(1, 6)]);
    store.add(r(1, 6), "VALV", &[]);
    store.add(r(3, 1), "WORL", &[r(3, 2)]);
    store.add(r(3, 2), "SITE", &[r(3, 5)]);
    store.add(r(3, 5), "EQUI", &[]);
    store.add(r(2, 1), "WORL", &[r(2, 10)]);
    store.add(r(2, 10), "GPWL", &[r(2, 11), r(2, 20)]);
    store.add(r(2, 11), "GPSET", &[r(2, 12), r(2, 13), r(2, 14), r(2, 15), r(2, 16), r(2, 17)]);
    store.item(r(2, 12), Some(r(1, 4)));
    store.item(r(2, 13), Some(r(3, 5)));
    store.item(r(2, 14), Some(r(1, 6)));
    store.item(r(2, 15), None);
    store.item(r(2, 16), Some(r(9, 1)));
    store.item(r(2, 17), Some(r(1, 99)));
    store.add(r(2, 20), "GPSET", &[r(2, 21)]);
    store.item(r(2, 21), Some(r(1, 98)));
    store.foreign.insert(9);
    store
}

fn group_contract_dbnum(refno: RefU64) -> Option<u32> {
    match refno.0 >> 32 {
        1 => Some(7001),
        2 => Some(7002),
        3 => Some(7003),
        _ => None,
    }
}

fn group_contract_row(refno: RefU64, order: usize) -> aios_core::pdms_types::EleTreeNode {
    let r = RefU64::from_two_nums;
    let (noun, name, owner, children_count) = if refno == r(1, 3) {
        ("ZONE", "/PIPE-100", r(1, 2), 1)
    } else if refno == r(1, 4) {
        ("BRAN", "/PIPE-100/B1", r(1, 3), 1)
    } else if refno == r(1, 6) {
        ("VALV", "/PIPE-100/B1/V1", r(1, 4), 0)
    } else if refno == r(3, 5) {
        ("EQUI", "/P-201", r(3, 2), 0)
    } else if refno == r(1, 8) {
        ("ZONE", "/PIPE-100/Z1", r(1, 3), 0)
    } else {
        panic!("夹具里没有 {refno}")
    };
    aios_core::pdms_types::EleTreeNode {
        refno: RefnoEnum::from(refno),
        noun: noun.into(),
        name: name.into(),
        owner: RefnoEnum::from(owner),
        order: u16::try_from(order).unwrap(),
        children_count,
        ..Default::default()
    }
}

/// 真库的 `scosel_scope` 是「逐库 `DbIndexes` 跨库并集」，这里把同一份语义压成两张
/// HashMap——契约快照要钉的是**响应形状**，不该为了它去读 98 个 DESI 库（单次建索引
#[derive(Default)]
struct ContractScope {
    texts: std::collections::HashMap<(u32, String), std::collections::HashSet<RefU64>>,
    nouns: std::collections::HashMap<u32, std::collections::HashSet<RefU64>>,
}

impl ContractScope {
    fn with_text(mut self, attr_hash: u32, text: &str, refnos: &[RefU64]) -> Self {
        self.texts.insert((attr_hash, text.to_string()), refnos.iter().copied().collect());
        self
    }

    fn with_noun(mut self, noun_hash: u32, refnos: &[RefU64]) -> Self {
        self.nouns.insert(noun_hash, refnos.iter().copied().collect());
        self
    }
}

impl aios_scosel::scosel_eval::ScoselScope for ContractScope {
    fn refnos_with_attr_text(&self, attr_hash: u32, text: &str) -> std::collections::HashSet<RefU64> {
        self.texts
            .get(&(attr_hash, text.to_string()))
            .cloned()
            .unwrap_or_default()
    }

    fn refnos_of_noun(&self, noun_hash: u32) -> std::collections::HashSet<RefU64> {
        self.nouns.get(&noun_hash).cloned().unwrap_or_default()
    }
}

const CONTRACT_ZONE_HASH: u32 = 640_493;

///    于是回执里多一条 `scosel_unsupported` 槽。VAL-CONTRACT-005 要求「unresolved 里若有
///    规则槽，原因码是 scosel_unsupported / scosel_eval_failed」，不真的放一条规则槽进去，
fn group_contract_rule_store() -> aios_database::model_domain::group_membership::fake_store::FakeStore
{
    use aios_scosel::scosel::{
        ATTR_TYPE_TEXT, AttributeWrt, IdExpr, Scosel, ScoselExpr, ScoselRule, encode,
    };
    use aios_scosel::scosel_eval::desc_attribute_hash;
    let r = RefU64::from_two_nums;
    let mut store = group_contract_store();
    store.add(r(1, 8), "ZONE", &[]);
    let desc_rule = ScoselRule {
        class_noun: CONTRACT_ZONE_HASH,
        filter: ScoselExpr::StrEq(
            Box::new(ScoselExpr::Attr {
                attr_type: ATTR_TYPE_TEXT,
                hash: desc_attribute_hash(),
                start_subscript: 1,
                end_subscript: 120,
                int_qualifier: 0,
                of: Some(IdExpr { words: vec![2, CONTRACT_ZONE_HASH as i32, 6], }),
                wrt: AttributeWrt::None,
            }),
            Box::new(ScoselExpr::Text("AREA01PIPE".into())),
        ),
    };
    let name_rule = ScoselRule {
        class_noun: CONTRACT_ZONE_HASH,
        filter: ScoselExpr::StrEq(
            Box::new(ScoselExpr::Attr {
                attr_type: ATTR_TYPE_TEXT,
                hash: 639_374, // NAME：求值器只认 DESC，这条必然进 unsupported
                start_subscript: 1,
                end_subscript: 120,
                int_qualifier: 0,
                of: None,
                wrt: AttributeWrt::None,
            }),
            Box::new(ScoselExpr::Text("PIPE-100".into())),
        ),
    };
    let rule = Scosel { classes: Vec::new(), rules: vec![desc_rule, name_rule], };
    store.scosel(r(2, 11), &encode(&rule));
    store
}

fn group_contract_rule_scope() -> ContractScope {
    use aios_scosel::scosel_eval::desc_attribute_hash;
    let r = RefU64::from_two_nums;
    ContractScope::default()
        .with_text(desc_attribute_hash(), "AREA01PIPE", &[r(1, 8)])
        .with_noun(CONTRACT_ZONE_HASH, &[r(1, 3), r(1, 8)])
}

fn contract_layer(
    members: aios_database::model_domain::group_membership::GroupMembers,
) -> aios_database::model_domain::direct_tree::ResolvedChildren {
    use aios_database::model_domain::direct_tree::{ResolvedChild, ResolvedChildren};
    ResolvedChildren {
        nodes: members
            .members
            .iter()
            .enumerate()
            .map(|(order, member)| ResolvedChild {
                node: group_contract_row(member.element(), order),
                via: member.via(),
                rule: member.is_rule(),
            })
            .collect(),
        unresolved: members.unresolved,
    }
}

#[test]
fn resolved_children_of_a_gpset_match_the_group_contract() {
    use aios_database::model_domain::group_membership::resolved_members_on;
    let gpset = RefU64::from_two_nums(2, 11);
    let resolved = resolved_members_on(&group_contract_store(), gpset).unwrap();
    let layer = contract_layer(resolved);
    let body = resolved_children_body(gpset, &layer, group_contract_dbnum).unwrap();
    let reasons: Vec<&str> = body["unresolved"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|slot| slot["reason"].as_str())
        .collect();
    assert_eq!(reasons, ["gpref_missing", "db_not_in_mdb", "target_missing"], "{body}");
    assert_eq!(
        body["unresolved"][2],
        json!({"via": "2_17", "target": "1_99", "reason": "target_missing"}),
        "{body}"
    );
    assert_group_contract("tree-children-resolved-gpset.json", &body);
}

/// VAL-CONTRACT-004：开关**显式关闭**时的基准必须与现有 `tree-children-resolved-gpset.json` 逐字相同。
/// 两份基准文件内容相同是**有意为之**：`tree-children-resolved-gpset-switch-off.json`
/// 与 `tree-children-resolved-gpset.json` 逐字相同，差异只在文件名与它背后的场景。
#[test]
fn resolved_children_with_the_switch_off_match_the_group_contract_word_for_word() {
    use aios_database::model_domain::group_membership::{ resolved_members_on, resolved_members_with_policy, };
    let r = RefU64::from_two_nums;
    let gpset = r(2, 11);
    let scope = group_contract_rule_scope();
    let body = {
        let resolved = resolved_members_with_policy(&group_contract_rule_store(), gpset, Some(&scope), false).unwrap();
        assert_eq!(
            resolved,
            resolved_members_on(&group_contract_store(), gpset).unwrap(),
            "显式关闭时必须与纯存储成员解析逐字相同（多一个规则成员就说明判据顺序错了）"
        );
        assert!(
            resolved.members.iter().all(|member| !member.is_rule()),
            "显式关闭时不许出现规则成员：{:?}",
            resolved.members
        );
        resolved_children_body(gpset, &contract_layer(resolved), group_contract_dbnum).unwrap()
    };
    assert_group_contract("tree-children-resolved-gpset-switch-off.json", &body);
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/group-contract");
    let read = |name: &str| {
        std::fs::read_to_string(dir.join(name))
            .unwrap_or_else(|error| panic!("{name}: {error}"))
            .replace("\r\n", "\n")
    };
    assert_eq!(
        read("tree-children-resolved-gpset-switch-off.json"),
        read("tree-children-resolved-gpset.json"),
        "显式关闭的基准必须与现有分组契约基准逐字相同"
    );
}

/// 4. 规则里有一条非 `DESC` 属性的规则，产出 `scosel_unsupported` 槽——规则槽的原因码
///    只能是 `scosel_unsupported` / `scosel_eval_failed` 这两个之一。
#[test]
fn resolved_children_of_a_gpset_with_rules_match_the_group_contract() {
    use aios_database::model_domain::group_membership::resolved_members_with_policy;
    let r = RefU64::from_two_nums;
    let gpset = r(2, 11);
    let scope = group_contract_rule_scope();
    let resolved = resolved_members_with_policy(&group_contract_rule_store(), gpset, Some(&scope), true).unwrap();
    let rule_members: Vec<RefU64> = resolved
        .members
        .iter()
        .filter(|member| member.is_rule())
        .map(|member| member.element())
        .collect();
    assert_eq!(rule_members, vec![r(1, 8)], "规则只应命中 ZONE 1/8（1/3 虽是 ZONE 但 DESC 不匹配，交集把它筛掉）");
    let body = resolved_children_body(gpset, &contract_layer(resolved), group_contract_dbnum).unwrap();
    let rule_row = body["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["refno"] == json!("1_8"))
        .unwrap_or_else(|| panic!("规则成员 1_8 不在回执里：{body}"));
    assert_eq!(rule_row["via"], Value::Null, "{body}");
    assert_eq!(rule_row["secondary"], json!(true), "{body}");
    assert_eq!(rule_row["rule"], json!(true), "{body}");

    // 规则槽的原因码只能是 scosel_unsupported / scosel_eval_failed。
    let rule_reasons: Vec<&str> = body["unresolved"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|slot| slot["reason"].as_str())
        .filter(|reason| reason.starts_with("scosel_"))
        .collect();
    assert_eq!(rule_reasons, ["scosel_unsupported"], "非 DESC 属性的规则必须落成 scosel_unsupported 槽：{body}");
    assert_group_contract("tree-children-resolved-gpset-with-rules.json", &body);
}

/// `if let (Some(via), Some(object))` 上，规则成员（`via == None`）三键全丢，`rule: true`
#[test]
fn the_three_member_keys_are_decided_per_row_kind() {
    use aios_database::model_domain::direct_tree::{ResolvedChild, ResolvedChildren};
    let r = RefU64::from_two_nums;
    let layer = ResolvedChildren {
        nodes: vec![
            ResolvedChild { node: group_contract_row(r(1, 3), 0), via: None, rule: false, },
            ResolvedChild { node: group_contract_row(r(1, 4), 1), via: Some(r(2, 12)), rule: false, },
            ResolvedChild { node: group_contract_row(r(1, 6), 2), via: None, rule: true, },
        ],
        unresolved: Vec::new(),
    };
    let body = resolved_children_body(r(1, 2), &layer, group_contract_dbnum).unwrap();
    let nodes = body["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 3, "{body}");
    let main = nodes[0].as_object().unwrap();
    for key in ["via", "secondary", "rule"] {
        assert!(!main.contains_key(key), "主链子节点不该出现 {key} 键（是缺失，不是 null）：{}", nodes[0]);
    }

    assert_eq!(nodes[1]["via"], json!("2_12"), "{}", nodes[1]);
    assert_eq!(nodes[1]["secondary"], json!(true), "{}", nodes[1]);
    assert_eq!(nodes[1]["rule"], json!(false), "{}", nodes[1]);
    assert!(nodes[2].as_object().unwrap().contains_key("via"), "规则成员的 via 键必须出现（值为 null，不是省略）：{}", nodes[2]);
    assert_eq!(nodes[2]["via"], Value::Null, "{}", nodes[2]);
    assert_eq!(nodes[2]["secondary"], json!(true), "{}", nodes[2]);
    assert_eq!(nodes[2]["rule"], json!(true), "{}", nodes[2]);
}

/// 覆盖范围要说清：这条从 `resolved_members_with_rules`（真 decode + 真 evaluate）起，
/// `the_three_consumers_see_rule_members_when_the_switch_is_on` 的 `all(row.rule)` 断言覆盖
/// （它需要真库，`#[ignore]`）。
#[test]
fn a_rule_member_reaches_the_response_with_all_three_keys() {
    use aios_database::model_domain::direct_tree::{ResolvedChild, ResolvedChildren};
    use aios_database::model_domain::group_membership::fake_store::FakeStore;
    use aios_scosel::scosel::{
        ATTR_TYPE_TEXT, AttributeWrt, IdExpr, Scosel, ScoselExpr, ScoselRule, encode,
    };
    use aios_scosel::scosel_eval::{ScoselScope, desc_attribute_hash};

    #[derive(Default)]
    struct FixtureScope {
        texts: std::collections::HashMap<(u32, String), std::collections::HashSet<RefU64>>,
        nouns: std::collections::HashMap<u32, std::collections::HashSet<RefU64>>,
    }
    impl ScoselScope for FixtureScope {
        fn refnos_with_attr_text(&self, attr_hash: u32, text: &str) -> std::collections::HashSet<RefU64> {
            self.texts
                .get(&(attr_hash, text.to_string()))
                .cloned()
                .unwrap_or_default()
        }
        fn refnos_of_noun(&self, noun_hash: u32) -> std::collections::HashSet<RefU64> {
            self.nouns.get(&noun_hash).cloned().unwrap_or_default()
        }
    }

    const ZONE_HASH: u32 = 640_493;
    let r = RefU64::from_two_nums;
    let mut store = FakeStore::default();
    store.add(r(2, 1), "WORL", &[r(2, 10)]);
    store.add(r(2, 10), "GPWL", &[r(2, 11)]);
    store.add(r(2, 11), "GPSET", &[]);
    store.add(r(1, 1), "WORL", &[r(1, 2)]);
    store.add(r(1, 2), "SITE", &[r(1, 3)]);
    store.add(r(1, 3), "ZONE", &[]);
    let rule = Scosel {
        classes: Vec::new(),
        rules: vec![ScoselRule {
            class_noun: ZONE_HASH,
            filter: ScoselExpr::StrEq(
                Box::new(ScoselExpr::Attr {
                    attr_type: ATTR_TYPE_TEXT,
                    hash: desc_attribute_hash(),
                    start_subscript: 1,
                    end_subscript: 120,
                    int_qualifier: 0,
                    of: Some(IdExpr { words: vec![2, ZONE_HASH as i32, 6], }),
                    wrt: AttributeWrt::None,
                }),
                Box::new(ScoselExpr::Text("AREA01PIPE".into())),
            ),
        }],
    };
    store.scosel(r(2, 11), &encode(&rule));
    let mut scope = FixtureScope::default();
    scope.texts.insert((desc_attribute_hash(), "AREA01PIPE".to_string()), [r(1, 3)].into_iter().collect());
    scope.nouns.insert(ZONE_HASH, [r(1, 3)].into_iter().collect());
    let resolved = aios_database::model_domain::group_membership::resolved_members_with_policy(
        &store,
        r(2, 11),
        Some(&scope),
        true,
    )
    .unwrap();
    assert_eq!(resolved.members.len(), 1, "{:?}", resolved.members);
    assert!(resolved.members[0].is_rule(), "夹具只挂了规则，成员必须来自规则求值");
    assert!(resolved.unresolved.is_empty(), "{:?}", resolved.unresolved);
    let layer = ResolvedChildren {
        nodes: resolved
            .members
            .iter()
            .enumerate()
            .map(|(order, member)| ResolvedChild {
                node: group_contract_row(member.element(), order),
                via: member.via(),
                rule: member.is_rule(),
            })
            .collect(),
        unresolved: resolved.unresolved,
    };
    let body = resolved_children_body(r(2, 11), &layer, group_contract_dbnum).unwrap();
    let row = &body["nodes"][0];
    assert_eq!(row["refno"], json!("1_3"), "{body}");
    assert!(row.as_object().unwrap().contains_key("via"), "规则成员的 via 键必须出现：{body}");
    assert_eq!(row["via"], Value::Null, "{body}");
    assert_eq!(row["secondary"], json!(true), "{body}");
    assert_eq!(row["rule"], json!(true), "{body}");
}

#[test]
fn secondary_parents_on_the_ancestor_chain_match_the_group_contract() {
    use aios_database::model_domain::group_membership::GroupIndex;
    let r = RefU64::from_two_nums;
    let store = group_contract_store();
    let index = GroupIndex::build(&store, &[r(1, 1), r(2, 1), r(3, 1)]).unwrap();
    let chain: Vec<RefnoEnum> = [r(1, 6), r(1, 4), r(1, 3), r(1, 2), r(1, 1)].into_iter().map(RefnoEnum::from).collect();
    let secondary_parents = tree_secondary_parents(
        &chain,
        |refno| Ok(index.parents_of(refno).to_vec()),
        |group| (group == r(2, 11)).then(|| "/GROUP-PUMPS".to_string()),
    );
    let body = tree_ancestors_body(chain, secondary_parents);
    assert_eq!(body["secondary_parents"].as_array().map(Vec::len), Some(2), "{body}");
    assert_group_contract("tree-ancestors-secondary-parents.json", &body);
}

#[test]
fn a_rule_hit_secondary_parent_sets_rule_and_keeps_via_null() {
    use aios_database::model_domain::group_membership::fake_store::FakeStore;
    use aios_database::model_domain::group_membership::GroupIndex;
    use aios_scosel::scosel::{
        ATTR_TYPE_TEXT, AttributeWrt, IdExpr, Scosel, ScoselExpr, ScoselRule, encode,
    };
    use aios_scosel::scosel_eval::{ScoselScope, desc_attribute_hash};

    #[derive(Default)]
    struct FixtureScope {
        texts: std::collections::HashMap<(u32, String), std::collections::HashSet<RefU64>>,
        nouns: std::collections::HashMap<u32, std::collections::HashSet<RefU64>>,
    }
    impl ScoselScope for FixtureScope {
        fn refnos_with_attr_text(&self, attr_hash: u32, text: &str) -> std::collections::HashSet<RefU64> {
            self.texts
                .get(&(attr_hash, text.to_string()))
                .cloned()
                .unwrap_or_default()
        }
        fn refnos_of_noun(&self, noun_hash: u32) -> std::collections::HashSet<RefU64> {
            self.nouns.get(&noun_hash).cloned().unwrap_or_default()
        }
    }

    const ZONE_HASH: u32 = 640_493;
    let r = RefU64::from_two_nums;
    let mut store = FakeStore::default();
    store.add(r(2, 1), "WORL", &[r(2, 10)]);
    store.add(r(2, 10), "GPWL", &[r(2, 11)]);
    store.add(r(2, 11), "GPSET", &[r(2, 12)]);
    store.item(r(2, 12), Some(r(1, 4)));
    store.add(r(1, 3), "ZONE", &[]);
    store.add(r(1, 4), "BRAN", &[]);
    let rule = Scosel {
        classes: Vec::new(),
        rules: vec![ScoselRule {
            class_noun: ZONE_HASH,
            filter: ScoselExpr::StrEq(
                Box::new(ScoselExpr::Attr {
                    attr_type: ATTR_TYPE_TEXT,
                    hash: desc_attribute_hash(),
                    start_subscript: 1,
                    end_subscript: 120,
                    int_qualifier: 0,
                    of: Some(IdExpr { words: vec![2, ZONE_HASH as i32, 6], }),
                    wrt: AttributeWrt::None,
                }),
                Box::new(ScoselExpr::Text("AREA01PIPE".into())),
            ),
        }],
    };
    store.scosel(r(2, 11), &encode(&rule));
    let mut scope = FixtureScope::default();
    scope.texts.insert((desc_attribute_hash(), "AREA01PIPE".to_string()), [r(1, 3)].into_iter().collect());
    scope.nouns.insert(ZONE_HASH, [r(1, 3)].into_iter().collect());
    let index = GroupIndex::build_with_policy(&store, &[r(2, 1)], Some(&scope), true).unwrap();
    let chain: Vec<RefnoEnum> = [r(1, 4), r(1, 3)].into_iter().map(RefnoEnum::from).collect();
    let rows = tree_secondary_parents(
        &chain,
        |refno| Ok(index.parents_of(refno).to_vec()),
        |group| (group == r(2, 11)).then(|| "/GROUP-PUMPS".to_string()),
    )
    .expect("反查表应可用");
    assert_eq!(rows.len(), 2, "{rows:?}");
    let explicit = &rows[0];
    assert_eq!(explicit["member"], json!("1_4"));
    assert_eq!(explicit["via"], json!("2_12"));
    assert_eq!(explicit["group"], json!("2_11"));
    assert_eq!(explicit["group_noun"], json!("GPSET"));
    assert!(!explicit.as_object().unwrap().contains_key("rule"), "显式成员不增加 rule 键：{explicit}");
    let rule_row = &rows[1];
    assert_eq!(rule_row["member"], json!("1_3"));
    assert!(rule_row.as_object().unwrap().contains_key("via"), "规则反查的 via 键必须出现：{rule_row}");
    assert_eq!(rule_row["via"], Value::Null, "{rule_row}");
    assert_eq!(rule_row["rule"], json!(true), "{rule_row}");
    assert_eq!(rule_row["group_name"], json!("/GROUP-PUMPS"));
}

#[test]
fn group_generate_receipts_match_the_group_contract() {
    use aios_database::model_domain::direct_tree::GroupGenerationScope;
    use aios_database::model_domain::generation_root::{GenerationRoot, GenerationRootKind};
    use aios_database::model_domain::group_membership::expand_group_on;
    use aios_database::model_domain::model_read_route::{ MemoryReason, ModelReadRoute, ModelReadSource, };
    let r = RefU64::from_two_nums;
    let store = group_contract_store();
    let root = |refno: RefU64| {
        let row = group_contract_row(refno, 0);
        GenerationRoot { root: row.refno, noun: row.noun, name: row.name, kind: GenerationRootKind::DeliveryUnit, }
    };
    let expanded = expand_group_on(&store, r(2, 11)).unwrap();
    let scope = GroupGenerationScope {
        members: expanded.members,
        roots: vec![root(r(1, 4)), root(r(3, 5))],
        unresolved: expanded.unresolved,
    };
    let routed = vec![
        (
            ModelReadRoute { dbnum: 7001, source: ModelReadSource::Database, reason: None, },
            vec![scope.roots[0].clone()],
        ),
        (
            ModelReadRoute { dbnum: 7003, source: ModelReadSource::Memory, reason: Some(MemoryReason::ModelLagging), },
            vec![scope.roots[1].clone()],
        ),
    ];
    let routes = routed
        .iter()
        .map(|(route, roots)| group_route_entry(route, roots))
        .collect();
    let tally = GroupGenerateTally {
        model_instance_count: 14,
        generated_instance_count: 14,
        cached_root_count: 1,
        generated_root_count: 1,
        failed_roots: Vec::new(),
    };
    let requested = RefnoEnum::from(r(2, 11)).to_pdms_str();
    let body = group_generate_receipt(&requested, "GPSET".into(), &scope, tally, &routed, routes).unwrap();
    assert_eq!(body["generation_root_count"], 2, "{body}");
    assert_group_contract("model-generate-gpset.json", &body);
    let expanded = expand_group_on(&store, r(2, 20)).unwrap();
    let scope = GroupGenerationScope { members: expanded.members, roots: Vec::new(), unresolved: expanded.unresolved, };
    let tally = GroupGenerateTally {
        model_instance_count: 0,
        generated_instance_count: 0,
        cached_root_count: 0,
        generated_root_count: 0,
        failed_roots: Vec::new(),
    };
    let requested = RefnoEnum::from(r(2, 20)).to_pdms_str();
    let body = group_generate_receipt(&requested, "GPSET".into(), &scope, tally, &[], Vec::new()).unwrap();
    assert_eq!(body["generation_roots"], json!([]), "{body}");
    assert_eq!(body["unresolved_count"], 1, "{body}");
    assert_group_contract("model-generate-gpset-empty.json", &body);
}

#[test]
fn group_records_match_the_group_contract() {
    use aios_database::model_domain::group_membership::expand_group_on;
    use aios_database::model_domain::model_read_route::{ MemoryReason, ModelReadRoute, ModelReadSource, };
    use aios_database::model::record_reader::ModelRecord;
    let r = RefU64::from_two_nums;
    let scope = expand_group_on(&group_contract_store(), r(2, 11)).unwrap();
    let record = |refno: RefU64, owner: RefU64, generic: &str| ModelRecord {
        inst: aios_core::GeomInstQuery {
            refno: RefnoEnum::from(refno),
            old_refno: None,
            owner: RefnoEnum::from(owner),
            world_aabb: parry3d::bounding_volume::Aabb::new(
                parry3d::math::Point::origin(),
                parry3d::math::Point::new(100.0, 100.0, 100.0),
            ),
            world_trans: Default::default(),
            insts: vec![aios_core::ModelHashInst {
                geo_hash: format!("{}-{}", generic.to_lowercase(), refno.0 as u32),
                ..Default::default()
            }],
            has_neg: false,
            generic: generic.into(),
            pts: None,
            date: None,
        },
        tube: None,
        model_session: None,
    };
    let name = |refno: RefU64| RefnoEnum::from(refno).to_pdms_str();
    let by_member = std::collections::HashMap::from([
        (name(r(1, 4)), vec![record(r(1, 6), r(1, 4), "VALV")]),
        (name(r(3, 5)), vec![record(r(3, 5), r(3, 2), "EQUI")]),
        (name(r(1, 6)), vec![record(r(1, 6), r(1, 4), "VALV")]),
    ]);
    let database = ModelReadRoute { dbnum: 7001, source: ModelReadSource::Database, reason: None, };
    let memory = ModelReadRoute { dbnum: 7003, source: ModelReadSource::Memory, reason: Some(MemoryReason::ModelLagging), };
    let fetched = GroupRecordsFetch {
        by_member,
        routes: vec![
            group_records_route(7001, "model-database", &database),
            group_records_route(7003, "model-memory", &memory),
        ],
        routed: vec![database, memory],
        sources: vec!["model-database", "model-memory"],
        durable_fallback_roots: Vec::new(),
        incomplete_roots: Vec::new(),
    };
    let body = group_records_body(&name(r(2, 11)), &scope, fetched, 0, Vec::new(), 0, 500);
    assert_eq!(body["total"], 2, "{body}");
    assert_eq!(body["source"], "mixed", "{body}");
    assert_group_contract("model-records-gpset.json", &body);
}

#[test]
fn group_receipts_carry_the_unresolved_detail_on_both_endpoints() {
    use aios_database::model_domain::direct_tree::GroupGenerationScope;
    use aios_database::model_domain::group_membership::expand_group_on;
    let r = RefU64::from_two_nums;
    let expanded = expand_group_on(&group_contract_store(), r(2, 11)).unwrap();
    assert_eq!(expanded.unresolved.len(), 3, "{:?}", expanded.unresolved);
    let scope = GroupGenerationScope {
        members: expanded.members.clone(),
        roots: Vec::new(),
        unresolved: expanded.unresolved.clone(),
    };
    let tally = GroupGenerateTally {
        model_instance_count: 0,
        generated_instance_count: 0,
        cached_root_count: 0,
        generated_root_count: 0,
        failed_roots: Vec::new(),
    };
    let requested = RefnoEnum::from(r(2, 11)).to_pdms_str();
    let generate = group_generate_receipt(&requested, "GPSET".into(), &scope, tally, &[], Vec::new()).unwrap();
    let records_scope = expand_group_on(&group_contract_store(), r(2, 11)).unwrap();
    let fetched = GroupRecordsFetch {
        by_member: std::collections::HashMap::new(),
        routes: Vec::new(),
        routed: Vec::new(),
        sources: Vec::new(),
        durable_fallback_roots: Vec::new(),
        incomplete_roots: Vec::new(),
    };
    let records = group_records_body(&requested, &records_scope, fetched, 0, Vec::new(), 0, 500);
    let triples =
        |body: &Value| -> std::collections::BTreeSet<(String, Option<String>, String)> {
            body["unresolved"]
                .as_array()
                .unwrap_or_else(|| panic!("回执必须带 unresolved 数组：{body}"))
                .iter()
                .map(|slot| {
                    (
                        slot["via"].as_str().unwrap().to_string(),
                        slot["target"].as_str().map(str::to_string),
                        slot["reason"].as_str().unwrap().to_string(),
                    )
                })
                .collect()
        };
    let generate_triples = triples(&generate);
    let records_triples = triples(&records);
    assert_eq!(
        generate_triples, records_triples,
        "generate 与 records 对同一分组的 unresolved 必须同源：\ngenerate={generate}\nrecords={records}"
    );
    let expected: std::collections::BTreeSet<(String, Option<String>, String)> = [
        ("2_15".to_string(), None, "gpref_missing".to_string()),
        ("2_16".to_string(), Some("9_1".to_string()), "db_not_in_mdb".to_string()),
        ("2_17".to_string(), Some("1_99".to_string()), "target_missing".to_string()),
    ]
    .into_iter().collect();
    assert_eq!(generate_triples, expected, "{generate}");
    for body in [&generate, &records] {
        let detail = body["unresolved"].as_array().unwrap().len();
        assert_eq!(
            body["unresolved_count"].as_u64().unwrap() as usize,
            detail,
            "unresolved_count 与 unresolved.len() 不得矛盾：{body}"
        );
    }
}

#[test]
fn an_empty_unresolved_list_omits_the_key_on_both_receipts() {
    use aios_database::model_domain::direct_tree::GroupGenerationScope;
    use aios_database::model_domain::group_membership::{UnresolvedReason, UnresolvedSlot};
    let r = RefU64::from_two_nums;
    let scope = GroupGenerationScope { members: vec![r(1, 4)], roots: Vec::new(), unresolved: Vec::new(), };
    let tally = GroupGenerateTally {
        model_instance_count: 0,
        generated_instance_count: 0,
        cached_root_count: 0,
        generated_root_count: 0,
        failed_roots: Vec::new(),
    };
    let requested = RefnoEnum::from(r(2, 11)).to_pdms_str();
    let generate = group_generate_receipt(&requested, "GPSET".into(), &scope, tally, &[], Vec::new()).unwrap();
    assert!(generate.get("unresolved").is_none(), "空表必须省略该键（不是显式 []）：{generate}");
    assert_eq!(generate["unresolved_count"], json!(0), "{generate}");
    let records_scope = aios_database::model_domain::group_membership::GroupScope {
        members: vec![r(1, 4)],
        unresolved: Vec::new(),
    };
    let fetched = GroupRecordsFetch {
        by_member: std::collections::HashMap::new(),
        routes: Vec::new(),
        routed: Vec::new(),
        sources: Vec::new(),
        durable_fallback_roots: Vec::new(),
        incomplete_roots: Vec::new(),
    };
    let records = group_records_body(&requested, &records_scope, fetched, 0, Vec::new(), 0, 500);
    assert!(records.get("unresolved").is_none(), "空表必须省略该键（不是显式 []）：{records}");
    assert_eq!(records["unresolved_count"], json!(0), "{records}");
    let codes: Vec<&str> = [
        UnresolvedReason::GprefMissing,
        UnresolvedReason::DbNotInMdb,
        UnresolvedReason::TargetMissing,
        UnresolvedReason::ScoselEvalFailed,
        UnresolvedReason::ScoselUnsupported,
        UnresolvedReason::ScoselNoMatch,
        UnresolvedReason::GroupEmpty,
    ]
    .into_iter().map(UnresolvedReason::as_str).collect();
    assert_eq!(
        codes,
        [
            "gpref_missing",
            "db_not_in_mdb",
            "target_missing",
            "scosel_eval_failed",
            "scosel_unsupported",
            "scosel_no_match",
            "group_empty",
        ],
        "原因码取值域是契约的一部分，不得增删"
    );
    // 这个夹具只是为了让 `UnresolvedSlot` 在测试里被用到一次，保证 import 不落空。
    let _slot = UnresolvedSlot { via: r(2, 15), target: None, reason: UnresolvedReason::GprefMissing, };
}

/// **只有 `mem` 报占位地址。**
/// `rocksdb` 那台库别人连得上，报 `embedded:mem` 会让 `aios_db.full_init` 的跨部署
/// 互踩探测**放行两个抢同一个端口的实例**；反过来 `mem` 的库在进程里、配置那对
/// 会被当成共享库拦下别人。判据钉在 `is_durable()` 上，不许退回按 `in_memory_db`
/// 必须沿链找，否则并发第二个 `/model/ensure` 撞上「正在后台生成」回的是 500 而不是 409
#[tokio::test]
async fn ensure_error_classifies_domain_causes_buried_under_the_shared_flight() {
    use aios_database::model_domain::generation_flight::Flights;
    use aios_database::runtime_exec::on_demand_model::UnresolvableRoot;

    async fn through_flight(error: anyhow::Error) -> anyhow::Error {
        Flights::<usize>::default()
            .run("shared".into(), async move { Err(error) })
            .await
            .expect_err("the flight relays the producer's failure")
    }

    let in_progress = || {
        anyhow::Error::new(ModelGenerationInProgress { root_refno: "24382/124".into(), })
    };
    assert_eq!(ensure_error(in_progress()).code, "conflict");
    assert_eq!(ensure_error(in_progress().context("按需生成 24382/124")).code, "conflict");
    let shared = through_flight(in_progress()).await;
    assert!(shared.downcast_ref::<ModelGenerationInProgress>().is_none(), "前提：共享航班的顶层 downcast 看不见原错，否则这条钉没在钉任何东西");
    let classified = ensure_error(shared);
    assert_eq!(classified.status, StatusCode::CONFLICT);
    assert_eq!(classified.code, "conflict");
    assert!(classified.message.contains("正在后台生成"), "{}", classified.message);
    let stale = through_flight(anyhow::Error::new(ModelStaleAfterGeneration {
        root_refno: "24382/124".into(),
        reason: "源文件版本在生成期间前移",
    }))
    .await;
    assert_eq!(ensure_error(stale).code, "conflict");
    let container = through_flight(anyhow::Error::new(UnresolvableRoot::Container).context("构件 24384/22400 无法解析生成根")).await;
    assert_eq!(ensure_error(container).code, "container");
    let increment = aios_database::runtime_exec::increment_host::IncrementHost::for_tests();
    let not_ready = through_flight(anyhow::Error::new(InitializationNotReady {
        snapshot: increment.initialization_snapshot(),
    }))
    .await;
    assert_eq!(ensure_error(not_ready).code, "initialization_not_ready");
    let plain = through_flight(anyhow::anyhow!("fixture failure")).await;
    assert_eq!(ensure_error(plain).status, StatusCode::INTERNAL_SERVER_ERROR);
}

/// ADR-107：`/dbnums` 的「等待手动初始化」与准入门同口径——从没初始化过的 DICT、SYST 不等，
/// DESI 照旧等；开关开着、被排除、目录里没有文件的都不算等。
#[test]
fn dbnums_never_list_meta_libraries_as_awaiting_manual_initialization() {
    let row = |db_type: &str, initialized: bool| {
        json!({ "dbnum": 1, "db_type": db_type, "initialized": initialized, "excluded": false, "not_in_project": false, })
        .as_object()
        .cloned()
        .expect("row object")
    };
    assert!(awaiting_manual_initialization_of(&row("DESI", false), false));
    assert!(!awaiting_manual_initialization_of(&row("DESI", true), false));
    assert!(!awaiting_manual_initialization_of(&row("DESI", false), true));
    for db_type in ["DICT", "SYST", "COMM"] {
        assert!(!awaiting_manual_initialization_of(&row(db_type, false), false), "{db_type}");
    }
    let mut excluded = row("DESI", false);
    excluded.insert("excluded".into(), json!(true));
    assert!(!awaiting_manual_initialization_of(&excluded, false));
    let mut missing = row("DESI", false);
    missing.insert("not_in_project".into(), json!(true));
    assert!(!awaiting_manual_initialization_of(&missing, false));
}

#[test]
fn reinitialize_scope_never_gates_sys_meta() {
    use aios_database::runtime_exec::increment_host::{IncrementHost, Origin};
    let increment = IncrementHost::for_tests();
    increment.set_watch_policy(vec![7998], Origin::Config);
    for db_type in ["SYST", "DICT", "COMM", "MISC", "GLB", "GLOB", "syst"] {
        assert!(
            reinitialize_admits(&increment, Some(db_type), 8191),
            "{db_type}"
        );
    }
    assert!(reinitialize_admits(&increment, Some("DESI"), 7998));
    assert!(!reinitialize_admits(&increment, Some("DESI"), 7997));
    assert!(
        !reinitialize_admits(&increment, None, 8191),
        "没有登记类型就只看库号"
    );
}

#[test]
fn spatial_room_intersections_are_opt_in_and_independent_of_leaf_selection() {
    let parse = |args: &str| {
        let uri = format!("/api/v1/spatial/nearby/tree?x=0&y=0&z=0&radius=30&{args}")
            .parse()
            .unwrap();
        let req = Query::<SpatialTreeReq>::try_from_uri(&uri).unwrap().0;
        tree_options(&req.leaves)
    };
    for args in [
        "",
        "include_intersecting_rooms=0",
        "include_intersecting_rooms=false",
    ] {
        assert!(!parse(args).unwrap().include_intersecting_rooms);
    }
    for args in ["unit=7997_2", "other_noun=PANE", "leaf_page=1"] {
        let options = parse(&format!("include_intersecting_rooms=1&tubes=1&{args}")).unwrap();
        assert!(options.include_intersecting_rooms && options.tubes && options.only.is_some());
    }
    let error = parse("include_intersecting_rooms=maybe").unwrap_err();
    assert_eq!(error.into_response().status(), StatusCode::BAD_REQUEST);
}

#[test]
fn spatial_room_tree_accepts_leaf_page_and_rejects_conflicting_selectors() {
    use aios_database::spatial::tree_view::{LeafSelector, room_tree_params};

    let parse = |args: &str| {
        let uri = format!("/api/v1/spatial/rooms/7997_1/tree?{args}").parse().unwrap();
        Query::<SpatialTreeReq>::try_from_uri(&uri).unwrap().0
    };
    let request = parse("leaf_page=2&tubes=1&radius=15&include_intersecting_rooms=1");
    let routes = parse("tubes=1&leaf_page=1&route_members=1");
    assert_eq!(routes.leaves.route_members.as_deref(), Some("1"));
    assert!(request.leaves.route_members.is_none());
    let options = tree_options(&request.leaves).unwrap();
    assert_eq!(options.only, Some(LeafSelector::Page(2.try_into().unwrap())));
    assert!(options.tubes && options.include_intersecting_rooms);
    let room = RefU64::from_two_nums(7997, 1);
    let params = room_tree_params(room, &request.query).unwrap();
    assert_eq!(params.target, query::Target::Refno(room));
    assert_eq!(params.radius, 15.0);
    for args in ["leaf_page=0", "leaf_page=1&unit=7997_2", "leaf_page=1&other_noun=PANE"] {
        let error = tree_options(&parse(args).leaves).unwrap_err();
        assert_eq!(error.into_response().status(), StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn spatial_not_ready_is_a_503_with_retry_after_and_the_state_in_detail() {
    use aios_database::spatial::state::SpatialTreeState;
    for state in [
        SpatialTreeState::Uninitialized,
        SpatialTreeState::Loading,
        SpatialTreeState::ReplayRequired,
        SpatialTreeState::Rebuilding,
        SpatialTreeState::DegradedReuse,
        SpatialTreeState::DegradedBlocked,
    ] {
        let error: SpatialApiError = query::SpatialQueryError::NotReady(state).into();
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{state:?}");
        assert_eq!(
            response.headers().get(header::RETRY_AFTER),
            Some(&header::HeaderValue::from(query::RETRY_AFTER_SECS)),
            "{state:?}"
        );
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("503 body is readable");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("503 body is JSON");
        assert_eq!(body["code"], "spatial_not_ready", "{state:?}");
        assert_eq!(body["detail"]["state"], state.as_str(), "{state:?}");
        assert!(body["message"].as_str().unwrap_or_default().contains(state.as_str()), "{state:?}: {body}");
    }

    let bad: SpatialApiError = query::SpatialQueryError::BadRequest("radius".into()).into();
    let response = bad.into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(response.headers().get(header::RETRY_AFTER).is_none());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("400 body is readable");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("400 body is JSON");
    assert_eq!(body["code"], "bad_request");
    assert!(body["detail"].is_null(), "{body}");
}

// Feature: model-version-timeline-scrub, Property 38: ETag / If-None-Match 一致性（后端）。
mod prop_conditional {
    use std::sync::Arc;
    use proptest::prelude::*;
    use super::*;
    use aios_database::history::realtime::{CachedHistoryResponse, RealtimeOutcome};
    use serde_json::json;

    fn geometry_key() -> impl Strategy<Value = String> { "[0-9a-f]{32}".prop_map(|hex| format!("g:{hex}")) }

    /// 一个 `If-None-Match` 变体。与 `key` 分开生成，避免 shrink 时把「头与键的绑定关系」shrink 掉。
    #[derive(Debug, Clone, Copy)]
    enum Variant {
        Quoted,
        Weak,
        Bare,
        ListWithKey,
        Star,
        OtherKey,
        Suffixed,
        Absent,
        EmptyList,
    }

    fn variant() -> impl Strategy<Value = (Variant, usize)> {
        (
            prop_oneof![
                Just(Variant::Quoted),
                Just(Variant::Weak),
                Just(Variant::Bare),
                Just(Variant::ListWithKey),
                Just(Variant::Star),
                Just(Variant::OtherKey),
                Just(Variant::Suffixed),
                Just(Variant::Absent),
                Just(Variant::EmptyList),
            ],
            0usize..4,
        )
    }

    /// 按变体拼出 `If-None-Match` 原文与「是否应命中」。
    fn header_for(key: &str, variant: Variant, count: usize) -> (Option<String>, bool) {
        let digits = &key[2..];
        let flipped = format!(
            "g:{}{}",
            if digits.starts_with('0') { "1" } else { "0" },
            &digits[1..]
        );
        match variant {
            Variant::Quoted => (Some(format!("\"{key}\"")), true),
            Variant::Weak => (Some(format!("W/\"{key}\"")), true),
            Variant::Bare => (Some(key.to_string()), true),
            Variant::ListWithKey => (Some(format!("  \"{key}\" ,  \"{flipped}\" ")), true),
            Variant::Star => (Some("*".to_string()), true),
            Variant::OtherKey => (Some(format!("\"{flipped}\"")), false),
            Variant::Suffixed => (Some(format!("\"{key}x\"")), false),
            Variant::Absent => (None, false),
            Variant::EmptyList => {
                let mut parts: Vec<String> = (0..count)
                    .map(|index| format!("\"g:{:032x}\"", index + 1))
                    .collect();
                parts.push(format!("\"{key}\""));
                (Some(parts.join(", ")), true)
            }
        }
    }

    /// `(sesno, key, If-None-Match 原文, 是否应命中)`。
    fn case() -> impl Strategy<Value = (u32, String, Option<String>, bool)> {
        (1u32..10_000, geometry_key(), variant()).prop_map(|(sesno, key, (variant, count))| {
            let (header, should_match) = header_for(&key, variant, count);
            (sesno, key, header, should_match)
        })
    }

    fn cached(sesno: u32, geometry_key: String) -> Arc<CachedHistoryResponse> {
        let body = serde_json::to_vec(&json!({ "sesno": sesno, "geometryKey": geometry_key, })).expect("serialize");
        Arc::new(CachedHistoryResponse::new(sesno, Some("2024-03-01T08:00:00+08:00".to_string()), geometry_key, body))
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(future)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(200))]

        #[test]
        fn not_modified_iff_the_header_set_contains_the_key((sesno, key, header, should_match) in case()) {
            let candidates = if_none_match_candidates(header.as_deref());
            let stored = cached(sesno, key.clone());
            let outcome = conditional_outcome(&candidates, &key, Arc::clone(&stored));
            let expect_not_modified = matches!(outcome, RealtimeOutcome::NotModified { .. });
            prop_assert_eq!(expect_not_modified, should_match, "{:?}", header);
            let response = realtime_response(outcome);
            let want_status = if should_match {
                StatusCode::NOT_MODIFIED
            } else {
                StatusCode::OK
            };
            prop_assert_eq!(response.status(), want_status, "{:?}", header);
            let quoted_key = format!("\"{key}\"");
            prop_assert_eq!(
                response.headers().get(header::ETAG).and_then(|v| v.to_str().ok()),
                Some(quoted_key.as_str()),
                "{:?}",
                header
            );
            let sesno_text = sesno.to_string();
            prop_assert_eq!(
                response.headers().get("x-sesno").and_then(|v| v.to_str().ok()),
                Some(sesno_text.as_str())
            );
            let bytes = block_on(axum::body::to_bytes(response.into_body(), usize::MAX)).expect("body readable");
            if should_match {
                prop_assert!(bytes.is_empty(), "304 body = {:?}", bytes);
            } else {
                let parsed: serde_json::Value = serde_json::from_slice(&bytes).expect("body JSON");
                prop_assert_eq!(parsed["geometryKey"].as_str(), Some(key.as_str()));
            }
        }

        #[test]
        fn weak_and_quoted_forms_are_normalised(key in geometry_key(), spaces in 0usize..3) {
            let pad = " ".repeat(spaces);
            let text = format!("W/\"{key}\",{pad}\"{key}\"{pad}");
            let candidates = if_none_match_candidates(Some(&text));
            prop_assert!(aios_database::history::realtime::query::matches_key(&candidates, &key));
            prop_assert_eq!(candidates, vec![key.clone(), key.clone()]);
        }
    }
}

mod prop_two_routes_agree {
    use proptest::prelude::*;
    use aios_database::history::realtime as rh;
    use aios_database::history::time_resolve::{
        ResolveError, VersionInstant, parse_instant_text, resolve_at_rows,
        resolve_parsed_at_rows,
    };

    fn version_table() -> impl Strategy<Value = Vec<VersionInstant>> {
        (0usize..10).prop_flat_map(|len| {
            prop::collection::vec((any::<bool>(), 0i64..4_000i64), len).prop_map(|entries| {
                entries
                    .into_iter()
                    .enumerate()
                    .map(|(index, (timed, secs))| VersionInstant {
                        sesno: index as u32 + 1,
                        session_time: timed.then(|| {
                            chrono::DateTime::from_timestamp(secs, 0)
                                .unwrap()
                                .fixed_offset()
                                .to_rfc3339()
                        }),
                    })
                    .collect()
            })
        })
    }

    fn instant_text() -> impl Strategy<Value = String> {
        prop_oneof![
            4 => (0i64..4_000).prop_map(|secs| {
                chrono::DateTime::from_timestamp(secs, 0)
                    .unwrap()
                    .fixed_offset()
                    .to_rfc3339()
            }),
            2 => (0i64..4_000).prop_map(|secs| {
                chrono::DateTime::from_timestamp(secs, 0)
                    .unwrap()
                    .fixed_offset()
                    .naive_local()
                    .format("%Y-%m-%dT%H:%M:%S")
                    .to_string()
            }),
            1 => Just("not-a-time".to_string()),
            1 => Just("2026-02-30T00:00:00Z".to_string()),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(200))]

        #[test]
        fn both_routes_pick_the_same_session_or_the_same_error(rows in version_table(), at in instant_text()) {
            let realtime = match parse_instant_text(&at) {
                None => Err((400u16, "INVALID_SELECTOR")),
                Some(parsed) => match resolve_parsed_at_rows(&rows, parsed) {
                    Ok((sesno, _)) => Ok(sesno),
                    Err(error) => Err((
                        rh::resolve_error_status(error),
                        rh::resolve_error_code(error),
                    )),
                },
            };
            let node = match resolve_at_rows(&rows, &at) {
                Ok((sesno, _)) => Ok(sesno),
                Err(ResolveError::InvalidFormat) => Err((400u16, "INVALID_SELECTOR")),
                Err(error) => Err((
                    rh::resolve_error_status(error),
                    rh::resolve_error_code(error),
                )),
            };
            prop_assert_eq!(realtime, node, "rows = {:?}, at = {}", rows, at);
        }
    }
}

#[test]
fn new_readonly_routes_report_coded_400_instead_of_axum_deserialize_errors() {
    fn code_of(error: &ApiError) -> (u16, String) { (error.status.as_u16(), error.code.to_string()) }

    // resolve：缺 dbnum / 缺 refno / dbnum 非正整数 → INVALID_FIELD
    assert_eq!(code_of(&parse_dbnum_param(None).unwrap_err()), (400, "INVALID_FIELD".to_string()));
    assert_eq!(code_of(&parse_dbnum_param(Some("abc")).unwrap_err()), (400, "INVALID_FIELD".to_string()));
    assert_eq!(parse_dbnum_param(Some(" 8000 ")).unwrap(), 8000);

    // attributes-at：sesno 缺 → None（调用方报 INVALID_FIELD）；非法 → INVALID_FIELD
    assert_eq!(parse_positive_u32_param(None, "sesno").unwrap(), None);
    assert_eq!(parse_positive_u32_param(Some("  "), "sesno").unwrap(), None);
    assert_eq!(code_of(&parse_positive_u32_param(Some("abc"), "sesno").unwrap_err()), (400, "INVALID_FIELD".to_string()));
    assert_eq!(parse_positive_u32_param(Some("12"), "sesno").unwrap(), Some(12));
    assert_eq!(code_of(&parse_positive_u32_param(Some("0"), "sesno").unwrap_err()), (400, "INVALID_FIELD".to_string()));
}

/// 反序列化本身不再因为缺字段失败：`Query` 拿到的永远是 `None`，不是 400。
#[test]
fn resolve_and_attributes_at_deserialize_without_required_fields() {
    let resolve: ResolveNodeTimeReq = serde_json::from_str("{}").expect("空查询串也要能反序列化");
    assert!(resolve.dbnum.is_none());
    assert!(resolve.refno.is_none());
    assert!(resolve.at.is_none());
    assert!(resolve.scope.is_none());
    let attributes: AttributesAtReq = serde_json::from_str("{}").expect("空查询串也要能反序列化");
    assert!(attributes.dbnum.is_none());
    assert!(attributes.refno.is_none());
    assert!(attributes.sesno.is_none());
}

// E3D 的实跑日志，所以默认 `#[ignore]`。取证命令：
// cargo test --lib live_rule_groups -- --ignored --nocapture --test-threads=1
// `runtime_exec::direct_tree::lazy_live_tests` 里那条的注释；那条显式关闭开关，

#[test]
fn check_room_init_gate_matrix_covers_loading_blocked_degraded_and_ready() {
    use aios_database::room::resident::{ ResidentLifecycle, STARTUP_NOT_EVALUATED_SOURCE, TestLifecycleScope, };
    let scope = TestLifecycleScope::enter();
    if !aios_database::options::room_membership() {
        return;
    }

    let increment = aios_database::runtime_exec::increment_host::IncrementHost::for_tests();

    scope.set(ResidentLifecycle::Loading { phase: "startup-pending".into(), started_at: String::new(), });
    let err = check_room_init_gate(&increment, true).expect_err("loading blocks even with allow_degraded");
    assert_eq!(err.code, "room_init_loading");
    scope.set(ResidentLifecycle::Blocked { problems: vec!["broken room source".into()], });
    let err = check_room_init_gate(&increment, true).expect_err("blocked blocks even with allow_degraded");
    assert_eq!(err.code, "room_init_blocked");
    scope.set(ResidentLifecycle::Degraded { generation: "g1".into(), problems: vec!["missing desi".into()], });
    let err = check_room_init_gate(&increment, false).expect_err("degraded requires explicit ack");
    assert_eq!(err.code, "room_init_degraded");
    assert!(check_room_init_gate(&increment, true).is_ok());
    scope.set(ResidentLifecycle::Ready { generation: "g1".into(), completed_at: String::new(), });
    assert!(check_room_init_gate(&increment, false).is_ok());
    increment.begin_startup_rooms();
    scope.set(ResidentLifecycle::Disabled { source: STARTUP_NOT_EVALUATED_SOURCE.into(), });
    let err = check_room_init_gate(&increment, false).expect_err("startup_rooms_pending + startup-not-evaluated must block");
    assert_eq!(err.code, "room_init_loading");
    increment.settle_startup_rooms();
}

#[test]
fn tree_and_search_requests_parse_source_and_map_db_tree_errors() {
    let tree_default: TreeReq = serde_json::from_value(json!({})).expect("default TreeReq");
    assert_eq!(tree_default.source, None);
    let tree_db: TreeReq = serde_json::from_value(json!({ "source": "db" })).expect("db TreeReq");
    assert_eq!(tree_db.source.as_deref(), Some("db"));
    let search_db: SearchReq =
        serde_json::from_value(json!({ "query": "PIPE", "source": "db" })).expect("db SearchReq");
    assert_eq!(search_db.source.as_deref(), Some("db"));
    let not_durable = ApiError::from_domain(aios_database::runtime_exec::db_tree::DbTreeError::NotDurable.into());
    assert_eq!(not_durable.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(not_durable.code, "precondition");
    let not_found = ApiError::from_domain(
        aios_database::runtime_exec::db_tree::DbTreeError::NotFound(RefU64::from_two_nums(100, 1)).into(),
    );
    assert_eq!(not_found.status, StatusCode::NOT_FOUND);
    assert_eq!(not_found.code, "not_found");
}

fn ensure_test_db_option() {
    static INIT: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    INIT.get_or_init(|| {
        if std::env::var_os("DB_OPTION_FILE").is_none() {
            let root_cfg =
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../DbOption.toml");
            if root_cfg.is_file() {
                unsafe { std::env::set_var("DB_OPTION_FILE", root_cfg) };
            }
        }
    });
}

fn test_app_state(dir: &std::path::Path) -> AppState {
    ensure_test_db_option();
    let db_option = aios_core::options::DbOption::default();
    let mgr = std::sync::Arc::new(aios_database::runtime_exec::db_manager_host::AiosDBManager {
        db_option,
        watcher: std::sync::Arc::new(
            aios_e3d_record::db_file_registry::DbFileRegistry::default(),
        ),
        increment: std::sync::Arc::new(
            aios_database::runtime_exec::increment_host::IncrementHost::for_tests(),
        ),
    });
    let increment = mgr.increment.clone();
    let tasks = increment.tasks();
    let queries = std::sync::Arc::new(
        aios_database::query_service::QueryService::for_identity(dir, "TestProject", "/ALL")
            .expect("test QueryService")
            .with_increment(increment.clone()),
    );
    AppState {
        update_work: Default::default(),
        mgr,
        increment,
        tasks,
        identity: ServiceIdentity::new("TestProject", "/ALL", "test_ns"),
        static_assets: false,
        ui_root: dir.to_path_buf(),
        asset_root: dir.to_path_buf(),
        queries,
        direct_tree: aios_database::model_domain::direct_tree::DirectTreeProvider::new(
            "TestProject",
            "/ALL",
        ),
        element_attributes:
            aios_database::e3d_direct::element_attributes::ElementAttributeProvider::new(
                "TestProject",
                "/ALL",
            ),
        draft_project: crate::draft::DraftProjectProvider::new(
            "TestProject".to_string(),
            "/ALL".to_string(),
        ),
    }
}

#[tokio::test]
async fn colour_facts_reject_foreign_identity_before_accessing_files() {
    let dir = tempfile::TempDir::new().unwrap();
    let state = test_app_state(dir.path());
    for key in ["project", "mdb", "namespace"] {
        let request = serde_json::from_value(json!({(key): "OTHER", "refnos":["24383/42"]})).unwrap();
        let error = colour_facts(State(state.clone()), Json(request)).await.unwrap_err();
        assert_eq!(error.status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    }
    assert_eq!(state.element_attributes.cache_stats().await, (vec![], 0));
}

#[tokio::test]
async fn health_handler_exposes_core_contract_fields() {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let state = test_app_state(dir.path());
    let Json(body) = health(State(state)).await;

    assert!(matches!(body["status"].as_str(), Some("ok" | "degraded")));
    assert!(body["capabilities"].is_object());
    assert_eq!(body["capabilities"]["dbnum_model_ensure"], true);
    assert!(body["pbs"].is_object());
    assert_eq!(body["tree_sources"]["direct"], true);
    assert_eq!(body["tree_sources"]["default"], "direct");
    assert!(body["awaiting_manual_initialization"].is_array());
    assert!(body["features"]["room"].is_object());
    assert!(body["http"]["bind_addr"].is_string());
    assert!(body["http"]["public_addr"].is_string());
    assert!(body["sul_db"]["link"].is_object());
    assert!(body["sul_db"]["endpoint"].is_string());
    assert!(body["data_incremental"].is_boolean());
    assert!(body["model_incremental"].is_boolean());
    assert!(body["room_membership"].is_boolean());
    assert!(body["initialization"].is_object());
    assert!(body["worker_alive"].is_boolean());
    assert!(body.get("side_effect_pending").is_none());
    assert!(body.get("side_effects").is_none());
}

#[tokio::test]
async fn queue_snapshot_handler_exposes_barrier_and_blocker() {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let state = test_app_state(dir.path());
    let Json(body) = queue_snapshot(State(state.clone()), Query(QueueQuery::default())).await;
    assert!(body["wait"]["queued"].is_number());
    assert!(body["update_work"]["scans"]["active_scopes"].is_number());
    assert!(body.get("waiting_on_by_phase").is_none());
    let Json(compact) = queue_snapshot(State(state), Query(QueueQuery { compact: true })).await;
    assert!(compact["waiting_on_by_phase"].is_object());

    assert!(body["paused"].is_boolean());
    assert!(body["rows"].is_array());
    assert!(body["epoch_id"].is_number());
    assert!(
        body.get("blocked_by_phase")
            .is_some_and(|v| v.is_null() || v.is_string())
    );
    assert!(body["blockers"].is_array());
    assert!(body["shadowed"].is_array());
    assert!(body["node_generate_ingest"].is_object());
}

#[tokio::test]
async fn mesh_glb_handler_validates_extension_and_serves_raw_mesh_with_cache_headers() {
    struct AssetRootEnvGuard(Option<std::ffi::OsString>);
    impl AssetRootEnvGuard {
        fn set(path: &std::path::Path) -> Self {
            let prev = std::env::var_os("PLANT_ASSET_ROOT");
            unsafe { std::env::set_var("PLANT_ASSET_ROOT", path) };
            Self(prev)
        }
    }
    impl Drop for AssetRootEnvGuard {
        fn drop(&mut self) {
            match &self.0 {
                Some(prev) => unsafe { std::env::set_var("PLANT_ASSET_ROOT", prev) },
                None => unsafe { std::env::remove_var("PLANT_ASSET_ROOT") },
            }
        }
    }

    let dir = tempfile::TempDir::new().expect("temp dir");
    let _env_guard = AssetRootEnvGuard::set(dir.path());
    let state = test_app_state(dir.path());

    let bad_ext = mesh_glb(
        State(state.clone()),
        Path("abc.txt".to_string()),
        Query(MeshQuery::default()),
    )
    .await
    .unwrap_err();
    assert_eq!(bad_ext.status, StatusCode::BAD_REQUEST);

    let bad_hash = mesh_glb(
        State(state.clone()),
        Path("bad-hash.mesh".to_string()),
        Query(MeshQuery::default()),
    )
    .await
    .unwrap_err();
    assert_eq!(bad_hash.status, StatusCode::BAD_REQUEST);

    let meshes = aios_database::options::meshes_dir();
    std::fs::write(meshes.join("abc_123.mesh"), b"RAW_MESH_BYTES").expect("write raw mesh");
    let resp = mesh_glb(
        State(state.clone()),
        Path("abc_123.mesh".to_string()),
        Query(MeshQuery::default()),
    )
    .await
    .expect("serve raw mesh");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get(header::CONTENT_TYPE).unwrap(), "application/octet-stream");
    assert_eq!(
        resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "public, max-age=31536000, immutable"
    );
    assert_eq!(resp.headers().get(header::ETAG).unwrap(), "\"abc_123\"");
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body.as_ref(), b"RAW_MESH_BYTES");

    let missing_lod1 = mesh_glb(
        State(state.clone()),
        Path("abc_123.mesh".to_string()),
        Query(MeshQuery { lod: Some(1) }),
    )
    .await
    .unwrap_err();
    assert_eq!(missing_lod1.status, StatusCode::NOT_FOUND);
    assert!(missing_lod1.message.contains("没有粗精度副本"));

    let lod1_dir = aios_database::model::mesh_lod1::lod1_dir(&meshes);
    std::fs::create_dir_all(&lod1_dir).expect("create lod1 dir");
    std::fs::write(lod1_dir.join("abc_123.mesh"), b"LOD1_BYTES").expect("write lod1 mesh");
    let lod1_resp = mesh_glb(
        State(state.clone()),
        Path("abc_123.mesh".to_string()),
        Query(MeshQuery { lod: Some(1) }),
    )
    .await
    .expect("serve lod1 mesh");
    assert_eq!(lod1_resp.status(), StatusCode::OK);
    assert_eq!(lod1_resp.headers().get(header::CACHE_CONTROL).unwrap(), "public, max-age=604800");
    assert!(lod1_resp.headers().get(header::ETAG).unwrap().to_str().unwrap().contains("-lod1v"));

    let bad_lod = mesh_glb(
        State(state),
        Path("abc_123.mesh".to_string()),
        Query(MeshQuery { lod: Some(2) }),
    )
    .await
    .unwrap_err();
    assert_eq!(bad_lod.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn dbnum_fast_delete_rejects_purge_meshes_flag() {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let state = test_app_state(dir.path());
    let err = dbnum_fast_delete(
        State(state),
        Path(7997),
        Query(FastDeleteDbnumReq {
            identity: ProjectReq {
                project: Some("TestProject".to_string()),
                mdb: Some("ALL".to_string()),
                namespace: Some("test_ns".to_string()),
            },
            confirm: Some(7997),
            purge_meshes: true,
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn spatial_support_rejects_bad_request_before_reading_mdb() {
    use axum::{Router, body::Body, http::Request, routing::get};
    use tower::ServiceExt;

    let dir = tempfile::tempdir().unwrap();
    let routes = Router::new()
        .route("/support-position", get(spatial_support_position))
        .route("/support-panel", get(spatial_support_panel))
        .route("/support-panel-offset", get(spatial_support_panel_offset))
        .route("/pcla-component", get(spatial_pcla_component))
        .route("/support-span", get(spatial_support_span))
        .with_state(test_app_state(dir.path()));

    for (uri, status, code) in [
        ("/support-position?refno=24383_86739&suppo_type=S2&search_radius=100", 400, "bad_request"),
        ("/support-position?refno=24383_86739&suppo_type=S2&radius=10&%72adius=50", 400, "bad_request"),
        ("/support-panel?refno=24383_89904&sesno=721", 400, "bad_request"),
        ("/support-panel-offset?refno=24383_88342&tolerance_mm=1", 400, "bad_request"),
        ("/pcla-component?refno=24383_69029&result_mode=unknown", 400, "bad_request"),
        ("/support-span?refno=24383_86525&refno=24383_86540", 400, "bad_request"),
        ("/support-position?refno=24383_90540", 400, "bad_request"),
        ("/support-panel?refno=bad", 400, "bad_request"),
        ("/support-panel-offset?refno=24383_88342&tolerance=-1", 400, "bad_request"),
        ("/pcla-component?refno=bad", 400, "bad_request"),
        ("/support-span?refno=bad", 400, "bad_request"),
        ("/support-span?refno=24383_86525&project=wrong-project", 422, "identity_mismatch"),
    ] {
        let request = Request::get(uri).body(Body::empty()).unwrap();
        let response = routes.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status().as_u16(), status, "{uri}");
        let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["code"], code, "{uri}");
    }
}

/// 只读路由回归。使用独立临时目录，读取 AMS 原始工程属性，不启动后台写入任务。
#[tokio::test]
#[ignore = "需要本机 AMS 项目与目录文件"]
async fn ams_clearance_readonly_routes() {
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::Request,
        routing::get,
    };
    use tower::ServiceExt;
    aios_database::init_host_bridges();
    let tmp = tempfile::tempdir().unwrap();
    let mut state = test_app_state(tmp.path());
    state.identity = ServiceIdentity::new("AvevaMarineSample", "/ALL", "test_ns");
    state.direct_tree = aios_database::model_domain::direct_tree::DirectTreeProvider::new(
        "AvevaMarineSample",
        "/ALL",
    );
    let app = Router::new()
        .route("/api/v1/spatial/centerline", get(spatial_centerline))
        .route(
            "/api/v1/spatial/clearance-capabilities",
            get(clearance_capabilities),
        )
        .with_state(state);
    let mut checked = 0;
    for key in ["24381_146830", "24383_68047", "24381_145018"] {
        for include in [false, true] {
            let uri =
                format!("/api/v1/spatial/centerline?refno={key}&include_insulation={include}");
            let response = app
                .clone()
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let body: Value = serde_json::from_slice(
                &to_bytes(response.into_body(), 4 * 1024 * 1024)
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(status, StatusCode::OK, "{key} {:?}", body.get("message"));
            let rows = body["segments"].as_array().unwrap();
            assert!(!rows.is_empty());
            for segment in rows.iter().filter(|r| r["implicit"] == true) {
                if include {
                    let layer = &segment["insulation"];
                    match layer["kind"].as_str() {
                        Some("bare") => assert_eq!(layer["thickness_mm"].as_f64(), Some(0.)),
                        Some("unknown") => assert!(layer["thickness_mm"].is_null()),
                        Some("catalogue" | "attribute") => assert!(
                            layer["thickness_mm"]
                                .as_f64()
                                .is_some_and(|x| x > 0. && x <= 1000.)
                        ),
                        _ => panic!("无效保温来源"),
                    }
                    checked += 1;
                } else {
                    assert!(segment["insulation"].is_null());
                }
            }
        }
    }
    assert_eq!(checked, 28);
    println!("AMS HTTP insulation segments={checked}, legacy and auto");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "独立进程单独运行，需配置本机 AMS 的只读模型数据源及网格目录"]
async fn ams_clearance_live_v2() {
    use aios_database::spatial::tube_index;
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::Request,
        routing::{get, post},
    };
    use tower::ServiceExt;
    // 只在独立子进程的临时工作目录读取、恢复空间树，避免改变并发测试的工作目录。
    if std::env::var_os("CLEARANCE_AMS_CHILD").is_none() {
        let isolated = tempfile::tempdir().unwrap();
        let path = std::path::PathBuf::from(std::env::var_os("CLEARANCE_AMS_SNAPSHOT").unwrap());
        assert!(path.is_absolute());
        let name = path.file_name().unwrap();
        std::fs::copy(&path, isolated.path().join(name)).unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .current_dir(isolated.path())
            .env("CLEARANCE_AMS_CHILD", "1")
            .args([
                "--exact",
                "handlers::tests::ams_clearance_live_v2",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .status()
            .unwrap();
        assert!(result.success());
        return;
    }
    let port: u16 = std::env::var("CLEARANCE_AMS_DB_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let cfg = aios_core::get_db_option();
    assert_eq!(cfg.project_name, "AvevaMarineSample");
    aios_database::init_host_bridges();
    let mut state = test_app_state(temp.path());
    state.identity = ServiceIdentity::new("AvevaMarineSample", "/ALL", &cfg.surreal_ns);
    state.direct_tree = aios_database::model_domain::direct_tree::DirectTreeProvider::new(
        "AvevaMarineSample",
        "/ALL",
    );
    let url = format!("ws://{}:{port}", std::net::Ipv4Addr::LOCALHOST);
    let db = &*aios_core::SUL_DB;
    db.connect(url.as_str()).await.unwrap();
    db.signin(surrealdb::opt::auth::Root {
        username: &cfg.v_user,
        password: &cfg.v_password,
    })
    .await
    .unwrap();
    db.use_ns(&cfg.surreal_ns)
        .use_db(&cfg.project_name)
        .await
        .unwrap();
    aios_database::spatial::aabb_tree::load_project_tree_verified()
        .await
        .unwrap();
    tube_index::ensure_started();
    for _ in 0..100 {
        if matches!(tube_index::current(), tube_index::TubeIndexState::Ready(_)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let app = Router::new()
        .route(
            "/api/v1/spatial/clearance-capabilities",
            get(clearance_capabilities),
        )
        .route("/api/v1/spatial/centerline", get(spatial_centerline))
        .route("/api/v1/spatial/clearance-preview", post(clearance_preview))
        .route("/api/v1/spatial/envelope-clearance", post(spatial_envelope))
        .with_state(state);
    let call = |path: &'static str, body: Value| {
        let router = app.clone();
        async move {
            let response = router
                .oneshot(
                    Request::post(path)
                        .header("content-type", "application/json")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let data: Value = serde_json::from_slice(
                &to_bytes(response.into_body(), 4 * 1024 * 1024)
                    .await
                    .unwrap(),
            )
            .unwrap();
            println!(
                "AMS V2 {path} status={} method={:?} checked={:?} complete={:?} skipped={:?} hit_count={} before={:?} after={:?} why={:?}",
                status.as_u16(),
                data.get("method"),
                data.get("checked"),
                data.get("complete"),
                data.get("skipped"),
                data["hits"].as_array().map_or(0, Vec::len),
                data["before"].get("distance_mm"),
                data["after"].get("distance_mm"),
                data.get("message")
            );
            (status, data)
        }
    };
    let (code, mesh) = call("/api/v1/spatial/envelope-clearance", json!({
        "poses":[{"center_mm":[18600.0,693.83,2536.5],"axis":[1,0,0],"up":[0,0,1],"shape":"box","size_mm":[30,30,30]}],
        "search_mm":75
    })).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(mesh["method"], "mesh-poses");
    assert_eq!(mesh["coverage"], "tree-tubes-projection");
    assert!(
        mesh["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["intersects"] == true)
    );
    let (code, data) = call(
        "/api/v1/spatial/clearance-preview",
        json!({
            "source_refnos":["24381_146830"],"target_refnos":["24381_146810"],
            "delta_mm":[225,0,0],"insulation_mm":[0,0]
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(data["trial"], true);
    assert!(
        data["before"]["distance_mm"]
            .as_f64()
            .is_some_and(|d| d >= 0.)
    );
    assert!(
        data["after"]["distance_mm"]
            .as_f64()
            .is_some_and(|d| d >= 0.)
    );
    assert_eq!(mesh["complete"], true);
    assert_eq!(mesh["truncated"], false);
    assert_eq!(mesh["skipped"], 0);
    assert!(
        mesh["tube_bounds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tube| tube["refno"] == "24383_68047")
    );
    assert!(
        mesh["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["refno"] == "24383_68047" && v["intersects"] == true)
    );
    for (stage, expected) in [("before", 184.4945), ("after", 186.2426)] {
        let reading = &data[stage];
        assert_eq!(reading["intersects"], false);
        let distance = reading["distance_mm"].as_f64().unwrap();
        assert!((distance - expected).abs() <= 0.5);
        let points = reading["points_mm"].as_array().unwrap();
        let point =
            |i: usize| glam::Vec3::from_array(serde_json::from_value(points[i].clone()).unwrap());
        assert!(((point(0) - point(1)).length() as f64 - distance).abs() <= 0.5);
    }
    assert!(data.get("path").is_none());
    let (status, via) = call(
        "/api/v1/spatial/clearance-preview",
        json!({
            "source_refnos":["24381_146830"], "target_refnos":["24381_146810"],
            "delta_mm":[225,0,0],"path_via_mm":[[0,0,100],[225,0,100]],"insulation_mm":[0,0]
        }),
    ).await;
    assert_eq!(status,StatusCode::OK);
    let path=&via["path"];
    assert_eq!(path["method"],"mesh-translation-bounds");
    assert_eq!(path["length_mm"].as_f64(),Some(425.));
    assert_eq!(via["before"],data["before"]);
    assert_eq!(via["after"],data["after"]);
    let best=path["minimum"]["remaining_mm"].as_f64().unwrap();
    assert!(best<=184.995 && path["lower_mm"].as_f64().unwrap()<=best);
    println!("AMS path status={} lower={} sampled={} samples={} exhausted={}",path["status"],path["lower_mm"],best,path["samples"],path["budget_exhausted"]);
    let (bad,_) = call("/api/v1/spatial/clearance-preview",json!({
        "source_refnos":["24381_146830"], "target_refnos":["24381_146810"],"delta_mm":[225,0,0],"path_via_mm":[[0,0,0]]
    })).await;
    assert_eq!(bad,StatusCode::BAD_REQUEST);
    // 终点和起点均有间隙，途中先下移到接触区，再沿原路返回。
    let (status, crossing) = call(
        "/api/v1/spatial/clearance-preview",
        json!({"source_refnos":["24381_146830"], "target_refnos":["24381_146810"],
            "delta_mm":[0,0,0],"path_via_mm":[[0,0,-200]],"insulation_mm":[0,0]}),
    ).await;
    assert_eq!(status,StatusCode::OK);
    assert_eq!(crossing["path"]["status"],"contact");
    assert!(crossing["path"]["first_hit"]["travel_mm"].as_f64().is_some_and(|t|(180.0..200.0).contains(&t)));
    assert_eq!(crossing["before"],crossing["after"]);
    assert_eq!(crossing["before"],data["before"]);
    println!("AMS crossing first={} possible={}",crossing["path"]["first_hit"]["travel_mm"],crossing["path"]["first_possible_mm"]);
    // 将移位量保持为零，实际支管绕设计 X 轴转过一整圈，检查过程中遇到的障碍。
    let (status, swing) = call(
        "/api/v1/spatial/clearance-preview",
        json!({"source_refnos":["24381_146830"],"target_refnos":["24381_146810"],
               "delta_mm":[0,0,0],"path_via_mm":[],
               "rotation":{"pivot_mm":[7842,10980,24130],"axis":[1,0,0],"angles_deg":[360]}}),
    ).await;
    assert_eq!(status,StatusCode::OK,"{swing}");
    let arc=&swing["path"];
    assert_eq!(arc["method"],"mesh-rigid-bounds");
    assert_eq!(arc["translation_mm"],0.);
    assert_eq!(swing["before"],swing["after"]);
    assert_eq!(arc["status"],"contact");
    assert_eq!(arc["first_hit"]["intersects"],true);
    assert_eq!(arc["budget_exhausted"],false);
    let angle=arc["first_hit"]["angle_deg"].as_f64().unwrap();
    assert!((5.0..6.0).contains(&angle));
    assert!(arc["first_possible_mm"].as_f64().unwrap()<=arc["first_hit"]["travel_mm"].as_f64().unwrap());
    println!("AMS swing status={} angle={} minimum={} samples={} radius={} exhausted={}",arc["status"],arc["first_hit"]["angle_deg"],arc["minimum"]["remaining_mm"],arc["samples"],arc["radius_bound_mm"],arc["budget_exhausted"]);
    for invalid in [
        json!({"pivot_mm":[0,0,0],"axis":[0,0,0],"angles_deg":[60]}),
        json!({"pivot_mm":[0,0,0],"axis":[0,0,1],"angles_deg":[60,90]}),
        json!({"pivot_mm":[0,0,0],"axis":[0,0,1],"angles_deg":[0]})
    ] {
        let (code,_) = call("/api/v1/spatial/clearance-preview",json!({
            "source_refnos":["24381_146830"],"target_refnos":["24381_146810"],
            "delta_mm":[0,0,0],"path_via_mm":[],"rotation":invalid
        })).await;
        assert_eq!(code,StatusCode::BAD_REQUEST);
    }
    if let Some(out) = std::env::var_os("CLEARANCE_AMS_OUTPUT") {
        std::fs::write(
            out,
            serde_json::to_vec_pretty(&json!({"envelope":mesh,"preview":data,"route":via,"crossing":crossing,"swing":swing})).unwrap(),
        )
        .unwrap();
    }
}
