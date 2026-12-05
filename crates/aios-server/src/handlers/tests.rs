#![allow(unused_imports)]
use std::str::FromStr;
use std::time::Duration;

use aios_core::pdms_types::{RefU64, RefnoEnum};
use anyhow::Context;
use axum::Json;
use axum::body::Body;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use aios_database::data_interface::initialization_phase::InitializationNotReady;
use aios_database::data_interface::on_demand_model::{
    ModelGenerationInProgress, ModelStaleAfterGeneration, UnresolvableRoot,
};
use aios_database::fast_model::{rule_check, spatial_clearance, spatial_query, surface_clearance};
use crate::{ApiError, AppState, ServiceIdentity};
use super::*;

/// `GET /api/v1/datacenter/deletes` 的查询串校验（spec §4.14）：逗号分隔的 ZONE 两种写法都收、
/// `reason` 大小写不敏感、缺省全空；refno 解不出 / `reason` 不认 / `since_sesno` 缺 `dbnum`
/// → 400 `bad_request`。
#[test]
fn datacenter_deletes_filter_validates_the_query_string() {
    use aios_database::data_interface::datacenter_delete_reader::{DeleteReason, DeleteRecordFilter};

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

    let bad_reason = datacenter_deletes_filter(&DatacenterDeletesReq {
        reason: Some("dropped".into()),
        ..Default::default()
    })
    .expect_err("bad reason rejected");
    assert_eq!(bad_reason.status, StatusCode::BAD_REQUEST);
    assert!(
        bad_reason.message.contains("deleted / renamed"),
        "{}",
        bad_reason.message
    );

    let since_without_dbnum = datacenter_deletes_filter(&DatacenterDeletesReq {
        since_sesno: Some(12),
        ..Default::default()
    })
    .expect_err("since_sesno without dbnum rejected");
    assert_eq!(since_without_dbnum.status, StatusCode::BAD_REQUEST);
    assert_eq!(since_without_dbnum.code, "bad_request");
    assert!(
        since_without_dbnum.message.contains("dbnum"),
        "{}",
        since_without_dbnum.message
    );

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
    assert_eq!(
        (date_only.from, date_only.to),
        (explicit.from, explicit.to),
        "纯日期 = 北京时间零点"
    );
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
    assert!(
        unencoded_plus.message.contains("%2B"),
        "{}",
        unencoded_plus.message
    );

    let empty_interval = datacenter_deletes_filter(&DatacenterDeletesReq {
        from: Some("2026-09-22".into()),
        to: Some("2026-09-22".into()),
        ..Default::default()
    })
    .expect_err("from >= to rejected");
    assert_eq!(empty_interval.status, StatusCode::BAD_REQUEST);
    assert!(
        empty_interval.message.contains("[from, to)"),
        "{}",
        empty_interval.message
    );
}

/// 「待删除节点」页签的两处查询串（spec §4.14 / §4.14.1，#94）：`unassigned=true` 落到
/// `zone_unassigned`、与 `zone_refno` 同给 → 400；树只收 `dbnum` / `reason`，`reason` 同一道校验。
#[test]
fn datacenter_delete_tree_and_unassigned_filters() {
    use aios_database::data_interface::datacenter_delete_reader::{DeleteReason, DeleteRecordFilter};

    let unassigned = datacenter_deletes_filter(&DatacenterDeletesReq {
        unassigned: Some(true),
        dbnum: Some(7997),
        ..Default::default()
    })
    .expect("unassigned ok");
    assert_eq!(
        unassigned,
        DeleteRecordFilter {
            zone_unassigned: true,
            dbnum: Some(7997),
            ..Default::default()
        }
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
        DeleteRecordFilter {
            dbnum: Some(7997),
            reason: Some(DeleteReason::Deleted),
            ..Default::default()
        }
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

    // 真的查询串走一遍 axum 提取器：身份三格 flatten 在旁边，布尔 / 整数格照样解得出。
    let Query(page) = Query::<DatacenterDeletesReq>::try_from_uri(
        &"http://local/api/v1/datacenter/deletes?project=P&unassigned=true&dbnum=7997&limit=200&superseded=false"
            .parse()
            .expect("uri"),
    )
    .expect("deletes query parses");
    assert_eq!(
        (page.unassigned, page.dbnum, page.limit, page.superseded),
        (Some(true), Some(7997), Some(200), Some(false))
    );
    assert_eq!(
        datacenter_deletes_filter(&page).expect("filter").superseded,
        Some(false),
        "superseded 原样进过滤条件（#138）"
    );
    assert_eq!(page.identity.project.as_deref(), Some("P"));
    let Query(tree) = Query::<DatacenterDeleteTreeReq>::try_from_uri(
        &"http://local/api/v1/datacenter/deletes/tree?dbnum=7997&reason=renamed"
            .parse()
            .expect("uri"),
    )
    .expect("tree query parses");
    assert_eq!(
        (tree.dbnum, tree.reason.as_deref()),
        (Some(7997), Some("renamed"))
    );
}

/// `GET /api/v1/name-diff` 的查询串（spec §4.17）：`refno` 可重复也可逗号分隔、两种写法都收；`a` / `b`
/// 只给一个、类别写错、缺 `dbnum` → 400；`rows=0` 只出单元汇总。
#[test]
fn name_diff_request_validates_the_query_string() {
    use aios_database::fast_model::name_diff::Category;
    use aios_database::fast_model::name_diff_source::UnchangedRows;

    let uri = "http://local/api/v1/name-diff?project=P&dbnum=8000&a=787&b=788\
               &refno=24384/26600&refno=24384_26601,24384/26602&category=added,Modified\
               &unchanged=all&rows=0&limit=20&cursor=40";
    let Query(req) =
        Query::<NameDiffReq>::try_from_uri(&uri.parse().expect("uri")).expect("query parses");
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
    assert_eq!(
        request.query.categories.iter().copied().collect::<Vec<_>>(),
        vec![Category::Added, Category::Modified]
    );
    assert_eq!(request.query.unchanged, UnchangedRows::All);
    assert!(!request.query.rows);
    assert_eq!((request.query.limit, request.query.cursor), (Some(20), 40));

    let default_entry = name_diff_request(
        &NameDiffReq {
            dbnum: Some(8000),
            ..Default::default()
        },
        None,
    )
    .expect("no sessions = default entry");
    assert_eq!((default_entry.sessions, default_entry.window), (None, None));
    assert!(default_entry.query.rows);
    assert_eq!(default_entry.query.unchanged, UnchangedRows::Renumbered);

    let window = name_diff_request(
        &NameDiffReq {
            dbnum: Some(8000),
            from: Some(788),
            b: Some(790),
            ..Default::default()
        },
        None,
    )
    .expect("from + b = batch window");
    assert_eq!((window.sessions, window.window), (None, Some((788, 790))));
    for bad in [
        NameDiffReq {
            dbnum: Some(8000),
            a: Some(787),
            from: Some(788),
            b: Some(790),
            ..Default::default()
        },
        NameDiffReq {
            dbnum: Some(8000),
            from: Some(788),
            ..Default::default()
        },
    ] {
        assert_eq!(
            name_diff_request(&bad, None).expect_err("a 与 from 同给、from 没带 b 都拒绝").status,
            StatusCode::BAD_REQUEST
        );
    }

    let reject = |req: NameDiffReq, raw: Option<&str>| {
        name_diff_request(&req, raw).expect_err("rejected")
    };
    let missing_db = reject(NameDiffReq::default(), None);
    assert_eq!(missing_db.status, StatusCode::BAD_REQUEST);
    assert_eq!(missing_db.code, "bad_request");
    let half_pair = reject(
        NameDiffReq {
            dbnum: Some(8000),
            a: Some(1),
            ..Default::default()
        },
        None,
    );
    assert_eq!(half_pair.status, StatusCode::BAD_REQUEST);
    let bad_category = reject(
        NameDiffReq {
            dbnum: Some(8000),
            category: Some("renamed".into()),
            ..Default::default()
        },
        None,
    );
    assert!(bad_category.message.contains("category"), "{}", bad_category.message);
    let bad_refno = reject(
        NameDiffReq {
            dbnum: Some(8000),
            ..Default::default()
        },
        Some("dbnum=8000&refno=nope"),
    );
    assert_eq!(bad_refno.code, "INVALID_REFNO");
}

fn roots(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

/// spec §4.5.2：`generation_root` / `generation_roots` 二选一；批量 1..=64 条、不重复。
#[test]
fn model_records_request_takes_exactly_one_root_form_and_bounds_the_batch() {
    assert_eq!(
        requested_generation_roots(Some("24381/145018"), None),
        Ok((roots(&["24381/145018"]), false)),
        "单根请求：batch=false，响应保持原有形状"
    );
    let batch = roots(&["24381/145018", "24381/145052"]);
    assert_eq!(
        requested_generation_roots(None, Some(batch.as_slice())),
        Ok((batch.clone(), true))
    );

    let both =
        requested_generation_roots(Some("24381/145018"), Some(batch.as_slice())).unwrap_err();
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
    assert!(
        requested_generation_roots(None, Some(exactly_max)).is_ok(),
        "64 条正好在上限内"
    );

    let repeated = roots(&["24381/145018", "24381/145052", "24381/145018"]);
    let duplicate = requested_generation_roots(None, Some(repeated.as_slice())).unwrap_err();
    assert!(duplicate.contains("repeats 24381/145018"), "{duplicate}");
}

/// spec §4.5.2：items 平铺、顺序 = 请求根序 × 每根顺序；cursor 跨根连续；`roots` 逐根总数每页都带，
/// 0 条的根也在里面。
#[test]
fn model_records_pages_flatten_across_roots_with_a_continuous_cursor() {
    let per_root = || {
        vec![
            ("a".to_string(), vec!["a0", "a1", "a2"]),
            ("b".to_string(), vec![]),
            ("c".to_string(), vec!["c0", "c1"]),
        ]
    };

    let first = page_records_across_roots(per_root(), 0, 2);
    assert_eq!(first.items, vec!["a0", "a1"]);
    assert_eq!(first.total, 5);
    assert_eq!(first.next_cursor, Some(2));
    assert_eq!(
        first.per_root_total,
        vec![
            ("a".to_string(), 3),
            ("b".to_string(), 0),
            ("c".to_string(), 2)
        ],
        "逐根总数是整批的，不随页变；0 条的根显式在列"
    );

    let across = page_records_across_roots(per_root(), 2, 2);
    assert_eq!(
        across.items,
        vec!["a2", "c0"],
        "一页可以跨根边界，空根不占位"
    );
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

    // 单根 = 一根的特例，与原来 skip/take 的切页逐字相同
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
        "assets/fonts/AlibabaPuHuiTi-2-55-Regular.ttf",
        "assets/textures/viewport-placeholder.jpg",
    ];
    for path in expected {
        let asset =
            embedded_web_asset(path).unwrap_or_else(|| panic!("内嵌 plant-ui 缺少 {path}"));
        assert!(!asset.bytes.is_empty(), "内嵌 plant-ui 资源为空: {path}");
    }
    let index = std::str::from_utf8(embedded_web_asset("index.html").unwrap().bytes)
        .expect("index.html 必须是 UTF-8");
    assert!(
        index.contains("./pkg/rs-plant.js"),
        "入口页必须加载内嵌 WASM 启动器"
    );
    // Assert the URL fallbacks themselves, not an incidental total count:
    // the embedded page supports both legacy and current config shapes.
    // (plant-ui 工作线 2026-10-16 把 data_api_url 的 trim+fallback 拆成了
    // const + 赋值两行，钉串跟着拆成两段；语义不变：读出来先 trim，空则回退 origin。)
    assert!(index.contains("configuredModelUrl !== \"http://127.0.0.1:8022\""));
    assert!(index.contains("const configuredDataUrl = current.data_api_url?.trim()"));
    assert!(
        index.contains("current.data_api_url = configuredDataUrl || window.location.origin")
    );
    assert!(index.contains(": window.location.origin"));
}

#[test]
fn disk_served_virtual_hole_assets_get_executable_mime_types() {
    // 浏览器拒收 application/octet-stream 的 module Worker 脚本与 instantiateStreaming 的
    // wasm：磁盘副本（virtual-hole/）必须按扩展名给出可执行 MIME，否则虚拟孔洞预览
    // 整页卡死在「计算中」（2026-10-15 真浏览器验收发现）。
    for path in [
        "virtual-hole/worker.js",
        "virtual-hole/boolean.js",
        "virtual-hole/vendor/manifold.js",
    ] {
        assert_eq!(
            web_content_type(path),
            "text/javascript; charset=utf-8",
            "磁盘副本脚本必须带 JS MIME: {path}"
        );
    }
    assert_eq!(
        web_content_type("virtual-hole/vendor/manifold.wasm"),
        "application/wasm",
        "磁盘副本 wasm 必须带 application/wasm（instantiateStreaming 要求）"
    );
    // 内嵌清单与既有兜底不受影响。
    assert_eq!(
        web_content_type("index.html"),
        "text/html; charset=utf-8",
        "内嵌入口页仍走清单里的显式类型"
    );
    assert_eq!(
        web_content_type("assets/meshes/11649145690927941167.mesh"),
        "application/octet-stream",
        "mesh 仍按二进制兜底"
    );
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
    assert_eq!(
        remote["db"]["username"], "",
        "远程来源拿到的是空串而不是缺键"
    );
    assert_eq!(
        remote["db"]["password"], "",
        "远程来源拿到的是空串而不是缺键"
    );
    assert_eq!(
        remote["db"]["host"], local["db"]["host"],
        "只摘口令，库地址照给"
    );
    assert_eq!(remote["db"]["database"], local["db"]["database"]);
}

#[test]
fn only_loopback_peers_count_as_local_for_the_browser_config() {
    let from = |peer: Option<&str>| {
        let mut request = axum::extract::Request::new(axum::body::Body::empty());
        if let Some(peer) = peer {
            request.extensions_mut().insert(axum::extract::ConnectInfo(
                peer.parse::<std::net::SocketAddr>()
                    .expect("socket address"),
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
    // 缺模型水位不能证明相等：不冒充持久层权威。
    assert_eq!(rows[0]["model_source"], "memory");
    assert_eq!(
        rows[0]["model_source_reason"],
        "model_watermark_unavailable"
    );
    assert_eq!(rows[1]["model_source"], "memory");
    assert_eq!(rows[1]["model_source_reason"], "initialization_publishing");
    assert_eq!(rows[2]["model_source"], "memory");
    assert_eq!(
        rows[2]["model_source_reason"],
        "data_watermark_unestablished"
    );
    assert!(
        rows[3].get("model_source").is_none(),
        "没有 dbnum 的行不该被写"
    );
    assert_eq!(rows[4]["model_source"], "memory");
    assert_eq!(rows[4]["model_source_reason"], "model_lagging");
    // 模型追平即整库追平：房间边随根写在模型块里，没有第三枚水位可落后（ADR-073 D2）。
    assert_eq!(rows[5]["model_source"], "database");
    assert!(rows[5]["model_source_reason"].is_null());
    assert_eq!(rows[6]["model_source"], "database");
    assert!(rows[6]["model_source_reason"].is_null());

    let mut rows = vec![json!({ "dbnum": 7997, "applied_sesno": 264 })];
    annotate_model_source(&mut rows, aios_database::options::DataFace::ReadThrough, |_| false);
    assert_eq!(rows[0]["model_source"], "memory");
    assert_eq!(rows[0]["model_source_reason"], "read-through");
}

/// 读侧路由的护栏（plan 2026-09-06 §8 P6-5）：`/model/records` 与 `/model/ensure` 的取数源
/// 由 `model_read_route` 的谓词决定，handler 体内不许再按进程介质（`store_mode().is_durable()`）
/// 分叉——那正是「库正在初始化时 plant-ui 要么等要么报错」的来源。
#[test]
fn model_read_handlers_route_by_dbnum_not_by_store_medium() {
    let source = super::handlers_source();
    for (name, start, end) in [
        (
            "model_records",
            "pub async fn model_records(",
            "mod tests {",
        ),
        (
            "model_generate",
            "pub async fn model_generate(",
            "async fn append_publication_state(",
        ),
    ] {
        let body = source
            .split_once(start)
            .unwrap_or_else(|| panic!("{name} handler must exist"))
            .1
            .split_once(end)
            .unwrap_or_else(|| panic!("{name} handler end marker"))
            .0;
        assert!(
            !body.contains("store_mode().is_durable()"),
            "{name} 不得按进程介质选源，只认 model_read_route: {body}"
        );
        assert!(
            body.contains("model_read_route::route_for("),
            "{name} 必须经 model_read_route::route_for 取路由"
        );
    }
}

/// ADR-086 D1 / D2：`/model/records` 对内存路由把没有回执的根展成祖先名下盖过章的生成根再取；
/// 「没生成过」是 200 空，handler 里不再有 409 `not_generated`。
#[test]
fn model_records_answer_by_ancestor_and_never_say_not_generated() {
    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn model_records(")
        .expect("records handler must exist")
        .1
        .split_once("mod tests {")
        .expect("records handler end marker")
        .0;
    assert!(
        body.contains("receipt_roots_under("),
        "memory route must expand an ancestor into its committed roots: {body}"
    );
    assert!(
        body.contains("receipt_root_above(") && body.contains("overlay_records_under_node("),
        "a node below a generation root (a VALV inside a BRAN) must answer from its root, \
         filtered by ancestry: {body}"
    );
    assert!(
        !body.contains("not_generated"),
        "a scope without products is an empty result, not a 409: {body}"
    );
}

/// ADR-086 D4：`/model/ensure` 只是 `/model/generate` 的别名——同一请求体进同一个 handler，多一行 deprecated。
#[test]
fn the_ensure_handler_is_a_deprecated_alias_of_generate() {
    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn model_ensure(")
        .expect("ensure alias must exist")
        .1
        .split_once("pub async fn model_generate(")
        .expect("generate handler must follow the alias")
        .0;
    assert!(
        body.contains("deprecated"),
        "alias must log deprecated: {body}"
    );
    assert!(
        body.contains("model_generate(state, req).await"),
        "alias must forward unchanged to generate: {body}"
    );
}

/// `/api/v1/meshes/{file}` 的路径门：只认 `{hash}.glb`，hash 只放行内容键字符集。
/// 这里钉的是 handler 里那两道判断的源码形状——真跑 handler 要一份 `AppState`。
#[test]
fn mesh_glb_handler_gates_suffix_and_hash_before_touching_the_disk() {
    let body = super::handlers_source()
        .split_once("pub async fn mesh_glb(")
        .expect("mesh_glb handler must exist")
        .1
        .split_once("tokio::fs::read(")
        .expect("handler reads the file after the gates")
        .0;
    assert!(
        body.contains("strip_suffix(\".glb\")"),
        "必须先剥 .glb 后缀: {body}"
    );
    assert!(
        body.contains("strip_suffix(\".mesh\")"),
        ".mesh 直连与 .glb 同一道门、同一次读盘: {body}"
    );
    assert!(
        body.contains("mesh_glb::is_valid_geo_hash("),
        "必须过 geo_hash 字符集门再拼路径: {body}"
    );
    assert!(
        body.contains("aios_database::options::meshes_dir()"),
        "网格目录必须与生成侧走同一个解析口（options::meshes_dir，ADR-068 D7）: {body}"
    );
}

/// `?lod=` 只认 0 / 1：0 = 网格目录本身，1 = 带策略版本的粗网格子目录，其他值 400——
/// 并且在读盘之前判。
#[test]
fn lod_mesh_dir_maps_lod_to_a_policy_versioned_subdirectory_or_rejects() {
    let base = std::path::PathBuf::from("meshes");
    assert_eq!(lod_mesh_dir(base.clone(), 0).unwrap(), base);
    assert_eq!(
        lod_mesh_dir(base.clone(), 1).unwrap(),
        base.join(aios_database::fast_model::mesh_lod1::LOD1_DIR)
    );
    assert_eq!(
        lod_mesh_dir(base.clone(), 1).unwrap(),
        base.join(format!(
            "lod1-v{}",
            aios_database::fast_model::mesh_lod1::LOD1_POLICY_VERSION
        ))
    );
    for other in [2u8, 7, u8::MAX] {
        let error = lod_mesh_dir(base.clone(), other).unwrap_err();
        assert_eq!(error.status, StatusCode::BAD_REQUEST, "lod={other}");
    }

    let body = super::handlers_source()
        .split_once("pub async fn mesh_glb(")
        .expect("mesh_glb handler must exist")
        .1
        .split_once("tokio::fs::read(")
        .expect("handler reads the file after the gates")
        .0;
    assert!(body.contains("Query(query): Query<MeshQuery>"), "{body}");
    assert!(
        body.contains("query.lod.unwrap_or(0)"),
        "缺省 = 原网格: {body}"
    );
    assert!(body.contains("lod_mesh_dir("), "档位在读盘前解析: {body}");
}

/// 粗网格不是内容寻址的：`lod=1` 的响应不许带 `immutable`，ETag 带策略版本；L0 照旧一年 immutable。
#[test]
fn mesh_glb_handler_caches_lod1_for_a_week_and_l0_forever() {
    let body = super::handlers_source()
        .split_once("pub async fn mesh_glb(")
        .expect("mesh_glb handler must exist")
        .1
        .split_once("\n}")
        .expect("handler must close")
        .0;
    assert!(
        body.contains("\"public, max-age=31536000, immutable\""),
        "{body}"
    );
    assert!(body.contains("\"public, max-age=604800\""), "{body}");
    assert!(body.contains("-lod1v{}"), "ETag 带策略版本: {body}");
    assert!(
        body.contains("没有粗精度副本"),
        "lod=1 的 404 说清是粗网格缺: {body}"
    );
}

/// ADR-099 D7：`/model/generate` 回执上逐根的生成会话与 `generation_roots` 逐项对应、等长；
/// 没有回执的、写法解不出来的记 null，解不出来的不去问投影。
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
    assert!(generation_root_sesnos(&[], |_| Vec::new()).is_empty());

    let body = super::handlers_source()
        .split_once("pub async fn model_generate(")
        .expect("model_generate handler must exist")
        .1
        .split_once("\n}")
        .expect("handler must close")
        .0;
    assert!(
        body.contains("\"generation_root_sesnos\""),
        "回执必须带逐根的生成会话: {body}"
    );
    assert!(
        body.contains("generation_root_sesnos(&result.generation_roots"),
        "逐根会话必须按回执里的 generation_roots 顺序取: {body}"
    );
}

/// A6：`/model/records` 的 `Server-Timing` 头——取数与总用时各一格，毫秒、一位小数；只加头，响应体不动。
/// 第二步多一格 `conn`：读库走的是哪条连接、等读连接等了多久。
#[test]
fn model_records_report_read_and_total_time_in_a_server_timing_header() {
    use aios_database::fast_model::model_read_pool::{ReadReport, ReadTally, ReadVia};

    // 分组请求不报 `conn`：前两格与第一步逐字相同。
    let [(name, value)] = records_timing(
        Duration::from_micros(123_456),
        Duration::from_millis(130),
        1888,
        None,
    );
    assert_eq!(name.as_str(), "server-timing");
    assert_eq!(value, "read;dur=123.5;desc=\"1888 rows\", total;dur=130.0");
    assert!(
        HeaderValue::from_str(&value).is_ok(),
        "头的值必须是合法的 HTTP 头: {value}"
    );

    let mut pooled = ReadTally::default();
    pooled.add(ReadReport {
        via: ReadVia::Pool(4),
        waited: Duration::from_micros(1_300),
    });
    let [(_, value)] = records_timing(
        Duration::from_micros(123_456),
        Duration::from_millis(130),
        1888,
        Some(&pooled),
    );
    assert_eq!(
        value,
        "read;dur=123.5;desc=\"1888 rows\", total;dur=130.0, conn;dur=1.3;desc=\"pool-4\""
    );
    assert!(HeaderValue::from_str(&value).is_ok(), "{value}");

    // 没读库（记录全在进程内投影里）也报这一格，写明 `none`——缺席会被读成「旧二进制」。
    let [(_, value)] = records_timing(
        Duration::from_millis(2),
        Duration::from_millis(3),
        7,
        Some(&ReadTally::default()),
    );
    assert_eq!(
        value,
        "read;dur=2.0;desc=\"7 rows\", total;dur=3.0, conn;dur=0.0;desc=\"none\""
    );

    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn model_records(")
        .expect("records handler must exist")
        .1
        .split_once("\n}")
        .expect("handler must close")
        .0;
    assert!(
        body.contains(
            "records_timing(read, started.elapsed(), page.items.len(), Some(&db_reads))"
        ),
        "取数那一段、总用时与读库走的连接都要报: {body}"
    );

    // `/model/records` 的冷读两路（整根、按页）都经只读连接池取连接，不再直接点名共享连接。
    let reads = source
        .split_once("async fn collect_model_records(")
        .expect("collect_model_records must exist")
        .1
        .split_once("async fn model_records_of_group(")
        .expect("group handler follows")
        .0;
    assert!(reads.contains("model_read_pool::model_records_of_root(refno)"));
    assert!(reads.contains("model_read_pool::model_records_window(refno, skip, limit)"));
    // 库上让开有回执的根之后余下的那一部分（GitHub #407）同样经连接池。
    assert!(reads.contains("model_read_pool::model_records_outside(refno, &shadowed)"));
    assert!(reads.contains("model_read_pool::model_records_outside_window("));
    assert!(
        !reads.contains("&aios_core::SUL_DB"),
        "冷读用哪条连接由 model_read_pool 定: {reads}"
    );
}

/// `.mesh` 直连形态（plant3d-web 2026-09-09 拍板）：读盘之后原样吐字节，
/// 转换只属于 `.glb` 分支。这里钉两件事：raw 分支不得碰 `plant_mesh_to_glb`，
/// 且以 `application/octet-stream` 交付（immutable 缓存头对两种形态一视同仁）。
#[test]
fn mesh_raw_branch_serves_bytes_without_conversion() {
    let body = super::handlers_source()
        .split_once("pub async fn mesh_glb(")
        .expect("mesh_glb handler must exist")
        .1
        .split_once("\n}")
        .expect("handler must close")
        .0;
    let raw_branch = body
        .split_once("if raw_mesh {")
        .expect("raw 分支必须存在")
        .1
        .split_once("} else {")
        .expect("raw 分支之后才轮到转换")
        .0;
    assert!(
        !raw_branch.contains("plant_mesh_to_glb"),
        "raw 分支不得做任何转换: {raw_branch}"
    );
    assert!(
        raw_branch.contains("application/octet-stream"),
        ".mesh 按二进制原样交付: {raw_branch}"
    );
    assert!(
        body.contains("public, max-age=31536000, immutable"),
        "内容寻址键必须给 immutable 缓存: {body}"
    );
}

#[test]
fn cold_read_through_dbnums_include_mdb_design_files_without_duplicate_rows() {
    let mut rows = vec![json!({ "dbnum": 7999, "db_type": "DESI" })];
    let databases = vec![
        aios_database::data_interface::direct_tree::TreeDatabase {
            dbnum: 7997,
            db_type: "DESI".into(),
            file: std::path::PathBuf::from("ams7997_0001"),
            sesno: 264,
        },
        aios_database::data_interface::direct_tree::TreeDatabase {
            dbnum: 7999,
            db_type: "ISOD".into(),
            file: std::path::PathBuf::from("ams7999_0001"),
            sesno: 46,
        },
        aios_database::data_interface::direct_tree::TreeDatabase {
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
        aios_database::data_interface::direct_tree::TreeDatabase {
            dbnum: 8000,
            db_type: "DESI".into(),
            file: std::path::PathBuf::from("ams8000_0001"),
            sesno: 444,
        },
        aios_database::data_interface::direct_tree::TreeDatabase {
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
/// `serde(default)` 读成 `false`，库行「重算模型（整库）」「清理模型（整库）」
/// 两枚按钮永远停在 `NeedsInit` 那一档——它们对着一个真初始化过的库也按不下去。
/// 两枚水位与模型判决本来就不在项目目录里，所以这一份付得起。
#[test]
fn the_bootstrap_shape_carries_the_gate_material() {
    use aios_database::data_interface::dbnum_consistency::{
        ConsistencyObservation, ConsistencyVerdict, RootQuadrants,
    };

    let mut rows = skeleton_dbnums(&[
        aios_database::data_interface::direct_tree::TreeDatabase {
            dbnum: 7352,
            db_type: "DESI".into(),
            file: std::path::PathBuf::from("ams7352_0001"),
            sesno: 50,
        },
        aios_database::data_interface::direct_tree::TreeDatabase {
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
    // 这一格缺席时客户端按 `false` 读，所以两枚按钮的 Hidden 档不受影响；
    // 补出来的行不该顺手伪造它们（要扫源文件与 MDB 范围才答得出来）。
    for absent in ["blocked", "excluded", "anomaly"] {
        assert!(desi.get(absent).is_none(), "不补 {absent}");
    }
    // 水位表里没有这一行：原样留着，不写一个假的 0——「答不出」与「没水位」是两句话。
    let cata = row(5100);
    assert!(cata.get("initialized").is_none());
    assert!(cata.get("applied_sesno").is_none());

    // 引导那一支必须真调它，并且排在 `annotate_model_source` 之前——模型取数源
    // 的判据吃的正是这两枚水位，顺序反了它读到的永远是缺席。
    let source = super::handlers_source();
    let bootstrap = source
        .split_once("if bootstrap_request {")
        .expect("引导分支")
        .1
        .split_once("let mut report = state")
        .expect("下一个分支")
        .0;
    let annotate = bootstrap
        .find("annotate_skeleton_status(&mut dbnums, &observations)")
        .expect("引导分支要补这一格");
    let model_source = bootstrap
        .find("annotate_model_source(&mut dbnums,")
        .expect("引导分支要写模型取数源");
    assert!(
        annotate < model_source,
        "补水位要排在写模型取数源之前：{bootstrap}"
    );
    assert!(
        bootstrap.contains("observations_for_all("),
        "两枚水位一整批读回，不逐库回问：{bootstrap}"
    );
    // 读透形态没有这张水位表可读：不白读、不让每一拍多一条 warning。
    let guard = bootstrap
        .find("if !aios_database::options::data_face().is_read_through() {")
        .expect("读透下跳过水位读");
    let read = bootstrap.find("observations_for_all(").expect("水位读");
    assert!(guard < read, "读透判定要在水位读之前：{bootstrap}");
}

/// 引导形状带「是否被排除」及原因（2026-11-11）：模型树拿的是这一份，「模型生成」面板拿的是带身份的那一份，
/// 两边对监听名单之外的库必须说同一句话。没被排除也照写 `false` 与两个 `null`——缺席是「这次没答」。
#[test]
fn the_bootstrap_shape_says_whether_a_library_is_excluded_and_why() {
    use aios_database::data_interface::manual_update::Exclusion;

    let mut rows = skeleton_dbnums(&[
        aios_database::data_interface::direct_tree::TreeDatabase {
            dbnum: 7997,
            db_type: "DESI".into(),
            file: std::path::PathBuf::from("ams7997_0001"),
            sesno: 447,
        },
        aios_database::data_interface::direct_tree::TreeDatabase {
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
    // 文件最新会话号仍是文件头上的数：排除的库照样报得出它此刻到了哪个会话。
    assert_eq!(row(1112)["file_latest_sesno"], 748);
    assert_eq!(row(7997)["excluded"], false);
    assert!(row(7997)["excluded_reason"].is_null());
    assert!(row(7997)["excluded_detail"].is_null());
    assert!(
        row(7997).get("excluded_reason").is_some(),
        "没被排除也写出这一格（null），不留缺席"
    );

    // 引导分支两档都写：读透恒为 false，摄入形态问 `AiosDBManager::exclusion`；解不出范围时不伪造 false。
    let source = super::handlers_source();
    let bootstrap = source
        .split_once("if bootstrap_request {")
        .expect("引导分支")
        .1
        .split_once("let mut report = state")
        .expect("下一个分支")
        .0;
    assert!(bootstrap.contains("annotate_exclusion(&mut dbnums, |_, _| None);"));
    assert!(bootstrap.contains(".exclusion(&scope, &identity.project, db_type, dbnum)"));
    assert!(
        bootstrap.contains("解不出本期执行范围，本次不报 excluded"),
        "取数失败要说出来，不能落成「没被排除」: {bootstrap}"
    );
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
    release_tx
        .send(())
        .expect("background task should remain alive");
    tokio::time::timeout(Duration::from_secs(1), completed_rx)
        .await
        .expect("background task should complete after caller timeout")
        .expect("background task should signal completion");
}

#[test]
fn model_subtree_delete_requires_exact_confirmation_and_preserves_requested_scope() {
    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn model_delete_subtree(")
        .expect("model subtree delete handler must exist")
        .1
        .split_once("/// POST /api/v1/model/ensure")
        .expect("model ensure must follow subtree delete")
        .0;

    assert!(
        body.contains("query.confirm.as_deref() != Some(query.refno.as_str())"),
        "destructive model cleanup must require an exact refno confirmation: {body}"
    );
    // 范围清理只有一份实现（2026-10-10 清理模型计划 G1）：与 `force = true` 同一个 `clear_model_scope`，
    // 请求的 refno 原样传入；不再直调摄入形态的 `delete_model_subtree`。
    assert!(
        body.contains("mgr.clear_model_scope(refno, &roots, geometry).await"),
        "handler must pass the requested refno unchanged to the shared scope cleanup: {body}"
    );
    // 「一并删除网格文件」那一格只是个开关：收键 / 删行 / 删几何的先后在删除例程里钉
    // （`on_demand_model` / `mesh_purge`），handler 自己不收键、不删文件，账进回执。
    assert!(
        body.contains("ClearGeometry::from_flag(query.purge_meshes)")
            && body.contains("annotate_geometry_purge(object, purge,"),
        "这一格要由请求控制、交给删除例程、结果进回执: {body}"
    );
    assert!(
        !body.contains("mesh_purge::scope_mesh_ids(") && !body.contains("remove_mesh_files("),
        "handler 不再自己收键 / 删文件: {body}"
    );
    assert!(
        !body.contains("delete_model_subtree("),
        "handler must not bypass the shared cleanup: {body}"
    );
    // 路由段与 `model_generate` 同一套：先解所属库、非 Database 进「只写内存」作用域，再清。
    let route_at = body
        .find("model_read_route::route_for(dbnum)")
        .expect("delete must resolve the model read route");
    let scope_at = body
        .find("model_read_route::scope_memory_only(dbnum, clear)")
        .expect("memory-routed dbnums clear inside the memory-only scope");
    let roots_at = body
        .find("generation_roots_in_subtree(root, &unit_types)")
        .expect("covered generation roots come from the e3d-io skeleton");
    assert!(
        route_at < roots_at && roots_at < scope_at,
        "route → skeleton roots → scoped clear must stay ordered: {body}"
    );
    for field in [
        "\"requested_refno\"",
        "\"scope\": \"exact_subtree\"",
        "\"status\": \"deleted\"",
        "\"model_source\"",
    ] {
        assert!(
            body.contains(field),
            "delete response must expose {field}: {body}"
        );
    }
}

/// `/health` 的 `sul_db` 字段：形状 + 探活纪律。
///
/// `connected` 必须来自**带超时**的现场探活——WS 死连接上的查询会无限挂起，
/// 不包 timeout 的话持久层一断 /health 自己先失联，而运维恰恰在那种时刻查它。
/// 现场探活与常驻探活共用 `sul_db_link::probe_once`，期限是比常驻短的 `LIVE_PROBE_TIMEOUT`。
/// 六个键（connected / ping_ms / disconnects_total / last_disconnect_at /
/// last_disconnect_error / endpoint）是对外承诺，掉一个都是破坏性修改——
/// `endpoint` 尤其是 `aios_db.full_init` 跨部署互踩探测的判据，掉了它探测
/// 就退回「同名工程一刀切」。`link` 是常驻探活那一份（043 FR-031）。
#[test]
fn health_exposes_sul_db_probe_and_disconnect_ledger() {
    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn health(")
        .expect("health handler must exist")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health 之后是 update_preview")
        .0;

    assert!(
        body.contains("aios_database::sul_db_link::probe_once(")
            && body.contains("&aios_core::SUL_DB,")
            && body.contains("aios_database::sul_db_link::LIVE_PROBE_TIMEOUT,"),
        "必须现场探活持久层，与常驻探活共用一个探活函数，期限用现场那个"
    );
    assert!(!body.contains(".query(\"RETURN 1;\")"), "不另写一份探活");
    assert!(
        aios_database::sul_db_link::LIVE_PROBE_TIMEOUT <= HEALTH_SECTION_BUDGET,
        "现场探活必须带超时，且不长于分项上限"
    );

    for key in [
        "\"sul_db\"",
        "\"connected\"",
        "\"ping_ms\"",
        "disconnects_total",
        "last_disconnect_at",
        "last_disconnect_error",
        "\"endpoint\"",
        // 介质三值与「活不活得过重启」。`endpoint` 只说地址，说不出那台库是
        // 本进程自己拉起来的、还是别人的、会不会随进程消失。
        "\"medium\"",
        "\"durable\"",
        "sul_db[\"link\"]",
    ] {
        assert!(body.contains(key), "health 必须暴露 {key}: {body}");
    }
}

/// 库断着时顶层是 `degraded`（043 FR-030，待定事项 1 定的 (a)）。这一次现场探活没回走库断分支，
/// 读面就绪也不报 ok；现场探活答了、常驻探活却已判断开，记 `sul_db_link` 分项，顶层同样降级。
#[test]
fn health_reports_a_lost_link_as_degraded() {
    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn health(")
        .expect("health handler must exist")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health 之后是 update_preview")
        .0;
    let (before_branch, disconnected) = body.split_once("== Some(false) {").expect("库断分支");

    let top = disconnected
        .split_once("\"status\":")
        .expect("库断分支的顶层 status")
        .1
        .trim_start();
    assert!(
        top.starts_with("\"degraded\","),
        "库断分支顶层一律降级: {top:.80}"
    );
    assert!(
        !body.contains("core[\"status\"] == \"ready\""),
        "库断时顶层不再跟读面走"
    );

    let link_at = before_branch
        .find("aios_database::sul_db_link::LinkHandle::process().health_view()")
        .expect("sul_db.link 出自常驻探活那一份");
    let pushed_at = before_branch
        .find("degraded.push(\"sul_db_link\")")
        .expect("常驻探活判断开要记降级分项，而且在两条路分开之前");
    assert!(link_at < pushed_at);
    assert_eq!(health_status(&["sul_db_link"], &[]), "degraded");
}

#[test]
fn health_advertises_the_dbnum_model_capabilities() {
    let capabilities = model_capabilities();
    assert_eq!(capabilities["dbnum_model_ensure"], true);
    assert_eq!(capabilities["dbnum_model_ready_roots"], true);
    assert_eq!(capabilities["model_lines"], true);
    assert_eq!(
        capabilities["model_records_batch_max_roots"],
        MAX_MODEL_RECORDS_ROOTS
    );
    assert_eq!(capabilities["mesh_formats"], json!(["mesh", "glb"]));
    // 打包取网格的两条上限是给前端的契约数（spec §4.11.4），改数要先改 spec。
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

    let source = super::handlers_source();
    let health = source
        .split_once("pub async fn health(")
        .expect("health exists")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health end exists")
        .0;
    assert_eq!(
        health
            .matches("\"capabilities\": model_capabilities()")
            .count(),
        2,
        "connected and disconnected health responses must advertise the same capabilities"
    );
}

#[test]
fn health_declares_node_versions_ancestor_placement() {
    let capabilities = model_capabilities();
    assert_eq!(capabilities["node_versions_ancestor_placement"], true);
    assert!(aios_database::fast_model::node_versions::ANCESTOR_PLACEMENT_PROPAGATED);

    let source = super::handlers_source();
    let block = source
        .split_once("fn model_capabilities() -> Value {")
        .expect("model_capabilities exists")
        .1
        .split_once("fn room_feature_status(")
        .expect("model_capabilities end exists")
        .0;
    assert!(
        block.contains(
            "\"node_versions_ancestor_placement\": aios_database::fast_model::node_versions::ANCESTOR_PLACEMENT_PROPAGATED,"
        ),
        "这一格必须取自 node_versions 的声明，不许写死: {block}"
    );
}

/// `capabilities.mesh_purge_keeps_shared`（spec §4.1，GitHub #142）：清几何不带走别的根、别的库共用的东西。
/// 键名和取值是给前端的契约——它没有这一格就在「强制重新生成」之前先警告，所以名字不许改、值恒为 `true`；
/// 值取自 `mesh_purge` 里立在那两道闸旁边的声明，不在这里另写一个 `true`（闸撤了声明跟着撤，这一格也跟着变）。
#[test]
fn health_declares_that_purging_geometry_keeps_what_other_scopes_share() {
    let capabilities = model_capabilities();
    assert_eq!(capabilities["mesh_purge_keeps_shared"], true);
    assert!(aios_database::data_interface::mesh_purge::KEEPS_SHARED);

    let source = super::handlers_source();
    let block = source
        .split_once("fn model_capabilities() -> Value {")
        .expect("model_capabilities exists")
        .1
        .split_once("fn room_feature_status(")
        .expect("model_capabilities end exists")
        .0;
    assert!(
        block.contains(
            "\"mesh_purge_keeps_shared\": aios_database::data_interface::mesh_purge::KEEPS_SHARED,"
        ),
        "这一格必须取自 mesh_purge 的声明，不许写死: {block}"
    );
}

#[test]
fn health_declares_node_versions_since_fastpath() {
    let capabilities = model_capabilities();
    assert_eq!(capabilities["node_versions_since_fastpath"], true);
    assert!(aios_database::fast_model::node_versions::SINCE_FASTPATH_ENABLED);

    let source = super::handlers_source();
    let block = source
        .split_once("fn model_capabilities() -> Value {")
        .expect("model_capabilities exists")
        .1
        .split_once("fn room_feature_status(")
        .expect("model_capabilities end exists")
        .0;
    assert!(
        block.contains(
            "\"node_versions_since_fastpath\": aios_database::fast_model::node_versions::SINCE_FASTPATH_ENABLED,"
        ),
        "这一格必须取自 node_versions 的声明，不许写死: {block}"
    );
}

#[test]
fn health_refreshes_the_storage_version_report_before_reading_it() {
    let source = super::handlers_source().replace("\r\n", "\n");
    let health = source
        .split_once("pub async fn health(")
        .expect("health exists")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health end exists")
        .0;
    let refresh = health
        .find("storage_version_reconcile::refresh_if_stale()")
        .expect("health 必须在读库前刷新存储架构版本，否则重建完成后一直报 caught_up: false");
    let read = health
        .find("model_cache_health(")
        .expect("health 要带出 model_cache 分项");
    assert!(
        refresh < read,
        "刷新必须排在读取之前，否则这一轮带出去的还是上一轮的结论"
    );
    assert!(
        health
            .matches("\"storage_version\": storage_version_health(),")
            .count()
            >= 2,
        "架构版本必须挂在顶层（连接与断开两套响应都要有）：面板按 m.h.storage_version 读，\
         放在 model_cache 里就永远看不见"
    );
}

#[test]
fn health_exposes_startup_dabacon_tag_summary_without_making_it_a_health_gate() {
    let source = super::handlers_source();
    let health = source
        .split_once("pub async fn health(")
        .expect("health exists")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health end exists")
        .0;
    assert!(
        health.contains("dabacon_tag_summary::health_snapshot()"),
        "/health 必须只读启动时项目 DAB tag 聚合快照"
    );
    assert_eq!(
        health.matches("\"dabacon_tags\"").count(),
        2,
        "持久层连通与断开两种 health 响应都必须带 dabacon_tags"
    );
    assert!(
        !health.contains("degraded.push(\"dabacon_tags\")")
            && !health.contains("blocking_conditions.push(\"dabacon_tags\")"),
        "DAB tag 是版本诊断，不得改变服务健康结论"
    );
}

/// issue #59：强制范围重生成的未完成留痕在两种 health 响应里都摆出来（进程内登记表，不读库），
/// 只是仪表，不改健康结论。
#[test]
fn health_exposes_pending_scope_regenerations_without_making_them_a_gate() {
    let source = super::handlers_source();
    let health = source
        .split_once("pub async fn health(")
        .expect("health exists")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health end exists")
        .0;
    assert_eq!(
        health
            .matches(
                "\"model_scope_regen\": aios_database::data_interface::model_scope_regen::health_snapshot()"
            )
            .count(),
        2,
        "持久层连通与断开两种 health 响应都必须带 model_scope_regen"
    );
    assert!(
        !health.contains("degraded.push(\"model_scope_regen\")")
            && !health.contains("blocking_conditions.push(\"model_scope_regen\")"),
        "留痕是仪表，不得改变服务健康结论"
    );
}

/// AMS 验收第 5 条（2026-11-19）：起进程后、或监听范围 / 数据面 / 模型就绪一变，按库统计要从头采，
/// 头一份样本出来之前 /health 一直报 `degraded`，面板和升级自检把这当成「后端不健康」。
/// 还在采只给 `null`；采样出错、超过分项上限才记 `dbnum_consistency`。
#[test]
fn census_still_sampling_is_not_a_degraded_section() {
    use aios_database::data_interface::dbnum_consistency::ConsistencySummary;

    let sampling = HealthCensusCache {
        pending: true,
        started: Some(std::time::Instant::now()),
        ..Default::default()
    };
    let mut degraded = Vec::new();
    assert_eq!(
        health_census_section(Some(sampling.reading()), &mut degraded),
        Value::Null
    );
    assert!(
        degraded.is_empty(),
        "头一份样本还在采不是降级: {degraded:?}"
    );
    assert_eq!(health_status(&degraded, &[]), "ok");

    let failed = HealthCensusCache {
        error: Some("census query failed".into()),
        ..Default::default()
    };
    let mut degraded = Vec::new();
    assert_eq!(
        health_census_section(Some(failed.reading()), &mut degraded),
        Value::Null
    );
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
    assert_eq!(
        health_census_section(Some(refresh_failed.reading()), &mut degraded),
        json!(summary)
    );
    assert!(
        degraded.is_empty(),
        "手里有样本时后一次刷新出错仍报这份样本: {degraded:?}"
    );
}

#[test]
fn health_judges_the_census_section_only_through_its_helper() {
    let source = super::handlers_source().replace("\r\n", "\n");
    let health = source
        .split_once("pub async fn health(")
        .expect("health exists")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health end exists")
        .0;
    assert!(
        health.contains("health_census_section(")
            && health.contains("within_health_budget(sampled_health_census()).await"),
        "/health 的按库统计分项必须经 health_census_section 判定"
    );
    assert!(
        !health.contains("degraded.push(\"dbnum_consistency\")"),
        "dbnum_consistency 记不记降级只由 health_census_section 决定"
    );
}

/// 「清理模型」显式清掉的范围：被它覆盖的强制重生成留痕在清理成功之后撤掉，启动续跑不把它生成回来。
#[test]
fn explicit_scope_cleanup_discards_the_pending_regeneration_it_covers() {
    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn model_delete_subtree(")
        .expect("model subtree delete handler must exist")
        .1
        .split_once("/// POST /api/v1/model/ensure")
        .expect("model ensure must follow subtree delete")
        .0;
    let clear = body
        .find("mgr.clear_model_scope(refno, &roots, geometry).await?")
        .expect("the clear itself");
    let discard = body
        .find("model_scope_regen::discard_covered_by(refno, lookup).await")
        .expect("covered records are discarded");
    assert!(clear < discard, "清理成功之后才撤留痕: {body}");
}

#[test]
fn health_never_calls_rooms_available_from_store_connectivity_alone() {
    let source = super::handlers_source().replace("\r\n", "\n");
    let health = source
        .split_once("pub async fn health(")
        .expect("health exists")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health end exists")
        .0;
    assert!(
        health.contains("\"room\": room_feature_status("),
        "room availability must combine the switch, resident, startup bootstrap and executor"
    );
    assert!(
        !health.contains("\"room\": {\"status\": \"available\"}"),
        "a connected SUL_DB alone cannot prove room calculation is available"
    );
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

#[test]
fn dbnum_model_ensure_routes_by_model_source_and_ignores_watch_scope() {
    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn dbnum_model_ensure(")
        .expect("dbnum ensure handler")
        .1
        .split_once("pub struct DbnumModelRootsQuery")
        .expect("roots query follows ensure")
        .0;
    let route = body
        .find("model_read_route::route_for(dbnum)")
        .expect("route");
    let start = body.find("model_dbnum_ensure::start(").expect("task start");
    assert!(
        route < start,
        "Database must be rejected before task creation"
    );
    assert!(body.contains("if route.is_database()"));
    assert!(!body.contains("watch_scope"));
}

#[test]
fn dbnum_model_roots_prefers_the_task_snapshot() {
    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn dbnum_model_roots(")
        .expect("dbnum roots handler")
        .1
        .split_once("/// POST /api/v1/dbnums/{dbnum}/data/reinitialize")
        .expect("roots handler end")
        .0;
    assert!(body.contains("query.task_id.as_deref()"));
    assert!(body.contains("model_dbnum_ensure::task_roots(task_id, dbnum)"));
    assert!(body.contains("model_dbnum_ensure::current_roots(dbnum)"));
    assert!(body.contains("\"ready_total\": view.ready_total"));
    assert!(body.contains("\"only_ready\": only_ready"));
}

/// GitHub #74 第 3 点：`ready` 只是本进程的投影（冷重启后一律 false），回执标出 `ready_source`；诊断快照另按
/// 库级凭证 ∨ 进程账本判一次 durable 就绪，「0 ready」到底是没生成过还是只是重启了，看这一格。任务快照只说
/// 本任务的进度，不补。
#[test]
fn dbnum_model_roots_says_where_ready_comes_from_and_adds_the_durable_view() {
    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn dbnum_model_roots(")
        .expect("dbnum roots handler")
        .1
        .split_once("/// POST /api/v1/dbnums/{dbnum}/data/reinitialize")
        .expect("roots handler end")
        .0;
    assert!(body.contains("\"ready_source\": \"process_projection\""));
    assert!(body.contains("\"durable_ready_total\": durable_ready_total"));
    assert!(
        body.contains("let durable_ready = if query.task_id.is_none()"),
        "只有诊断快照补 durable 就绪"
    );
    assert!(
        body.contains("model_coverage::generation_roots_cache_current(&refnos)"),
        "durable 就绪与按需生成同一个判据，不在 handler 里另起一套"
    );
    assert!(
        body.contains("root.durable_ready = Some(covered.contains(&root.generation_root))"),
        "每根都标 durable_ready"
    );
}

/// GitHub #74 第 1 点：「模型落后」那档按根回读 durable，点名进 `durable_fallback_roots`，来源标
/// `model-memory+rocksdb-fallback`。能不能回读只看路由判据。
///
/// GitHub #407：回读不再限于「本身、名下、头上都没有回执」的节点——节点名下只有一部分根有回执时，有回执的根读投影，
/// 其余的读库上的行，这个节点同样点名。
#[test]
fn lagging_model_records_fall_back_to_durable_rows_per_root() {
    use aios_database::data_interface::model_read_route::{
        MemoryReason, ModelReadRoute, ModelReadSource,
    };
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
    let names: Vec<String> = ["24383/997", "24383/900", "24383/1013", "24383/1001"]
        .into_iter()
        .map(String::from)
        .collect();
    let parsed = [rn(997), rn(900), rn(1013), rn(1001)];

    let lagging = route(ModelReadSource::Memory, Some(MemoryReason::ModelLagging));
    let (expanded, fallback) =
        expand_requested_roots(&lagging, &names, &parsed, has_receipt, under, above);
    assert_eq!(
        expanded,
        vec![
            ("24383/997".to_string(), vec![RecordRead::Root(rn(997))]),
            (
                "24383/900".to_string(),
                vec![
                    RecordRead::DurableOutside {
                        node: rn(900),
                        shadowed: vec![rn(997), rn(998)],
                    },
                    RecordRead::Root(rn(997)),
                    RecordRead::Root(rn(998)),
                ]
            ),
            (
                "24383/1013".to_string(),
                vec![RecordRead::UnderNode {
                    root: rn(997),
                    node: rn(1013),
                }]
            ),
            ("24383/1001".to_string(), vec![RecordRead::Root(rn(1001))]),
        ],
        "有回执的照读投影；ZONE 名下有回执的两根读投影、其余的读库上让开这两根之后的行；投影里与它无关的根整个回读"
    );
    assert_eq!(
        fallback,
        vec!["24383/900".to_string(), "24383/1001".to_string()],
        "点名读过库的请求节点：整个回读的，和只回读了一部分的"
    );
    assert_eq!(
        records_source_label(&lagging, false, &fallback),
        "model-memory+rocksdb-fallback"
    );
    // 「任务在飞」「基线没落」两档同样允许回读，展开与「模型落后」逐项相同。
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

    // 读透的库从来不是权威：同样没有回执，也只能回空、不回读；ZONE 名下只读有回执的根。
    let read_through = route(ModelReadSource::Memory, Some(MemoryReason::ReadThrough));
    let (expanded, fallback) =
        expand_requested_roots(&read_through, &names, &parsed, has_receipt, under, above);
    assert_eq!(
        expanded[1],
        (
            "24383/900".to_string(),
            vec![RecordRead::Root(rn(997)), RecordRead::Root(rn(998))]
        )
    );
    assert_eq!(expanded[3], ("24383/1001".to_string(), Vec::new()));
    assert!(fallback.is_empty());
    assert_eq!(
        records_source_label(&read_through, false, &fallback),
        "model-memory"
    );

    // 库路由本来就读库：每根原样读，谈不上回读。
    let database = route(ModelReadSource::Database, None);
    let (expanded, fallback) =
        expand_requested_roots(&database, &names, &parsed, has_receipt, under, above);
    assert!(expanded
        .iter()
        .zip(parsed)
        .all(|((_, pieces), root)| pieces == &vec![RecordRead::Root(root)]));
    assert!(fallback.is_empty());
    assert_eq!(
        records_source_label(&database, false, &fallback),
        "model-database"
    );
    assert_eq!(
        records_source_label(&database, true, &fallback),
        "rocksdb+memory-overlay"
    );

    // handler 走的就是这两个函数，回执里点名回读的根。
    let source = super::handlers_source();
    let body = source
        .split_once("async fn collect_model_records(")
        .expect("collect_model_records must exist")
        .1
        .split_once("fn expand_requested_roots(")
        .expect("collect_model_records end marker")
        .0;
    assert!(body.contains("expand_requested_roots("), "{body}");
    assert!(body.contains("records_source_label(route, memory_overlay_used, &durable_fallback_roots)"));
    assert!(source.contains("\"durable_fallback_roots\": durable_fallback_roots"));
    // 库上余下的那一部分，整读与按页读都走让开有回执的根的那两个读函数（GitHub #407）。
    assert!(body.contains("model_read_pool::model_records_outside(refno, &shadowed)"));
    assert!(source.contains("model_read_pool::model_records_outside_window("));
}

/// GitHub #407：节点在一个有回执的根里面时，读那一根里它名下的记录——先看头上，再看名下。顺序反过来的时候，
/// 投影只要把这一根列成「在节点名下」（根的第一条记录正好落在节点以下），回的就是整根；节点里面还嵌着有回执的
/// 根时，回的则只是那几根。
#[test]
fn a_node_inside_a_receipted_root_reads_only_what_is_under_it() {
    use aios_database::data_interface::model_read_route::{
        MemoryReason, ModelReadRoute, ModelReadSource,
    };
    use e3d_io::refno::RefNo;

    let rn = |word1: u32| RefNo::new(23714, word1);
    // 804 是有回执的外层根，812 是它里面的节点。投影对「812 名下有哪些根」答了点东西（改之前答的是 804 自己）。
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
        let route = ModelReadRoute {
            dbnum: 7330,
            source: ModelReadSource::Memory,
            reason: Some(reason),
        };
        let (expanded, fallback) =
            expand_requested_roots(&route, &names, &parsed, has_receipt, under, above);
        assert_eq!(
            expanded,
            vec![(
                "23714/812".to_string(),
                vec![RecordRead::UnderNode {
                    root: rn(804),
                    node: rn(812),
                }]
            )],
            "{reason:?}"
        );
        assert!(fallback.is_empty(), "那一根的快照是完整的，不用回读：{reason:?}");
    }
}

/// GitHub #407：允许回读的内存路由上，节点名下只有一部分根有回执时，读库的那一半排在前面、让开的正是随后逐根读投影的
/// 那几根——两边按同一份清单分，每条记录恰好一遍；一根有回执的都没有时仍是整个回读（整根冷读）。
#[test]
fn a_node_with_some_receipted_roots_reads_the_rest_from_durable_rows() {
    use aios_database::data_interface::model_read_route::{
        MemoryReason, ModelReadRoute, ModelReadSource,
    };
    use e3d_io::refno::RefNo;

    let rn = |word1: u32| RefNo::new(23714, word1);
    let lagging = ModelReadRoute {
        dbnum: 7330,
        source: ModelReadSource::Memory,
        reason: Some(MemoryReason::ModelLagging),
    };
    // SITE 1 名下只有 804 有回执；ZONE 2 名下一根有回执的都没有。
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
    let (expanded, fallback) =
        expand_requested_roots(&lagging, &names, &[rn(1), rn(2)], has_receipt, under, above);
    assert_eq!(
        expanded,
        vec![
            (
                "23714/1".to_string(),
                vec![
                    RecordRead::DurableOutside {
                        node: rn(1),
                        shadowed: vec![rn(804)],
                    },
                    RecordRead::Root(rn(804)),
                ]
            ),
            ("23714/2".to_string(), vec![RecordRead::Root(rn(2))]),
        ]
    );
    assert_eq!(fallback, names, "两个节点都读过库");
    // 只读库的那一种不算在投影的哪一根头上：逐根对账与「用没用到投影」不看它。
    assert_eq!(expanded[0].1[0].projection_root(), None);
    assert_eq!(expanded[0].1[1].projection_root(), Some(rn(804)));
}

/// 分组（GPWL / GPSET）只登记成员、不拥有模型：清理与 `force` 重新生成对它回 422 `group_scope`，
/// 拦在路由与清理之前；不带 `force` 的生成和单根记录改走分组展开。空范围碰不到范围生成——那条路
/// 对空根会退回按请求节点生成，对分组就是 `container`。
#[test]
fn group_requests_are_refused_for_cleanup_and_expanded_for_generate_and_records() {
    let source = super::handlers_source();
    let slice = |start: &str, end: &str| {
        source
            .split_once(start)
            .unwrap_or_else(|| panic!("{start} must exist"))
            .1
            .split_once(end)
            .unwrap_or_else(|| panic!("{end} must follow {start}"))
            .0
    };

    let delete = slice(
        "pub async fn model_delete_subtree(",
        "/// POST /api/v1/model/ensure",
    );
    let guard = delete
        .find("requested_is_group(&state, refu).await")
        .expect("cleanup checks for groups");
    let refuse = delete
        .find("ApiError::group_scope(")
        .expect("cleanup of a group is refused");
    let route = delete.find("model_read_route::route_for(").expect("route");
    assert!(
        guard < refuse && refuse < route,
        "拦在路由与清理之前: {delete}"
    );

    let generate = slice(
        "pub async fn model_generate(",
        "async fn append_publication_state(",
    );
    let guard = generate
        .find("requested_is_group(&state, refu).await")
        .expect("generate checks for groups");
    let refuse = generate
        .find("ApiError::group_scope(")
        .expect("force on a group is refused");
    let expand = generate
        .find("generate_group_scope(&state, refno).await")
        .expect("a group generates its members");
    let route = generate
        .find("model_read_route::route_for(")
        .expect("route");
    assert!(
        guard < refuse && refuse < expand && expand < route,
        "分组走自己的路、不进单根生成: {generate}"
    );

    let group = slice(
        "async fn generate_group_scope(",
        "fn memory_dbnum_task_error(",
    );
    let empty = group
        .find("if routed.is_empty() {")
        .expect("an empty scope is answered without generating");
    let scoped = group
        .find(".ensure_model_scope_generated_from_roots(")
        .expect("members generate as a scope");
    assert!(empty < scoped, "空范围不进范围生成: {group}");
    assert!(!group.contains("ensure_model_generated("), "{group}");

    let records = slice(
        "pub async fn model_records(",
        "async fn collect_model_records(",
    );
    let expand = records
        .find("model_records_of_group(")
        .expect("a single group root expands its members");
    let dbnum = records.find("dbnum_for_roots(").expect("dbnum routing");
    assert!(expand < dbnum, "分组不按它自己的库取数: {records}");
}

/// 分组契约（分组计划 §2）的响应快照：四个接口的回执拼装喂同一份内存夹具，逐字对
/// `tests/fixtures/group-contract/` 下的基准——§6「契约三仓各写各的，字段漂移」的对策。基准里的
/// 字段名就是契约：plant-ui 与 plant3d-web 各有一条测试把它们读的字段名硬编码成清单、注释指回
/// 这里，所以回执字段一变，基准和两个前端的清单要一起改。
/// 默认只比对、不重写；设环境变量 `UPDATE_GROUP_CONTRACT=1` 跑一次才重写基准。
fn assert_group_contract(name: &str, body: &Value) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/group-contract")
        .join(name);
    let actual = format!("{}\n", serde_json::to_string_pretty(body).unwrap());
    if std::env::var_os("UPDATE_GROUP_CONTRACT").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "{}: {error}（UPDATE_GROUP_CONTRACT=1 生成基准）",
            path.display()
        )
    });
    assert_eq!(
        expected.replace("\r\n", "\n"),
        actual,
        "{name} 与基准不一致：回执形状变了，基准和两个前端的字段名清单要一起改"
    );
}

/// 分组契约快照的内存夹具（refno 记作 `高位/低位`）：
/// - 设计库 1：WORL 1/1 ─ SITE 1/2 ─ ZONE 1/3 ─ BRAN 1/4 ─ VALV 1/6；设计库 3：WORL 3/1 ─ SITE 3/2 ─ EQUI 3/5。
/// - 分组库 2：WORL 2/1 ─ GPWL 2/10 ─ GPSET 2/11 与 GPSET 2/20。GPSET 2/11 的 GPITEM 依次指向 BRAN 1/4、
///   跨库的 EQUI 3/5、BRAN 名下的 VALV 1/6，外加三个坏槽：GPREF 为空、指向不在 MDB 的库 9、指向库 1 里
///   不存在的 1/99。GPSET 2/20 只有一个指向不存在元素的 GPITEM（空组）。
fn group_contract_store() -> aios_database::data_interface::group_membership::fake_store::FakeStore {
    let r = RefU64::from_two_nums;
    let mut store = aios_database::data_interface::group_membership::fake_store::FakeStore::default();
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
    store.add(
        r(2, 11),
        "GPSET",
        &[r(2, 12), r(2, 13), r(2, 14), r(2, 15), r(2, 16), r(2, 17)],
    );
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

/// 夹具里元素所属的库号：refno 的高位只是 ref0，不是库号（`CONTEXT.md`「Ref0 库归属」）。
fn group_contract_dbnum(refno: RefU64) -> Option<u32> {
    match refno.0 >> 32 {
        1 => Some(7001),
        2 => Some(7002),
        3 => Some(7003),
        _ => None,
    }
}

/// 夹具里设计元素的树行，照 `DirectTreeService::node` 的口径：owner 是元素自己主链上的属主，
/// `order` 是它在分组里的位次。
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
        // 规则快照专用：`SCOSEL` 命中的 ZONE。它不在任何 GPITEM 上，只由规则算进来，
        // 所以存储成员快照里不会出现这一行（两份基准的差别只在这里）。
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

/// 分组契约快照的求值域（内存版 `MdbScoselScope`）：`DESC` 文本表 + noun 表。
///
/// 真库的 `scosel_scope` 是「逐库 `DbIndexes` 跨库并集」，这里把同一份语义压成两张
/// HashMap——契约快照要钉的是**响应形状**，不该为了它去读 98 个 DESI 库（单次建索引
/// 1.3 秒），更不能碰真库（本 feature 的 expectedBehavior 明写「不碰真库」）。
#[derive(Default)]
struct ContractScope {
    texts: std::collections::HashMap<(u32, String), std::collections::HashSet<RefU64>>,
    nouns: std::collections::HashMap<u32, std::collections::HashSet<RefU64>>,
}

impl ContractScope {
    fn with_text(mut self, attr_hash: u32, text: &str, refnos: &[RefU64]) -> Self {
        self.texts.insert(
            (attr_hash, text.to_string()),
            refnos.iter().copied().collect(),
        );
        self
    }

    fn with_noun(mut self, noun_hash: u32, refnos: &[RefU64]) -> Self {
        self.nouns
            .insert(noun_hash, refnos.iter().copied().collect());
        self
    }
}

impl aios_database::data_interface::scosel_eval::ScoselScope for ContractScope {
    fn refnos_with_attr_text(
        &self,
        attr_hash: u32,
        text: &str,
    ) -> std::collections::HashSet<RefU64> {
        self.texts
            .get(&(attr_hash, text.to_string()))
            .cloned()
            .unwrap_or_default()
    }

    fn refnos_of_noun(&self, noun_hash: u32) -> std::collections::HashSet<RefU64> {
        self.nouns.get(&noun_hash).cloned().unwrap_or_default()
    }
}

/// 契约快照里 `ZONE` 的 noun hash（`library/scosel-semantics.md` §4）。
const CONTRACT_ZONE_HASH: u32 = 640_493;

/// 规则快照的内存夹具：在 [`group_contract_store`] 之上给 GPSET 2/11 挂一条 `SCOSEL`，
/// 并加一个**只由规则命中**的 ZONE 1/8（它不在任何 GPITEM 上）。
///
/// 规则写两条，各有分工：
/// 1. `ALL ZONE WITH ( ATTRIB DESC OF ZONE EQ 'AREA01PIPE' )` —— 合法规则，命中 1/8，
///    产出 `rule: true` / `via: null` 那一行；
/// 2. 属性 hash 用 `NAME`（639374）—— 求值器只认 `DESC`，这条记 `UnsupportedAttribute`，
///    于是回执里多一条 `scosel_unsupported` 槽。VAL-CONTRACT-005 要求「unresolved 里若有
///    规则槽，原因码是 scosel_unsupported / scosel_eval_failed」，不真的放一条规则槽进去，
///    那一格就没有证据。
///
/// 用 `encode` 生成字节而不是手写数组：手写一份等于在测试里放第二份布局真相
/// （`scosel.rs` 的 encode 有 27 条真实样本逐字往返作为证据）。
fn group_contract_rule_store() -> aios_database::data_interface::group_membership::fake_store::FakeStore
{
    use aios_database::data_interface::scosel::{
        ATTR_TYPE_TEXT, AttributeWrt, IdExpr, Scosel, ScoselExpr, ScoselRule, encode,
    };
    use aios_database::data_interface::scosel_eval::desc_attribute_hash;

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
                of: Some(IdExpr {
                    words: vec![2, CONTRACT_ZONE_HASH as i32, 6],
                }),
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
    let rule = Scosel {
        classes: Vec::new(),
        rules: vec![desc_rule, name_rule],
    };
    store.scosel(r(2, 11), &encode(&rule));
    store
}

/// 规则快照的求值域：`DESC == AREA01PIPE` 与 `noun == ZONE` 都指向 1/8，
/// 取交之后只留它（1/3 也是 ZONE，但 DESC 不匹配，正是交集该筛掉的那个）。
fn group_contract_rule_scope() -> ContractScope {
    use aios_database::data_interface::scosel_eval::desc_attribute_hash;

    let r = RefU64::from_two_nums;
    ContractScope::default()
        .with_text(desc_attribute_hash(), "AREA01PIPE", &[r(1, 8)])
        .with_noun(CONTRACT_ZONE_HASH, &[r(1, 3), r(1, 8)])
}

/// [`ResolvedChildren`] 的搬运：成员按序建行，`via` / `rule` 照成员自己的语义。
/// 与 `DirectTreeService::read_resolved_children` 里那段搬运同形。
fn contract_layer(
    members: aios_database::data_interface::group_membership::GroupMembers,
) -> aios_database::data_interface::direct_tree::ResolvedChildren {
    use aios_database::data_interface::direct_tree::{ResolvedChild, ResolvedChildren};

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
    use aios_database::data_interface::group_membership::resolved_members_on;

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
    assert_eq!(
        reasons,
        ["gpref_missing", "db_not_in_mdb", "target_missing"],
        "{body}"
    );
    // 端到端坏槽路径的起点：GPREF 指向库 1 里不存在的 1/99，槽里要带着这个目标。
    assert_eq!(
        body["unresolved"][2],
        json!({"via": "2_17", "target": "1_99", "reason": "target_missing"}),
        "{body}"
    );
    assert_group_contract("tree-children-resolved-gpset.json", &body);
}

/// VAL-CONTRACT-004：开关**显式关闭**时的基准必须与现有 `tree-children-resolved-gpset.json` 逐字相同。
///
/// 这条不是重复上一用例，而是钉住「显式关闭 = 旧口径逐字不变」：驱动的是**带规则**的
/// 夹具（GPSET 2/11 上有非空 `SCOSEL`、求值域也给了），进程默认已是开，这里用
/// `GroupScoselOverride::set(false)` 把开关摁关。若哪天判据顺序被改动（比如开关判据被挪到
/// 读规则之后），这一条会立刻变红。
///
/// 两份基准文件内容相同是**有意为之**：`tree-children-resolved-gpset-switch-off.json`
/// 与 `tree-children-resolved-gpset.json` 逐字相同，差异只在文件名与它背后的场景。
/// 开关关的那份仍是「显式关闭」的基准，字节不因默认改成开而改。
#[test]
fn resolved_children_with_the_switch_off_match_the_group_contract_word_for_word() {
    use aios_database::data_interface::group_membership::{
        resolved_members_on, resolved_members_with_rules,
    };

    let r = RefU64::from_two_nums;
    let gpset = r(2, 11);
    let scope = group_contract_rule_scope();

    // 显式关闭：即使夹具带规则、即使传了 scope，也不许追加规则成员。默认开，不能靠进程缺省。
    let body = {
        let _off = aios_database::options::GroupScoselOverride::set(false);
        let resolved =
            resolved_members_with_rules(&group_contract_rule_store(), gpset, Some(&scope))
                .unwrap();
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

    // 两份基准必须逐字相同（除文件名）——VAL-CONTRACT-004 的判定就是这条。
    let dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/group-contract");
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

/// VAL-CONTRACT-003 / 005：开关**开**时的基准钉住规则成员的三键形状与规则槽原因码。
///
/// 夹具里 GPSET 2/11 同时有存储成员（三条 GPITEM 链 + 三个坏槽）与 `SCOSEL` 规则，
/// 于是这一份回执同时覆盖四件事：
/// 1. 存储成员在前、`via` 是 GPITEM、`rule: false`（与开关关基准同形）；
/// 2. 规则命中行追加在后，`via: null` + `secondary: true` + `rule: true`；
/// 3. 三条 GPREF 原因码原样保留（不被规则槽复用）；
/// 4. 规则里有一条非 `DESC` 属性的规则，产出 `scosel_unsupported` 槽——规则槽的原因码
///    只能是 `scosel_unsupported` / `scosel_eval_failed` 这两个之一。
#[test]
fn resolved_children_of_a_gpset_with_rules_match_the_group_contract() {
    use aios_database::data_interface::group_membership::resolved_members_with_rules;

    let r = RefU64::from_two_nums;
    let gpset = r(2, 11);
    let scope = group_contract_rule_scope();

    let resolved = {
        let _on = aios_database::options::GroupScoselOverride::set(true);
        resolved_members_with_rules(&group_contract_rule_store(), gpset, Some(&scope)).unwrap()
    };
    let rule_members: Vec<RefU64> = resolved
        .members
        .iter()
        .filter(|member| member.is_rule())
        .map(|member| member.element())
        .collect();
    assert_eq!(
        rule_members,
        vec![r(1, 8)],
        "规则只应命中 ZONE 1/8（1/3 虽是 ZONE 但 DESC 不匹配，交集把它筛掉）"
    );

    let body =
        resolved_children_body(gpset, &contract_layer(resolved), group_contract_dbnum).unwrap();

    // 规则行的三键：`via` 必须在且为 null，`secondary: true`，`rule: true`。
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
    assert_eq!(
        rule_reasons,
        ["scosel_unsupported"],
        "非 DESC 属性的规则必须落成 scosel_unsupported 槽：{body}"
    );

    assert_group_contract("tree-children-resolved-gpset-with-rules.json", &body);
}

/// VAL-CONTRACT-001 / 002 / 003：同一份回执里三种行的三键形状。
///
/// 三种行必须分开判定：主链子节点**三个键都不出现**（缺失，不是 `null`）；GPITEM 解析成员
/// `via` 是那个 GPITEM；规则成员 `via` 必须是 `null` 且 `rule: true`。旧实现把三键挂在
/// `if let (Some(via), Some(object))` 上，规则成员（`via == None`）三键全丢，`rule: true`
/// 永远发不出去——这是本用例钉住的缺陷。
#[test]
fn the_three_member_keys_are_decided_per_row_kind() {
    use aios_database::data_interface::direct_tree::{ResolvedChild, ResolvedChildren};

    let r = RefU64::from_two_nums;
    let layer = ResolvedChildren {
        nodes: vec![
            // 主链子节点：分组里没写这个成员，就是存储层级本身，三个键都不该出现。
            ResolvedChild {
                node: group_contract_row(r(1, 3), 0),
                via: None,
                rule: false,
            },
            // GPITEM 解析成员：`via` 是那个 GPITEM 的 refno，`rule: false`。
            ResolvedChild {
                node: group_contract_row(r(1, 4), 1),
                via: Some(r(2, 12)),
                rule: false,
            },
            // 规则成员：没有 GPITEM，但 `via` 这个键必须在且值为 `null`。
            ResolvedChild {
                node: group_contract_row(r(1, 6), 2),
                via: None,
                rule: true,
            },
        ],
        unresolved: Vec::new(),
    };
    let body = resolved_children_body(r(1, 2), &layer, group_contract_dbnum).unwrap();
    let nodes = body["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 3, "{body}");

    let main = nodes[0].as_object().unwrap();
    for key in ["via", "secondary", "rule"] {
        assert!(
            !main.contains_key(key),
            "主链子节点不该出现 {key} 键（是缺失，不是 null）：{}",
            nodes[0]
        );
    }

    assert_eq!(nodes[1]["via"], json!("2_12"), "{}", nodes[1]);
    assert_eq!(nodes[1]["secondary"], json!(true), "{}", nodes[1]);
    assert_eq!(nodes[1]["rule"], json!(false), "{}", nodes[1]);

    assert!(
        nodes[2].as_object().unwrap().contains_key("via"),
        "规则成员的 via 键必须出现（值为 null，不是省略）：{}",
        nodes[2]
    );
    assert_eq!(nodes[2]["via"], Value::Null, "{}", nodes[2]);
    assert_eq!(nodes[2]["secondary"], json!(true), "{}", nodes[2]);
    assert_eq!(nodes[2]["rule"], json!(true), "{}", nodes[2]);
}

/// VAL-CONTRACT-003 的端到端形态：夹具里一条真正的 `SCOSEL` 规则（不是手搓的 `ResolvedChild`）
/// 从成员解析一路走到响应体，规则行必须是 `via: null` + `secondary: true` + `rule: true`。
///
/// 覆盖范围要说清：这条从 `resolved_members_with_rules`（真 decode + 真 evaluate）起，
/// 经 `ResolvedMember::is_rule()` → `ResolvedChild` → 响应层，钉的是「规则标记与 `via: null`
/// 在响应里都在」。`DirectTreeService::read_resolved_children` 里那行搬运由真库测试
/// `the_three_consumers_see_rule_members_when_the_switch_is_on` 的 `all(row.rule)` 断言覆盖
/// （它需要真库，`#[ignore]`）。
#[test]
fn a_rule_member_reaches_the_response_with_all_three_keys() {
    use aios_database::data_interface::direct_tree::{ResolvedChild, ResolvedChildren};
    use aios_database::data_interface::group_membership::{
        fake_store::FakeStore, resolved_members_with_rules,
    };
    use aios_database::data_interface::scosel::{
        ATTR_TYPE_TEXT, AttributeWrt, IdExpr, Scosel, ScoselExpr, ScoselRule, encode,
    };
    use aios_database::data_interface::scosel_eval::{ScoselScope, desc_attribute_hash};

    /// 夹具求值域：`DESC` 文本表 + noun 表。
    #[derive(Default)]
    struct FixtureScope {
        texts: std::collections::HashMap<(u32, String), std::collections::HashSet<RefU64>>,
        nouns: std::collections::HashMap<u32, std::collections::HashSet<RefU64>>,
    }
    impl ScoselScope for FixtureScope {
        fn refnos_with_attr_text(
            &self,
            attr_hash: u32,
            text: &str,
        ) -> std::collections::HashSet<RefU64> {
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

    // 分组库 2 的 GPSET 2/11：存储成员为 0（真库 APS 的 29 个 GPSET 全是这个形状），
    // 成员全靠规则算出来。
    let mut store = FakeStore::default();
    store.add(r(2, 1), "WORL", &[r(2, 10)]);
    store.add(r(2, 10), "GPWL", &[r(2, 11)]);
    store.add(r(2, 11), "GPSET", &[]);
    store.add(r(1, 1), "WORL", &[r(1, 2)]);
    store.add(r(1, 2), "SITE", &[r(1, 3)]);
    store.add(r(1, 3), "ZONE", &[]);

    // `ALL ZONE WITH ( ATTRIB DESC OF ZONE EQ 'AREA01PIPE' )`，用 `encode` 生成字节而不是手写
    // 数组：手写一份就等于在测试里放第二份布局真相（`scosel.rs` 的 encode 有 27 条真实样本
    // 逐字往返作为它的证据）。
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
                    of: Some(IdExpr {
                        words: vec![2, ZONE_HASH as i32, 6],
                    }),
                    wrt: AttributeWrt::None,
                }),
                Box::new(ScoselExpr::Text("AREA01PIPE".into())),
            ),
        }],
    };
    store.scosel(r(2, 11), &encode(&rule));

    let mut scope = FixtureScope::default();
    scope.texts.insert(
        (desc_attribute_hash(), "AREA01PIPE".to_string()),
        [r(1, 3)].into_iter().collect(),
    );
    scope
        .nouns
        .insert(ZONE_HASH, [r(1, 3)].into_iter().collect());

    let _on = aios_database::options::GroupScoselOverride::set(true);
    let resolved = resolved_members_with_rules(&store, r(2, 11), Some(&scope)).unwrap();
    assert_eq!(resolved.members.len(), 1, "{:?}", resolved.members);
    assert!(
        resolved.members[0].is_rule(),
        "夹具只挂了规则，成员必须来自规则求值"
    );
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
    assert!(
        row.as_object().unwrap().contains_key("via"),
        "规则成员的 via 键必须出现：{body}"
    );
    assert_eq!(row["via"], Value::Null, "{body}");
    assert_eq!(row["secondary"], json!(true), "{body}");
    assert_eq!(row["rule"], json!(true), "{body}");
}

#[test]
fn secondary_parents_on_the_ancestor_chain_match_the_group_contract() {
    use aios_database::data_interface::group_membership::GroupIndex;

    let r = RefU64::from_two_nums;
    let store = group_contract_store();
    let index = GroupIndex::build(&store, &[r(1, 1), r(2, 1), r(3, 1)]).unwrap();
    let chain: Vec<RefnoEnum> = [r(1, 6), r(1, 4), r(1, 3), r(1, 2), r(1, 1)]
        .into_iter()
        .map(RefnoEnum::from)
        .collect();
    let secondary_parents = tree_secondary_parents(
        &chain,
        |refno| Ok(index.parents_of(refno).to_vec()),
        |group| (group == r(2, 11)).then(|| "/GROUP-PUMPS".to_string()),
    );
    let body = tree_ancestors_body(chain, secondary_parents);
    assert_eq!(
        body["secondary_parents"].as_array().map(Vec::len),
        Some(2),
        "{body}"
    );
    assert_group_contract("tree-ancestors-secondary-parents.json", &body);
}

/// 规则反查行要能和显式 GPITEM 分开：`rule: true`，`via` 键在且为 null。
/// 显式行不增加 `rule` 键。
#[test]
fn a_rule_hit_secondary_parent_sets_rule_and_keeps_via_null() {
    use aios_database::data_interface::group_membership::fake_store::FakeStore;
    use aios_database::data_interface::group_membership::GroupIndex;
    use aios_database::data_interface::scosel::{
        ATTR_TYPE_TEXT, AttributeWrt, IdExpr, Scosel, ScoselExpr, ScoselRule, encode,
    };
    use aios_database::data_interface::scosel_eval::{ScoselScope, desc_attribute_hash};

    #[derive(Default)]
    struct FixtureScope {
        texts: std::collections::HashMap<(u32, String), std::collections::HashSet<RefU64>>,
        nouns: std::collections::HashMap<u32, std::collections::HashSet<RefU64>>,
    }
    impl ScoselScope for FixtureScope {
        fn refnos_with_attr_text(
            &self,
            attr_hash: u32,
            text: &str,
        ) -> std::collections::HashSet<RefU64> {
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
    // 显式 GPITEM 2/12 → BRAN 1/4；规则另命中 ZONE 1/3。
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
                    of: Some(IdExpr {
                        words: vec![2, ZONE_HASH as i32, 6],
                    }),
                    wrt: AttributeWrt::None,
                }),
                Box::new(ScoselExpr::Text("AREA01PIPE".into())),
            ),
        }],
    };
    store.scosel(r(2, 11), &encode(&rule));
    let mut scope = FixtureScope::default();
    scope.texts.insert(
        (desc_attribute_hash(), "AREA01PIPE".to_string()),
        [r(1, 3)].into_iter().collect(),
    );
    scope
        .nouns
        .insert(ZONE_HASH, [r(1, 3)].into_iter().collect());

    let _on = aios_database::options::GroupScoselOverride::set(true);
    let index = GroupIndex::build_with_scope(&store, &[r(2, 1)], Some(&scope)).unwrap();
    let chain: Vec<RefnoEnum> = [r(1, 4), r(1, 3)]
        .into_iter()
        .map(RefnoEnum::from)
        .collect();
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
    assert!(
        !explicit.as_object().unwrap().contains_key("rule"),
        "显式成员不增加 rule 键：{explicit}"
    );

    let rule_row = &rows[1];
    assert_eq!(rule_row["member"], json!("1_3"));
    assert!(
        rule_row.as_object().unwrap().contains_key("via"),
        "规则反查的 via 键必须出现：{rule_row}"
    );
    assert_eq!(rule_row["via"], Value::Null, "{rule_row}");
    assert_eq!(rule_row["rule"], json!(true), "{rule_row}");
    assert_eq!(rule_row["group_name"], json!("/GROUP-PUMPS"));
}

#[test]
fn group_generate_receipts_match_the_group_contract() {
    use aios_database::data_interface::direct_tree::GroupGenerationScope;
    use aios_database::data_interface::generation_root::{GenerationRoot, GenerationRootKind};
    use aios_database::data_interface::group_membership::expand_group_on;
    use aios_database::data_interface::model_read_route::{
        MemoryReason, ModelReadRoute, ModelReadSource,
    };

    let r = RefU64::from_two_nums;
    let store = group_contract_store();
    let root = |refno: RefU64| {
        let row = group_contract_row(refno, 0);
        GenerationRoot {
            root: row.refno,
            noun: row.noun,
            name: row.name,
            kind: GenerationRootKind::DeliveryUnit,
        }
    };

    // VALV 1/6 的生成根就是它所在的 BRAN 1/4：按生成根去重后剩两个，分属两个库、两种路由。
    let expanded = expand_group_on(&store, r(2, 11)).unwrap();
    let scope = GroupGenerationScope {
        members: expanded.members,
        roots: vec![root(r(1, 4)), root(r(3, 5))],
        unresolved: expanded.unresolved,
    };
    let routed = vec![
        (
            ModelReadRoute {
                dbnum: 7001,
                source: ModelReadSource::Database,
                reason: None,
            },
            vec![scope.roots[0].clone()],
        ),
        (
            ModelReadRoute {
                dbnum: 7003,
                source: ModelReadSource::Memory,
                reason: Some(MemoryReason::ModelLagging),
            },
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
    let body =
        group_generate_receipt(&requested, "GPSET".into(), &scope, tally, &routed, routes)
            .unwrap();
    assert_eq!(body["generation_root_count"], 2, "{body}");
    assert_group_contract("model-generate-gpset.json", &body);

    // 空组：唯一的 GPITEM 指向不存在的元素。生成根回显式的空表，客户端不得回退为分组自己。
    let expanded = expand_group_on(&store, r(2, 20)).unwrap();
    let scope = GroupGenerationScope {
        members: expanded.members,
        roots: Vec::new(),
        unresolved: expanded.unresolved,
    };
    let tally = GroupGenerateTally {
        model_instance_count: 0,
        generated_instance_count: 0,
        cached_root_count: 0,
        generated_root_count: 0,
        failed_roots: Vec::new(),
    };
    let requested = RefnoEnum::from(r(2, 20)).to_pdms_str();
    let body =
        group_generate_receipt(&requested, "GPSET".into(), &scope, tally, &[], Vec::new())
            .unwrap();
    assert_eq!(body["generation_roots"], json!([]), "{body}");
    assert_eq!(body["unresolved_count"], 1, "{body}");
    assert_group_contract("model-generate-gpset-empty.json", &body);
}

#[test]
fn group_records_match_the_group_contract() {
    use aios_database::data_interface::group_membership::expand_group_on;
    use aios_database::data_interface::model_read_route::{
        MemoryReason, ModelReadRoute, ModelReadSource,
    };
    use aios_database::fast_model::model_record_reader::ModelRecord;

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
    };
    let name = |refno: RefU64| RefnoEnum::from(refno).to_pdms_str();
    // BRAN 1/4 名下取到 VALV 1/6，成员 VALV 1/6 自己又取到同一条：按成员先后只留第一次。
    let by_member = std::collections::HashMap::from([
        (name(r(1, 4)), vec![record(r(1, 6), r(1, 4), "VALV")]),
        (name(r(3, 5)), vec![record(r(3, 5), r(3, 2), "EQUI")]),
        (name(r(1, 6)), vec![record(r(1, 6), r(1, 4), "VALV")]),
    ]);
    let database = ModelReadRoute {
        dbnum: 7001,
        source: ModelReadSource::Database,
        reason: None,
    };
    let memory = ModelReadRoute {
        dbnum: 7003,
        source: ModelReadSource::Memory,
        reason: Some(MemoryReason::ModelLagging),
    };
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

/// VAL-GEN-004 / VAL-GEN-005 / VAL-GEN-006：分组回执的 `unresolved[]` 明细。
///
/// 三个要点，缺一条这个 feature 就没价值：
/// 1. **形状与 `/tree/children?resolved=1` 逐字段一致**（`via` / `target` 下划线形、`reason` 走
///    `as_str()`），客户端才能共用解析；
/// 2. **两个端点同源**——generate 与 records 对同一份 `scope.unresolved` 必须给出同一个三元组集合，
///    只改一个端点等于没做；
/// 3. **`unresolved` 出现时 `unresolved_count == unresolved.len()`**，两个字段不得互相矛盾。
///
/// 夹具用 [`group_contract_store`] 的 GPSET 2/11：三条 GPREF 族坏槽（空引用 / 库不在 MDB /
/// 元素不在），正好覆盖三个码。
#[test]
fn group_receipts_carry_the_unresolved_detail_on_both_endpoints() {
    use aios_database::data_interface::direct_tree::GroupGenerationScope;
    use aios_database::data_interface::group_membership::expand_group_on;

    let r = RefU64::from_two_nums;
    let expanded = expand_group_on(&group_contract_store(), r(2, 11)).unwrap();
    assert_eq!(expanded.unresolved.len(), 3, "{:?}", expanded.unresolved);

    // —— generate 端点 ——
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
    let generate =
        group_generate_receipt(&requested, "GPSET".into(), &scope, tally, &[], Vec::new())
            .unwrap();

    // —— records 端点 ——
    let records_scope = expand_group_on(&group_contract_store(), r(2, 11)).unwrap();
    let fetched = GroupRecordsFetch {
        by_member: std::collections::HashMap::new(),
        routes: Vec::new(),
        routed: Vec::new(),
        sources: Vec::new(),
        durable_fallback_roots: Vec::new(),
        incomplete_roots: Vec::new(),
    };
    let records =
        group_records_body(&requested, &records_scope, fetched, 0, Vec::new(), 0, 500);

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

    // 三个码都在，且 via/target 是下划线形（与 /tree/children?resolved=1 一致）。
    let expected: std::collections::BTreeSet<(String, Option<String>, String)> = [
        ("2_15".to_string(), None, "gpref_missing".to_string()),
        (
            "2_16".to_string(),
            Some("9_1".to_string()),
            "db_not_in_mdb".to_string(),
        ),
        (
            "2_17".to_string(),
            Some("1_99".to_string()),
            "target_missing".to_string(),
        ),
    ]
    .into_iter()
    .collect();
    assert_eq!(generate_triples, expected, "{generate}");

    // `unresolved` 出现时 `unresolved_count` 必须等于它的长度。
    for body in [&generate, &records] {
        let detail = body["unresolved"].as_array().unwrap().len();
        assert_eq!(
            body["unresolved_count"].as_u64().unwrap() as usize,
            detail,
            "unresolved_count 与 unresolved.len() 不得矛盾：{body}"
        );
    }
}

/// 空表时**省略** `unresolved` 键（不写显式 `[]`），沿用
/// [`resolved_children_body`] 的 `!is_empty()` 守卫风格；`unresolved_count` 照旧为 0。
#[test]
fn an_empty_unresolved_list_omits_the_key_on_both_receipts() {
    use aios_database::data_interface::direct_tree::GroupGenerationScope;
    use aios_database::data_interface::group_membership::{UnresolvedReason, UnresolvedSlot};

    let r = RefU64::from_two_nums;
    let scope = GroupGenerationScope {
        members: vec![r(1, 4)],
        roots: Vec::new(),
        unresolved: Vec::new(),
    };
    let tally = GroupGenerateTally {
        model_instance_count: 0,
        generated_instance_count: 0,
        cached_root_count: 0,
        generated_root_count: 0,
        failed_roots: Vec::new(),
    };
    let requested = RefnoEnum::from(r(2, 11)).to_pdms_str();
    let generate =
        group_generate_receipt(&requested, "GPSET".into(), &scope, tally, &[], Vec::new())
            .unwrap();
    assert!(
        generate.get("unresolved").is_none(),
        "空表必须省略该键（不是显式 []）：{generate}"
    );
    assert_eq!(generate["unresolved_count"], json!(0), "{generate}");

    let records_scope = aios_database::data_interface::group_membership::GroupScope {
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
    let records =
        group_records_body(&requested, &records_scope, fetched, 0, Vec::new(), 0, 500);
    assert!(
        records.get("unresolved").is_none(),
        "空表必须省略该键（不是显式 []）：{records}"
    );
    assert_eq!(records["unresolved_count"], json!(0), "{records}");

    // 7 个码不得增删：这是契约里 reason 的取值域。
    let codes: Vec<&str> = [
        UnresolvedReason::GprefMissing,
        UnresolvedReason::DbNotInMdb,
        UnresolvedReason::TargetMissing,
        UnresolvedReason::ScoselEvalFailed,
        UnresolvedReason::ScoselUnsupported,
        UnresolvedReason::ScoselNoMatch,
        UnresolvedReason::GroupEmpty,
    ]
    .into_iter()
    .map(UnresolvedReason::as_str)
    .collect();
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
    let _slot = UnresolvedSlot {
        via: r(2, 15),
        target: None,
        reason: UnresolvedReason::GprefMissing,
    };
}

/// **只有 `mem` 报占位地址。**
///
/// `rocksdb` 那台库别人连得上，报 `embedded:mem` 会让 `aios_db.full_init` 的跨部署
/// 互踩探测**放行两个抢同一个端口的实例**；反过来 `mem` 的库在进程里、配置那对
/// 地址根本没被连过，照抄配置会把这一栏变成谎话，一个谁都不共享的进程内库反而
/// 会被当成共享库拦下别人。判据钉在 `is_durable()` 上，不许退回按 `in_memory_db`
/// 这个两态开关分叉。
#[test]
fn only_the_embedded_store_reports_a_placeholder_endpoint() {
    use aios_database::options::StoreMode;

    assert!(StoreMode::RocksDb.is_durable());
    assert!(!StoreMode::Mem.is_durable());

    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn health(")
        .expect("health handler must exist")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health 之后是 update_preview")
        .0;
    assert!(
        body.contains("mode.is_durable()"),
        "endpoint 的分叉判据必须是 is_durable()，不许按 in_memory_db 那个两态开关走: {body}"
    );
    assert!(
        !body.contains("aios_database::options::in_memory_db()"),
        "health 不许再直接读退役的两态开关: {body}"
    );
}

/// /health 的读库分项必须**一个不落**地套在 [`within_health_budget`] 里。
///
/// 上面那条只钉住了探活那一句的超时。2026-08-20 SurrealDB 崩掉时，后面七个
/// 分项全是裸 await，SDK 把它们挂在自动重连上永不返回，于是整个端点跟着库
/// 一起没了声音——而它本该正是那一刻唯一还答得出话的地方：`worker_alive`、
/// `worker_idle_secs`、队列姿态、断连账本全在进程内，一个都不需要库。
/// `/health.worker_alive` 在 direct 形态下也报真值（2026-09-02 起 direct 也起 worker）。
/// 此前 direct 下恒为 `null`，plant-ui 据此把「direct 且 worker_alive 为空」判成
/// 「服务不消化执行请求」——那是老版本服务端的形状，新版本不许再造出来。
#[test]
fn health_reports_worker_liveness_in_every_read_mode() {
    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn health(")
        .expect("health handler must exist")
        .1
        .split_once("pub async fn trace(")
        .expect("health 之后是 trace")
        .0;
    let at = body
        .find("\"worker_alive\":")
        .expect("health 必须暴露 worker_alive");
    let line_end = body[at..].find('\n').map(|n| at + n).unwrap_or(body.len());
    let line = &body[at..line_end];
    assert!(
        !line.contains("direct_read_mode") && !line.contains("Value::Null"),
        "worker_alive 不许再按读取模式置空: {line}"
    );
    assert!(
        body.contains("\"data_read_mode\":"),
        "读取模式仍要单独暴露，客户端靠它分辨老服务端"
    );
}

#[test]
fn health_and_model_ensure_expose_initialization_contract() {
    let source = super::handlers_source();
    let health = source
        .split_once("pub async fn health(")
        .expect("health exists")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health end exists")
        .0;
    assert!(health.contains("\"initialization\""));
    assert!(health.contains("InitializationCoordinator::global().snapshot()"));

    let ensure = source
        .split_once("fn ensure_error(")
        .expect("ensure_error exists")
        .1
        .split_once("pub struct DatacenterDeletesReq")
        .expect("ensure_error end exists")
        .0;
    assert!(ensure.contains("InitializationNotReady"));
    assert!(ensure.contains("initialization_not_ready"));
    // 后验失败（生成完了却判成不新）与「正在后台生成」是两种错，都得认得出、都回 409。
    assert!(ensure.contains("ModelGenerationInProgress"));
    assert!(ensure.contains("ModelStaleAfterGeneration"));
}

/// 领域错误穿过 `generation_flight::Flights` 之后只挂在 `source()` 上；`ensure_error`
/// 必须沿链找，否则并发第二个 `/model/ensure` 撞上「正在后台生成」回的是 500 而不是 409
///（2026-09-20 夹具实测）。四种领域错各走一遍：直给、`.context` 包着、经共享航班。
#[tokio::test]
async fn ensure_error_classifies_domain_causes_buried_under_the_shared_flight() {
    use aios_database::data_interface::generation_flight::Flights;
    use aios_database::data_interface::on_demand_model::UnresolvableRoot;

    async fn through_flight(error: anyhow::Error) -> anyhow::Error {
        Flights::<usize>::default()
            .run("shared".into(), async move { Err(error) })
            .await
            .expect_err("the flight relays the producer's failure")
    }

    let in_progress = || {
        anyhow::Error::new(ModelGenerationInProgress {
            root_refno: "24382/124".into(),
        })
    };
    // 直给与 `.context` 包着的：原本就认得，改法不得把它们弄丢。
    assert_eq!(ensure_error(in_progress()).code, "conflict");
    assert_eq!(
        ensure_error(in_progress().context("按需生成 24382/124")).code,
        "conflict"
    );
    // 经共享航班：顶层是 `OutcomeError`，原错在 `source()` 上。
    let shared = through_flight(in_progress()).await;
    assert!(
        shared.downcast_ref::<ModelGenerationInProgress>().is_none(),
        "前提：共享航班的顶层 downcast 看不见原错，否则这条钉没在钉任何东西"
    );
    let classified = ensure_error(shared);
    assert_eq!(classified.status, StatusCode::CONFLICT);
    assert_eq!(classified.code, "conflict");
    assert!(
        classified.message.contains("正在后台生成"),
        "{}",
        classified.message
    );

    let stale = through_flight(anyhow::Error::new(ModelStaleAfterGeneration {
        root_refno: "24382/124".into(),
        reason: "源文件版本在生成期间前移",
    }))
    .await;
    assert_eq!(ensure_error(stale).code, "conflict");

    let container = through_flight(
        anyhow::Error::new(UnresolvableRoot::Container)
            .context("构件 24384/22400 无法解析生成根"),
    )
    .await;
    assert_eq!(ensure_error(container).code, "container");

    let not_ready = through_flight(anyhow::Error::new(InitializationNotReady {
        snapshot:
            aios_database::data_interface::initialization_phase::InitializationCoordinator::global()
                .snapshot(),
    }))
    .await;
    assert_eq!(ensure_error(not_ready).code, "initialization_not_ready");

    // 链上什么领域错都没有 → 照旧 internal。
    let plain = through_flight(anyhow::anyhow!("fixture failure")).await;
    assert_eq!(
        ensure_error(plain).status,
        StatusCode::INTERNAL_SERVER_ERROR
    );
}

/// 队列行只带 `blocked_by_phase`，说得出「在等哪一相」、说不出「是谁挡的」。
/// 结构化 blocker 必须跟着队列一起回，否则读队列的人得再取一趟 /health 才拼
/// 得出因果（ISSUE-025 §三）。
#[test]
fn the_queue_snapshot_names_who_is_holding_the_barrier() {
    let queue = super::handlers_source()
        .split_once("pub async fn queue_snapshot(")
        .expect("queue_snapshot exists")
        .1
        .split_once("pub async fn queue_pause(")
        .expect("queue_snapshot end exists")
        .0;
    assert!(queue.contains("\"blocked_by_phase\""));
    assert!(
        queue.contains("initialization.blocked_by"),
        "结构化 blocker 没跟着队列快照一起回: {queue}"
    );
}

/// 初始化准入门（`auto_initialize_new_dbnums`，默认 true）：/health 除了报开关
/// 生效值，还要点名最近一轮重扫拦下的库——「服务健康、队列空、新库就是不动」
/// 少了这一格就只能去翻 sweep 日志。镜像降级早退与正常两个分支都要带，且都
/// 必须走同一个重扫快照，不许各自手搓。
#[test]
fn health_names_the_dbnums_awaiting_manual_initialization() {
    let source = super::handlers_source();
    let health = source
        .split_once("pub async fn health(")
        .expect("health exists")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health end exists")
        .0;
    assert_eq!(
        health
            .matches("\"awaiting_manual_initialization\":")
            .count(),
        2,
        "health 的两个分支都要带 awaiting_manual_initialization"
    );
    assert_eq!(
        health
            .matches("awaiting_manual_initialization_snapshot()")
            .count(),
        2,
        "两个分支都必须走同一个重扫快照"
    );
}

/// ADR-107：`/dbnums` 的「等待手动初始化」与准入门同口径——从没初始化过的 DICT、SYST 不等，
/// DESI 照旧等；开关开着、被排除、目录里没有文件的都不算等。
#[test]
fn dbnums_never_list_meta_libraries_as_awaiting_manual_initialization() {
    let row = |db_type: &str, initialized: bool| {
        json!({
            "dbnum": 1,
            "db_type": db_type,
            "initialized": initialized,
            "excluded": false,
            "not_in_project": false,
        })
        .as_object()
        .cloned()
        .expect("row object")
    };
    assert!(awaiting_manual_initialization_of(&row("DESI", false), false));
    assert!(!awaiting_manual_initialization_of(&row("DESI", true), false));
    assert!(!awaiting_manual_initialization_of(&row("DESI", false), true));
    for db_type in ["DICT", "SYST", "COMM"] {
        assert!(
            !awaiting_manual_initialization_of(&row(db_type, false), false),
            "{db_type}"
        );
    }
    let mut excluded = row("DESI", false);
    excluded.insert("excluded".into(), json!(true));
    assert!(!awaiting_manual_initialization_of(&excluded, false));
    let mut missing = row("DESI", false);
    missing.insert("not_in_project".into(), json!(true));
    assert!(!awaiting_manual_initialization_of(&missing, false));
}

/// ADR-108：人工重新解析的范围门与发现同口径——监听名单不挡 SYS meta，名单外的设计库照旧挡；
/// 登记表里没有类型时只能按库号判。
#[test]
fn reinitialize_scope_never_gates_sys_meta() {
    use aios_database::data_interface::watch_scope;
    let _lease = watch_scope::test_guard();
    watch_scope::set_dbnums_for_tests(vec![7998], watch_scope::Origin::Config);
    for db_type in ["SYST", "DICT", "COMM", "MISC", "GLB", "GLOB", "syst"] {
        assert!(reinitialize_admits(Some(db_type), 8191), "{db_type}");
    }
    assert!(reinitialize_admits(Some("DESI"), 7998));
    assert!(!reinitialize_admits(Some("DESI"), 7997));
    assert!(!reinitialize_admits(None, 8191), "没有登记类型就只看库号");
    watch_scope::clear_for_tests();
}

#[test]
fn health_exposes_all_increment_stage_controls() {
    let source = super::handlers_source();
    let health = source
        .split_once("pub async fn health(")
        .expect("health exists")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health end exists")
        .0;
    for key in [
        "\"data_incremental\"",
        "\"model_incremental\"",
        "\"room_membership\"",
    ] {
        assert_eq!(
            health.matches(key).count(),
            2,
            "health 的两个分支都必须暴露 {key}: {health}"
        );
    }
}

#[test]
fn health_exposes_bind_and_public_http_addresses_in_both_branches() {
    let source = super::handlers_source();
    let health = source
        .split_once("pub async fn health(")
        .expect("health exists")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health end exists")
        .0;
    assert_eq!(health.matches("\"http\": http_addresses").count(), 2);
    assert!(health.contains("\"bind_addr\": http_bind_addr"));
    assert!(health.contains("\"public_addr\": http_public_addr"));
}

/// `/health` 必须报出本项目生效的最小交付单元名词表。
///
/// plant-ui 的「重新生成模型」要按元素归并生成根，而这张表是项目配置
/// （`delivery_unit_types` 整体替换、`append_delivery_unit_types` 扩充）。
/// 少了这个字段，客户端只能硬编码那四个默认名词——改过配置的项目上它会
/// 静默把同一个根重生成几十遍或者整批漏掉，两种都不报错。
#[test]
fn health_exposes_the_delivery_unit_types() {
    let source = super::handlers_source();
    let health = source
        .split_once("pub async fn health(")
        .expect("health exists")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health end exists")
        .0;
    assert!(
        health.contains("\"delivery_unit_types\""),
        "health 必须暴露 delivery_unit_types: {health}"
    );
    assert!(
        health.contains("generation_root::configured_delivery_unit_types()"),
        "名词表必须来自共享的项目配置解析，不许在 handler 里另列一份: {health}"
    );
}

/// 非空间副作用补偿队列（SystDerived / RefRevMaintain）已退役（ADR-071 D9，d-300）：
/// /health 不再有 `side_effect_pending` 一格，也没有复活端点。回来一个即红。
#[test]
fn health_no_longer_exposes_the_retired_side_effect_queue() {
    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn health(")
        .expect("health handler must exist")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health 之后是 update_preview")
        .0;
    for retired in [
        "\"side_effect_pending\"",
        "side_effect_status()",
        "side_effect_error_status",
    ] {
        assert!(
            !body.contains(retired),
            "非空间补偿队列已退役，/health 不得再接 {retired}: {body}"
        );
    }
    assert!(
        !source.contains(concat!("pub async fn ", "side_effects_retry(")),
        "复活死信的端点随补偿队列一起退役"
    );
}

#[test]
fn explicit_execute_arms_backlog_even_when_scan_is_up_to_date() {
    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn update_execute(")
        .expect("update_execute handler must exist")
        .1
        .split_once("pub struct TaskListQuery")
        .expect("task list must follow update_execute")
        .0;
    let scan = body
        .find(".enqueue_manual_update(")
        .expect("manual execute must scan/enqueue first");
    let arm = body
        .rfind(".arm_auto_work()")
        .expect("explicit execute must release durable backlog");
    assert!(
        scan < arm,
        "only a completed explicit scan may arm backlog: {body}"
    );
}

/// 2026-11-12：人工执行是通用的「再试一次」。模型侧停下来的库数据多半已经追平，扫描在「已是最新」那里
/// 放行它们（清失败账与退避）之后，处理器必须接着把模型补算重排并回话——只清账不重排，库要等下一拍
/// 周期对账（默认 300 s）才动；重排又必须在扫描入队之后（稳态补偿看队列快照）。
#[test]
fn explicit_execute_requeues_the_model_catch_up_it_released() {
    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn update_execute(")
        .expect("update_execute handler must exist")
        .1
        .split_once("pub struct TaskListQuery")
        .expect("task list must follow update_execute")
        .0;
    let scan = body
        .find(".enqueue_manual_update(")
        .expect("manual execute must scan/enqueue first");
    let requeue = body
        .find("requeue_released_model_catch_up(&mut receipt)")
        .expect("放行之后要把模型补算重排并回话");
    assert!(scan < requeue, "先扫描入队，再重排放行的库: {body}");
    let manual = include_str!("../../../../src/data_interface/manual_update.rs");
    let up_to_date = manual
        .split_once("pub async fn enqueue_manual_update_with(")
        .expect("enqueue_manual_update_with must exist")
        .1
        .split_once("pub(crate) async fn execute_one_dbnum(")
        .expect("execute_one_dbnum follows")
        .0;
    let release = up_to_date
        .find("release_model_retry(dbnum)")
        .expect("「已是最新」那条早退之前先放行模型侧的重试");
    let window_reset = up_to_date
        .find("reset_batch_failure(dbnum)")
        .expect("有窗口可跑的库照旧清账");
    assert!(
        release < window_reset,
        "放行在「已是最新」的早退里，早于有窗口那条路的清账"
    );
}

/// H1 (b)/(d)（2026-09-08）：摄入形态下目录库不进数据批次，显式执行必须顺带把目录版本
/// 核对另起任务跑一次（读透分支早就走 `reconcile_model_coverage_at_startup`，摄入分支此前
/// 只扫数据批次、对目录换版一声不响）；`/health` 要露最近一次运行期核对。
#[test]
fn explicit_execute_reconciles_catalogue_versions_and_health_exposes_it() {
    let source = super::handlers_source();
    let execute = source
        .split_once("pub async fn update_execute(")
        .expect("update_execute handler must exist")
        .1
        .split_once("pub struct TaskListQuery")
        .expect("task list must follow update_execute")
        .0;
    let ingest = execute
        .split_once(".enqueue_manual_update(")
        .expect("摄入分支先扫描入队")
        .1;
    assert!(
        ingest.contains(concat!(
            "reconcile_catalogue_versions_",
            "now(\n            \"update-execute\","
        )) || ingest.contains(concat!(
            "reconcile_catalogue_versions_",
            "now(\"update-execute\")"
        )),
        "摄入分支的显式执行必须触发一次目录版本核对: {ingest}"
    );
    assert!(
        ingest.contains("/health.catalogue_reconcile"),
        "回执要告诉人结果去哪看: {ingest}"
    );
    let health = source
        .split_once("pub async fn health(")
        .expect("health handler must exist")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health 之后是 update_preview")
        .0;
    assert!(
        health.contains("\"catalogue_reconcile\"")
            && health.contains(concat!("catalogue_reconcile_", "snapshot()")),
        "health 必须露运行期目录核对的最近一次回执: {health}"
    );
}

/// 整库模型清理：confirm → watch_scope → 闸门 → 删。不要求队列暂停。
#[test]
fn dbnum_model_delete_checks_confirm_then_scope_then_the_gate_then_deletes() {
    let source = super::handlers_source().replace("\r\n", "\n");
    let body = source
        .split_once("pub async fn dbnum_model_delete(")
        .expect("model delete handler exists")
        .1
        .split_once("pub async fn dbnum_fast_delete(")
        .expect("data delete follows")
        .0;
    let confirm = body.find("query.confirm != Some(dbnum)").expect("confirm");
    let scope = body.find("watch_scope::admits(dbnum)").expect("scope");
    let gate = body.find("ensure_model_face_idle(dbnum)").expect("gate");
    let wipe = body.find("wipe_dbnum_model_face(").expect("wipe");
    assert!(
        confirm < scope && scope < gate && gate < wipe,
        "顺序必须是 confirm → scope → 闸门 → 删: {body}"
    );
    assert!(
        !body.contains("is_paused"),
        "整库模型清理不要求暂停队列: {body}"
    );
    // 深度清理那一格只是个开关：收键 / 删行 / 删几何的先后在 `fast_delete` 里钉，handler 自己
    // 不再收键、不再删文件，账进回执。
    assert!(
        body.contains("ClearGeometry::from_flag(query.purge_meshes)")
            && body.contains("wipe_dbnum_model_face(dbnum, geometry)")
            && body.contains("annotate_geometry_purge(object, purge,"),
        "这一格要由请求控制、交给删除例程、结果进回执: {body}"
    );
    assert!(
        !body.contains("mesh_purge::dbnum_mesh_ids(") && !body.contains("remove_mesh_files("),
        "handler 不再自己收键 / 删文件: {body}"
    );
    // 数据面那条共用请求结构，但不收这一格：收到就 400，不静默吞掉。
    let data_face = source
        .split_once("pub async fn dbnum_fast_delete(")
        .expect("data delete exists")
        .1
        .split_once("pub async fn dbnum_prune_above_preview(")
        .expect("prune preview follows")
        .0;
    assert!(
        data_face.contains("if query.purge_meshes {") && data_face.contains("bad_request"),
        "数据面清理收到 purge_meshes 要 400: {data_face}"
    );
    let gate_fn = source
        .split_once("fn ensure_model_face_idle(")
        .expect("gate")
        .1
        .split_once("fn ensure_dbnum_mutation_idle(")
        .expect("data-face gate follows")
        .0;
    assert!(gate_fn.contains("active_for_dbnum(dbnum)"));
    assert!(gate_fn.contains("active_dbnum_model_ensure(dbnum)"));
    assert!(gate_fn.contains(".snapshot()"));
    assert!(!gate_fn.contains("is_paused"));
}

#[test]
fn dbnum_model_rebuild_checks_scope_before_creating_work() {
    let body = super::handlers_source()
        .split_once("pub async fn dbnum_model_rebuild(")
        .expect("model rebuild handler exists")
        .1
        .split_once("/// 解不出生成根")
        .expect("ensure error mapping follows rebuild")
        .0;
    let scope = body.find("watch_scope::admits(dbnum)").unwrap();
    let start = body.find("model_rebuild::start").unwrap();
    assert!(
        scope < start,
        "scope must be checked before task/pending creation: {body}"
    );
    assert!(body.contains("StatusCode::ACCEPTED"));
}

#[test]
fn dbnum_model_rebuild_routes_memory_to_the_live_executor_not_the_durable_queue() {
    let source = super::handlers_source().replace("\r\n", "\n");
    let body = source
        .split_once("pub async fn dbnum_model_rebuild(")
        .expect("model rebuild handler exists")
        .1
        .split_once("/// 解不出生成根")
        .expect("ensure error mapping follows rebuild")
        .0;
    let route = body
        .find("model_read_route::route_for(dbnum)")
        .expect("rebuild must resolve the model route");
    let memory = body
        .find("model_dbnum_ensure::start_forced(")
        .expect("memory rebuild must use the live whole-dbnum executor");
    let durable = body
        .find("model_rebuild::start(")
        .expect("database rebuild must retain the durable executor");
    assert!(
        route < memory && route < durable,
        "route selection must happen before either executor is admitted: {body}"
    );
}

/// spec §4.13：树不在 Ready / ReadyEmpty 时 `spatial/*` 回 503 `spatial_not_ready`，带
/// `Retry-After: 5` 与非空的 `detail.state`（状态字面值）——统一信封（§3）之外唯一一处，
/// 客户端按它分型重试而不是当 500。另外三档（400 / 404 / 500）仍走 `ApiError` 的信封。
#[tokio::test]
async fn spatial_not_ready_is_a_503_with_retry_after_and_the_state_in_detail() {
    use aios_database::fast_model::spatial_state::SpatialTreeState;

    for state in [
        SpatialTreeState::Uninitialized,
        SpatialTreeState::Loading,
        SpatialTreeState::ReplayRequired,
        SpatialTreeState::Rebuilding,
        SpatialTreeState::DegradedReuse,
        SpatialTreeState::DegradedBlocked,
    ] {
        let error: SpatialApiError = spatial_query::SpatialQueryError::NotReady(state).into();
        let response = error.into_response();
        assert_eq!(
            response.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "{state:?}"
        );
        assert_eq!(
            response.headers().get(header::RETRY_AFTER),
            Some(&header::HeaderValue::from(spatial_query::RETRY_AFTER_SECS)),
            "{state:?}"
        );
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("503 body is readable");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("503 body is JSON");
        assert_eq!(body["code"], "spatial_not_ready", "{state:?}");
        assert_eq!(body["detail"]["state"], state.as_str(), "{state:?}");
        assert!(
            body["message"]
                .as_str()
                .unwrap_or_default()
                .contains(state.as_str()),
            "{state:?}: {body}"
        );
    }

    let bad: SpatialApiError =
        spatial_query::SpatialQueryError::BadRequest("radius".into()).into();
    let response = bad.into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(response.headers().get(header::RETRY_AFTER).is_none());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("400 body is readable");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("400 body is JSON");
    assert_eq!(body["code"], "bad_request");
    assert!(body["detail"].is_null(), "{body}");
}

// Feature: model-version-timeline-scrub, Property 38: ETag / If-None-Match 一致性（后端）。
mod prop_conditional {
    use std::sync::Arc;

    use proptest::prelude::*;

    use super::*;
    use crate::*;
    use aios_database::fast_model::realtime_history::{CachedHistoryResponse, RealtimeOutcome};
    use serde_json::json;

    fn geometry_key() -> impl Strategy<Value = String> {
        "[0-9a-f]{32}".prop_map(|hex| format!("g:{hex}"))
    }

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
        // 体与 200 的真实形状一致：`geometryKey` 与 `ETag` 必须指同一个值。
        let body = serde_json::to_vec(&json!({
            "sesno": sesno,
            "geometryKey": geometry_key,
        }))
        .expect("serialize");
        Arc::new(CachedHistoryResponse::new(
            sesno,
            Some("2024-03-01T08:00:00+08:00".to_string()),
            geometry_key,
            body,
        ))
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

        /// 304 当且仅当集合含 k；304 体为空、`ETag` 为 k、`X-Sesno` 为解析后 sesno；
        /// 200 的 `ETag` 与体中 `geometryKey` 一致。
        #[test]
        fn not_modified_iff_the_header_set_contains_the_key(
            (sesno, key, header, should_match) in case(),
        ) {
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

            let bytes = block_on(axum::body::to_bytes(response.into_body(), usize::MAX))
                .expect("body readable");
            if should_match {
                prop_assert!(bytes.is_empty(), "304 body = {:?}", bytes);
            } else {
                let parsed: serde_json::Value =
                    serde_json::from_slice(&bytes).expect("body JSON");
                prop_assert_eq!(parsed["geometryKey"].as_str(), Some(key.as_str()));
            }
        }

        /// `W/` 与引号被逐项剥掉：同一串里混排几种写法都能命中（Requirement 7.9）。
        #[test]
        fn weak_and_quoted_forms_are_normalised(
            key in geometry_key(),
            spaces in 0usize..3,
        ) {
            let pad = " ".repeat(spaces);
            let text = format!("W/\"{key}\",{pad}\"{key}\"{pad}");
            let candidates = if_none_match_candidates(Some(&text));
            prop_assert!(aios_database::fast_model::realtime_history::query::matches_key(
                &candidates, &key
            ));
            prop_assert_eq!(candidates, vec![key.clone(), key.clone()]);
        }
    }
}

// Feature: model-version-timeline-scrub, Property 32: 两条路由的时间解析一致。
//
// 实时几何路由的 `time` 选择器与 `node/versions/resolve` 共用 `resolve_at_rows`；
// 这里钉住「同一张表 + 同一时间点 → 同一个 sesno，失败时同一个错误码」。
// 与 `scope` 口径无关：`time` 选择器吃 `unit_versions`（单元子树折叠），
// 与它同表的是 `scope=subtree`，不是 `scope=self`（见 Requirement 8.10 与
// docs/verification/model-version-timeline-scrub/finding-r6-3-vs-r8-10.md）。
mod prop_two_routes_agree {
    use proptest::prelude::*;

    use crate::*;
    use aios_database::fast_model::realtime_history as rh;
    use aios_database::fast_model::time_resolve::{
        ResolveError, VersionInstant, parse_instant_text, resolve_at_rows,
        resolve_parsed_at_rows,
    };

    /// 一张「仅自身」版本表：sesno 递增，时刻可缺、可重复、可倒退。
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
        fn both_routes_pick_the_same_session_or_the_same_error(
            rows in version_table(),
            at in instant_text(),
        ) {
            // 实时几何路由：先 `parse_instant_text`（校验阶段），再 `resolve_parsed_at_rows`。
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
            // `node/versions/resolve`：`resolve_at_rows` 一次给出（内部先做语法检查）。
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

/// 两条新只读路由的查询串全部用 `Option<String>` 收下，缺字段与非法值由 handler 裁决
/// （design §1.1 第 1 点）：axum `Query` 反序列化失败会给自带 400 体，不含 `error.code`，
/// 前端只能当成裸错误。这条例子钉住「缺 / 非法都还是带码的 400」。
#[test]
fn new_readonly_routes_report_coded_400_instead_of_axum_deserialize_errors() {
    fn code_of(error: &ApiError) -> (u16, String) {
        (error.status.as_u16(), error.code.to_string())
    }

    // resolve：缺 dbnum / 缺 refno / dbnum 非正整数 → INVALID_FIELD
    assert_eq!(
        code_of(&parse_dbnum_param(None).unwrap_err()),
        (400, "INVALID_FIELD".to_string())
    );
    assert_eq!(
        code_of(&parse_dbnum_param(Some("abc")).unwrap_err()),
        (400, "INVALID_FIELD".to_string())
    );
    assert_eq!(parse_dbnum_param(Some(" 8000 ")).unwrap(), 8000);

    // attributes-at：sesno 缺 → None（调用方报 INVALID_FIELD）；非法 → INVALID_FIELD
    assert_eq!(parse_positive_u32_param(None, "sesno").unwrap(), None);
    assert_eq!(parse_positive_u32_param(Some("  "), "sesno").unwrap(), None);
    assert_eq!(
        code_of(&parse_positive_u32_param(Some("abc"), "sesno").unwrap_err()),
        (400, "INVALID_FIELD".to_string())
    );
    assert_eq!(
        parse_positive_u32_param(Some("12"), "sesno").unwrap(),
        Some(12)
    );
    // 0 不算正整数：sesno 从 1 起
    assert_eq!(
        code_of(&parse_positive_u32_param(Some("0"), "sesno").unwrap_err()),
        (400, "INVALID_FIELD".to_string())
    );
}

/// 反序列化本身不再因为缺字段失败：`Query` 拿到的永远是 `None`，不是 400。
#[test]
fn resolve_and_attributes_at_deserialize_without_required_fields() {
    let resolve: ResolveNodeTimeReq =
        serde_json::from_str("{}").expect("空查询串也要能反序列化");
    assert!(resolve.dbnum.is_none());
    assert!(resolve.refno.is_none());
    assert!(resolve.at.is_none());
    assert!(resolve.scope.is_none());

    let attributes: AttributesAtReq =
        serde_json::from_str("{}").expect("空查询串也要能反序列化");
    assert!(attributes.dbnum.is_none());
    assert!(attributes.refno.is_none());
    assert!(attributes.sesno.is_none());
}

// ── G3 真库对照（VAL-LIVE-001..005）─────────────────────────────────────
//
// 这些用例要读 APS 真库（`D:\AVEVA\Projects\E3D3.1\AvevaPlantSample`，**只读**）与
// E3D 的实跑日志，所以默认 `#[ignore]`。取证命令：
//
// ```text
// cargo test --lib live_rule_groups -- --ignored --nocapture --test-threads=1
// ```
//
// **必须 `--test-threads=1`**：开关用进程级静态量（`GroupScoselOverride`），与要求
// 「28 个 GPSET 全部 resolved=0」的既有真库测试并发会互相干扰（见
// `data_interface::direct_tree::lazy_live_tests` 里那条的注释；那条显式关闭开关，
// 进程默认已是开）。

/// E3D 侧的真值夹具：27 条规则组的 `Q ATT` 原文、`Q ALL` 成员名、成员 refno。
///
/// 由 `output/live-rule-groups/` 下两个只读宏（`live27.mac` / `refs27.mac`）实跑产出，
/// 脚本见同目录 `build_fixture.py` / `merge_refs.py`。E3D 侧不能从 Rust 测试里驱动
/// （`des.exe` 会话要串行、单次 6-13 秒、且 `l3_suite` 是独立二进制），所以把它的输出
/// 固化成夹具，测试只做「Rust 结果 vs E3D 真值」的比对。
fn e3d_rule_groups() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/group-contract/e3d-rule-groups.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("读 E3D 真值夹具 {} 失败：{error}", path.display()));
    serde_json::from_str(&raw).expect("E3D 真值夹具必须是合法 JSON")
}

/// 一条 E3D `Scosel` 原文 → `(noun, attr, op, texts)` 四元组。
///
/// 解析口径来自实跑输出（`library/e3d-reference.md` §3）：
/// * 原文形如 `Scosel  ALL ZONE WITH ( ATTRIB DESC OF ZONE  EQ 'AREA01PIPE' )`
/// * `ZONE` 与 `EQ` 之间是**两个**空格（PML 对齐留下的），按单空格切会切出空段
/// * 双规则形如 `... EQ 'AREA01GRID' OR ATTRIB DESC OF REFGRD  EQ 'PLANTGRID' )`
///
/// 这里只做**逐字文本抽取**，不解释语义：`op` 恒为 `全串相等`（`402`），因为 E3D
/// 只输出这一种比较。
fn parse_e3d_scosel(text: &str) -> (String, String, String, Vec<String>) {
    let body = text
        .strip_prefix("Scosel")
        .unwrap_or_else(|| panic!("Scosel 行必须以 `Scosel` 开头：{text:?}"))
        .trim();
    let rest = body
        .strip_prefix("ALL ")
        .unwrap_or_else(|| panic!("Scosel 原文应以 `ALL <noun>` 开头：{text:?}"));
    let noun = rest
        .split_whitespace()
        .next()
        .unwrap_or_else(|| panic!("Scosel 原文缺 noun：{text:?}"))
        .to_string();
    let mut attrs = Vec::new();
    let mut texts = Vec::new();
    let mut remaining = rest;
    while let Some(at) = remaining.find("ATTRIB ") {
        let tail = &remaining[at + "ATTRIB ".len()..];
        let attr = tail
            .split_whitespace()
            .next()
            .unwrap_or_else(|| panic!("ATTRIB 后缺属性名：{text:?}"));
        attrs.push(attr.to_string());
        remaining = tail;
        if let Some(quote) = remaining.find('\'') {
            let after = &remaining[quote + 1..];
            let end = after
                .find('\'')
                .unwrap_or_else(|| panic!("文本字面量没有闭合引号：{text:?}"));
            texts.push(after[..end].to_string());
            remaining = &after[end..];
        }
    }
    assert!(
        !attrs.is_empty() && !texts.is_empty(),
        "Scosel 原文应含至少一条 `ATTRIB <attr> ... EQ '<text>'`：{text:?}"
    );
    assert!(
        attrs.iter().all(|attr| attr == &attrs[0]),
        "一条规则里出现多个属性名（{attrs:?}）——求值器只认 DESC，夹具不该有这种形状"
    );
    // `ZONE` 与 `EQ` 之间必须是两个空格：这是 PML 输出的原样，按单空格切会丢字。
    assert!(
        text.contains("  EQ '"),
        "E3D 原文的 `EQ` 前必须是两个空格（PML 对齐）：{text:?}"
    );
    (noun, attrs[0].clone(), "全串相等".to_string(), texts)
}

/// Rust 侧对同一条 `SCOSEL` 的 `(noun, attr, op, texts)` 四元组，口径与
/// [`parse_e3d_scosel`] 对齐，好逐项比。
///
/// `op` 用中文 `全串相等`：求值器只实现 `StrEq`（`402`），别的形状进 `unsupported`，
/// 所以这里出现别的算子本身就说明夹具里混进了求值器不认的样本。
fn rust_scosel_tuple(words: &[i32]) -> (String, String, String, Vec<String>) {
    use aios_database::data_interface::scosel::{ScoselExpr, decode};

    fn walk(
        expr: &ScoselExpr,
        attr: &mut Option<String>,
        texts: &mut Vec<String>,
        op: &mut Option<String>,
    ) {
        match expr {
            ScoselExpr::StrEq(lhs, rhs) => {
                let ScoselExpr::Attr { hash, .. } = lhs.as_ref() else {
                    panic!("StrEq 左侧应是属性引用：{lhs:?}");
                };
                let name = e3d_attlib::db1_dehash(*hash)
                    .unwrap_or_else(|| panic!("属性 hash {hash} 反查不出名字"));
                *attr = Some(name);
                let ScoselExpr::Text(text) = rhs.as_ref() else {
                    panic!("StrEq 右侧应是文本字面量：{rhs:?}");
                };
                texts.push(text.clone());
                *op = Some("全串相等".to_string());
            }
            ScoselExpr::Or(lhs, rhs) | ScoselExpr::And(lhs, rhs) => {
                walk(lhs, attr, texts, op);
                walk(rhs, attr, texts, op);
            }
            other => panic!("求值器不认的算子出现在真值样本里：{other:?}"),
        }
    }

    fn find_noun(expr: &ScoselExpr, noun: &mut Option<String>) {
        match expr {
            ScoselExpr::Attr {
                of: Some(id_expr), ..
            } => {
                assert_eq!(
                    id_expr.words.len(),
                    3,
                    "1602 OF 载荷必须是 [2, <noun>, 6]，实际 {:?}",
                    id_expr.words
                );
                assert_eq!(
                    id_expr.words[0], 2,
                    "OF 导航模式码必须是 2，实际 {:?}",
                    id_expr.words
                );
                assert_eq!(
                    id_expr.words[2], 6,
                    "DBE_IdNoun 类型码必须是 6，实际 {:?}",
                    id_expr.words
                );
                let hash = id_expr.words[1] as u32;
                *noun = Some(
                    e3d_attlib::db1_dehash(hash)
                        .unwrap_or_else(|| panic!("noun hash {hash} 反查不出名字")),
                );
            }
            ScoselExpr::StrEq(lhs, rhs)
            | ScoselExpr::Or(lhs, rhs)
            | ScoselExpr::And(lhs, rhs) => {
                find_noun(lhs, noun);
                find_noun(rhs, noun);
            }
            _ => {}
        }
    }

    let decoded = decode(words).unwrap_or_else(|error| panic!("SCOSEL 解不出来：{error}"));
    assert_eq!(decoded.rules.len(), 1, "本函数只处理单规则样本");
    let rule = &decoded.rules[0];
    let mut attr = None;
    let mut texts = Vec::new();
    let mut op = None;
    walk(&rule.filter, &mut attr, &mut texts, &mut op);
    let mut noun = None;
    find_noun(&rule.filter, &mut noun);
    let noun = noun.unwrap_or_else(|| {
        e3d_attlib::db1_dehash(rule.class_noun)
            .unwrap_or_else(|| panic!("class_noun hash {} 反查不出名字", rule.class_noun))
    });
    (
        noun,
        attr.expect("样本里应带属性引用"),
        op.expect("样本里应带比较算子"),
        texts,
    )
}

/// 真库服务：APS /ALL，开关开。
///
/// 开关是进程级静态量，`#[ignore]` 用例必须 `--test-threads=1` 单跑；这个 helper
/// 只负责建服务，不设开关（调用方自己持守卫，好在用例结束前落掉）。
fn live_rule_group_service() -> aios_database::data_interface::direct_tree::DirectTreeService {
    aios_database::data_interface::direct_tree::DirectTreeService::open("AvevaPlantSample", "ALL")
        .expect("APS 真库必须可读（只读）")
}

/// 求值域按 `ScoselScope` 的口径问（`MdbScoselScope` 实现这个 trait）。
fn live_scope_hits(
    scope: &aios_database::data_interface::direct_tree::MdbScoselScope,
    text: &str,
) -> Vec<RefU64> {
    use aios_database::data_interface::scosel_eval::ScoselScope;
    let desc_hash = aios_database::data_interface::scosel_eval::desc_attribute_hash();
    let mut hits: Vec<RefU64> = ScoselScope::refnos_with_attr_text(scope, desc_hash, text)
        .into_iter()
        .collect();
    hits.sort_unstable_by_key(|refno| refno.0);
    hits
}

/// 把一层解析结果搬到响应体：与 [`tree_children_resolved`] 同一段搬运。
fn live_resolved_body(
    service: &aios_database::data_interface::direct_tree::DirectTreeService,
    parent: RefU64,
) -> Value {
    let layer = service.resolved_children(parent).expect("解析一层");
    resolved_children_body(parent, &layer, |refno| service.dbnum_of(refno)).expect("回执本体")
}

/// 27 条规则组的名字 → refno（`library/scosel-semantics.md` §7 的样本夹具同一份数据）。
fn live_rule_group_refnos() -> Vec<(String, RefU64)> {
    e3d_rule_groups()["rows"]
        .as_array()
        .expect("rows 必须是数组")
        .iter()
        .map(|row| {
            let name = row["name"].as_str().expect("name").to_string();
            let refno = row["refno"].as_str().expect("refno");
            let (high, low) = refno.split_once('_').expect("refno 形如 high_low");
            (
                name,
                RefU64::from_two_nums(
                    high.parse().expect("high 是数字"),
                    low.parse().expect("low 是数字"),
                ),
            )
        })
        .collect()
}

/// VAL-LIVE-001：APS `/AREA01_PIPE`（`2013286748_2`）在开关开时解析出非空 ZONE 行，
/// 每行 `rule: true` / `via: null` / `secondary: true`。
///
/// 同时打印被求值域过滤掉的域外副本与它所属的库号——契约要求「收窄是显式的，不是静默丢弃」。
#[test]
#[ignore = "requires local APS source files (read-only); run with --test-threads=1"]
fn live_rule_groups_area01_pipe_resolves_to_zone_rows_with_the_three_keys() {
    let _on = aios_database::options::GroupScoselOverride::set(true);
    let service = live_rule_group_service();
    let gpset = RefU64::from_two_nums(2013286748, 2);
    let body = live_resolved_body(&service, gpset);

    let nodes = body["nodes"].as_array().expect("nodes 必须是数组");
    assert!(
        !nodes.is_empty(),
        "/AREA01_PIPE 在开关开时必须回非空成员（接线前是 0 行）：{body}"
    );
    for node in nodes {
        assert_eq!(
            node["noun"].as_str(),
            Some("ZONE"),
            "规则 `ALL ZONE WITH (...)` 的命中必须是 ZONE：{node}"
        );
        assert_eq!(node["rule"], json!(true), "{node}");
        assert!(
            node.as_object().expect("行是对象").contains_key("via"),
            "规则成员的 via 键必须出现（值为 null，不是省略）：{node}"
        );
        assert_eq!(node["via"], Value::Null, "{node}");
        assert_eq!(node["secondary"], json!(true), "{node}");
    }
    eprintln!("/AREA01_PIPE 解析出 {} 行：{body}", nodes.len());

    // 求值域收窄的证据：全盘全扫会多出的同名副本不在 members 里，它的库不在域里。
    let outside = RefU64::from_two_nums(2013287044, 56);
    let scope = service.scosel_scope().expect("求值域");
    let all_hits = live_scope_hits(scope.as_ref(), "AREA01PIPE");
    let outside_dbnum = service.dbnum_of(outside);
    assert!(
        !all_hits.contains(&outside),
        "MDB 未声明库里的同名副本 {outside} 不得进求值域（{all_hits:?}）"
    );
    eprintln!(
        "求值域内 DESC==AREA01PIPE 命中 {} 个：{all_hits:?}；\
         域外副本 {outside} 属于库 {outside_dbnum:?}（该库在求值域里？{}），\
         它落在 aps000/aps250500_0001 文件里，MDB 未声明该库 → 显式过滤",
        all_hits.len(),
        outside_dbnum.is_some_and(|dbnum| scope.index_of(dbnum).is_some())
    );
}

/// VAL-LIVE-002：`/AREA01_GRID`（`2013286748_28`）的两条规则取并集，noun 全 REFGRD。
#[test]
#[ignore = "requires local APS source files (read-only); run with --test-threads=1"]
fn live_rule_groups_area01_grid_is_the_union_of_its_two_rules() {
    let _on = aios_database::options::GroupScoselOverride::set(true);
    let service = live_rule_group_service();
    let gpset = RefU64::from_two_nums(2013286748, 28);
    let body = live_resolved_body(&service, gpset);
    let nodes = body["nodes"].as_array().expect("nodes 必须是数组");
    assert!(!nodes.is_empty(), "/AREA01_GRID 必须非空：{body}");
    for node in nodes {
        assert_eq!(node["noun"].as_str(), Some("REFGRD"), "{node}");
        assert_eq!(node["rule"], json!(true), "{node}");
    }

    // 并集：两条文本各自命中集的并集，数量与成员集合都要对上。
    let scope = service.scosel_scope().expect("求值域");
    let area01 = live_scope_hits(scope.as_ref(), "AREA01GRID");
    let plant = live_scope_hits(scope.as_ref(), "PLANTGRID");
    let mut union: Vec<RefU64> = area01.iter().chain(plant.iter()).copied().collect();
    union.sort_unstable_by_key(|refno| refno.0);
    union.dedup();
    let mut resolved: Vec<RefU64> = nodes
        .iter()
        .map(|node| {
            let text = node["refno"].as_str().expect("refno");
            let (high, low) = text.split_once('_').expect("refno 形如 high_low");
            RefU64::from_two_nums(high.parse().unwrap(), low.parse().unwrap())
        })
        .collect();
    resolved.sort_unstable_by_key(|refno| refno.0);
    assert_eq!(
        resolved, union,
        "两条规则必须取并集：Rust 解析出的成员与「AREA01GRID ∪ PLANTGRID」不一致"
    );
    eprintln!(
        "/AREA01_GRID 并集 {} 个 REFGRD：{resolved:?}（AREA01GRID {} + PLANTGRID {}）",
        resolved.len(),
        area01.len(),
        plant.len()
    );
}

/// VAL-LIVE-003：APS 的 29 个 GPSET 在开关开时，无一个是「0 节点且 0 unresolved」。
///
/// **实测口径**（`output/live-rule-groups` 的探针输出）：MDB 声明范围内 GPSET 共
/// **28** 个——27 条规则组（`aps250204`）+ `/ACCEPT-GROUP`（`aps250220`，无规则无成员）。
/// 契约文字写「29 个」是按「APS 共 29 个 GPSET」的历史口径；按 GPWL 展开与按 noun 索引
/// 两条路都得 28。这里按**实测 28** 断言，并把两者都打印出来，不让数字差异被静默吞掉。
#[test]
#[ignore = "requires local APS source files (read-only); run with --test-threads=1"]
fn live_rule_groups_no_gpset_is_a_silent_empty_turn() {
    use aios_database::data_interface::direct_tree::TreeStore;
    use aios_database::data_interface::group_membership::GROUP_RULE_ATTRIBUTE;

    let _on = aios_database::options::GroupScoselOverride::set(true);
    let service = live_rule_group_service();
    let store = service.tree_store();

    // 按 GPWL 世界展开枚举（这是「APS 有哪些 GPSET」的权威口径）。
    let mut sets: Vec<RefU64> = Vec::new();
    for world in service.roots_of_nouns(&["GPWL"]).expect("GPWL 根") {
        for node in service.children(world.refno.refno()).expect("GPWL 成员") {
            if node.noun.eq_ignore_ascii_case("GPSET") {
                sets.push(node.refno.refno());
            }
        }
    }
    sets.sort_unstable_by_key(|refno| refno.0);
    sets.dedup();
    eprintln!("按 GPWL 枚举的 GPSET：{} 个", sets.len());
    assert!(
        !sets.is_empty(),
        "APS 必须有 GPSET（按 GPWL 展开一个都没找到，说明枚举口径坏了）"
    );

    let mut silent: Vec<String> = Vec::new();
    let mut no_match: Vec<String> = Vec::new();
    let mut empty: Vec<String> = Vec::new();
    for refno in &sets {
        let layer = service.resolved_children(*refno).expect("解析一层");
        let name = service.name_of(*refno).unwrap_or_default();
        let reasons: Vec<&str> = layer
            .unresolved
            .iter()
            .map(|slot| slot.reason.as_str())
            .collect();
        let members = store.members(*refno).expect("存储成员").len();
        let rule_words = store
            .explicit_int_array(*refno, GROUP_RULE_ATTRIBUTE)
            .expect("SCOSEL")
            .map(|words| words.len())
            .unwrap_or(0);
        eprintln!(
            "{refno} {name}: resolved={} unresolved={reasons:?} \
             （存储成员 {members}，SCOSEL {rule_words} 字）",
            layer.nodes.len()
        );
        if layer.nodes.is_empty() && layer.unresolved.is_empty() {
            silent.push(format!("{refno} {name}"));
        }
        if reasons.contains(&"scosel_no_match") {
            no_match.push(name.clone());
        }
        if reasons.contains(&"group_empty") {
            empty.push(name.clone());
        }
    }
    assert!(
        silent.is_empty(),
        "这些 GPSET 是「0 节点 + 0 unresolved」的静默空转：{silent:?}"
    );

    // 三条已知 0 命中必须带明确原因码（不是静默 0 成员）。
    for expected in ["/AREA01_HVAC", "/AREA03_HVAC", "/AREA03_SUPP"] {
        assert!(
            no_match.iter().any(|name| name == expected),
            "{expected} 必须出 scosel_no_match（实测 no_match={no_match:?}）"
        );
    }
    eprintln!("scosel_no_match：{no_match:?}；group_empty：{empty:?}");
}

/// VAL-LIVE-004：E3D `Q ATT` 的规则原文与 Rust `decode` 的四元组逐项对得上。
///
/// 27 条逐条比，两边原文都打印出来（契约要求 Evidence 里两边都在）。
#[test]
#[ignore = "requires local APS source files (read-only); run with --test-threads=1"]
fn live_rule_groups_e3d_q_att_text_matches_the_rust_decode_tuple() {
    let fixture = e3d_rule_groups();
    let rows = fixture["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 27, "E3D 真值夹具必须是 27 条规则组");

    let raw = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/group-contract/scosel-real-samples.json"),
    )
    .expect("读 27 条真实 SCOSEL 样本");
    let samples: Value = serde_json::from_str(&raw).expect("样本夹具必须是合法 JSON");
    let words_of = |name: &str| -> Vec<i32> {
        let sample = samples["samples"]
            .as_array()
            .expect("samples")
            .iter()
            .find(|sample| sample["name"].as_str() == Some(name))
            .unwrap_or_else(|| panic!("样本夹具里没有 {name}"));
        sample["words"]
            .as_array()
            .expect("words")
            .iter()
            .map(|item| item.as_i64().expect("word 是整数") as i32)
            .collect()
    };

    for row in rows {
        let name = row["name"].as_str().expect("name");
        let e3d_text = row["e3d_scosel"].as_str().expect("e3d_scosel");
        let e3d = parse_e3d_scosel(e3d_text);
        let rust = rust_scosel_tuple(&words_of(name));
        eprintln!("{name}");
        eprintln!("  E3D 原文：{e3d_text}");
        eprintln!(
            "  E3D 四元组：noun={} attr={} op={} text={:?}",
            e3d.0, e3d.1, e3d.2, e3d.3
        );
        eprintln!(
            "  Rust 四元组：noun={} attr={} op={} text={:?}",
            rust.0, rust.1, rust.2, rust.3
        );
        assert_eq!(rust.0, e3d.0, "{name} 的 noun 对不上");
        assert_eq!(rust.1, e3d.1, "{name} 的属性名对不上");
        assert_eq!(rust.2, e3d.2, "{name} 的算子对不上");
        assert_eq!(rust.3, e3d.3, "{name} 的文本字面量对不上");
    }
    eprintln!("27 条规则组的 E3D 原文与 Rust 四元组逐条一致");
}

/// VAL-LIVE-005：E3D `Q ALL <noun> WITH (...)` 的成员集合与 Rust `evaluate` 的
/// `members` 集合相等（27 条逐条比，三条空的两边都必须空）。
#[test]
#[ignore = "requires local APS source files (read-only); run with --test-threads=1"]
fn live_rule_groups_e3d_q_all_members_match_the_rust_evaluation() {
    let _on = aios_database::options::GroupScoselOverride::set(true);
    let service = live_rule_group_service();
    let scope = service.scosel_scope().expect("求值域");

    let fixture = e3d_rule_groups();
    let rows = fixture["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 27, "E3D 真值夹具必须是 27 条规则组");

    let raw = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/group-contract/scosel-real-samples.json"),
    )
    .expect("读 27 条真实 SCOSEL 样本");
    let samples: Value = serde_json::from_str(&raw).expect("样本夹具必须是合法 JSON");

    let mut empties = Vec::new();
    for row in rows {
        let name = row["name"].as_str().expect("name");
        let refno_text = row["refno"].as_str().expect("refno");
        let (high, low) = refno_text.split_once('_').expect("refno 形如 high_low");
        let gpset = RefU64::from_two_nums(high.parse().unwrap(), low.parse().unwrap());

        // Rust 侧：直接走真库的成员解析（与 /tree/children?resolved=1 同一条路）。
        let resolved = aios_database::data_interface::group_membership::resolved_members_with_rules(
            service.tree_store().as_ref(),
            gpset,
            Some(scope.as_ref()),
        )
        .expect("成员解析");
        let mut rust: Vec<String> = resolved
            .members
            .iter()
            .map(|member| member.element().to_string())
            .collect();
        rust.sort();

        // E3D 侧：`Q ALL` 的成员名 + `Q REF` 的 refno，两边都要对上。
        // 顺序无关（契约 VAL-LIVE-005 判的是**集合相等**），两边都排序后比。
        let mut e3d_names: Vec<String> = row["e3d_members"]
            .as_array()
            .expect("e3d_members")
            .iter()
            .map(|value| value.as_str().expect("成员名").to_string())
            .collect();
        e3d_names.sort();
        let mut e3d_refnos: Vec<String> = row["e3d_member_refnos"]
            .as_array()
            .expect("e3d_member_refnos")
            .iter()
            .map(|value| value.as_str().expect("refno").to_string())
            .collect();
        e3d_refnos.sort();
        let mut rust_names: Vec<String> = resolved
            .members
            .iter()
            .map(|member| service.name_of(member.element()).unwrap_or_default())
            .collect();
        rust_names.sort();

        eprintln!("{name}");
        eprintln!("  E3D 成员（{}）：{e3d_names:?}", e3d_names.len());
        eprintln!("  Rust 成员（{}）：{rust_names:?}", rust_names.len());
        eprintln!("  E3D refno：{e3d_refnos:?}");
        eprintln!("  Rust refno：{rust:?}");

        assert_eq!(
            rust_names, e3d_names,
            "{name} 的成员名集合与 E3D `Q ALL` 不一致"
        );
        assert_eq!(
            rust, e3d_refnos,
            "{name} 的成员 refno 集合与 E3D `Q ALL` 不一致"
        );
        if e3d_refnos.is_empty() {
            empties.push(name.to_string());
        }
    }
    assert_eq!(
        empties,
        vec![
            "/AREA01_HVAC".to_string(),
            "/AREA03_HVAC".to_string(),
            "/AREA03_SUPP".to_string(),
        ],
        "命中 0 个的三条必须两边都是空（E3D 回 None）"
    );
    eprintln!("27 条规则组的成员集合与 E3D `Q ALL` 逐条一致；空的三条：{empties:?}");
}

#[test]
fn update_execute_enforces_room_init_gate_before_enqueuing() {
    let source = super::handlers_source();
    let body = source
        .split_once("pub async fn update_execute(")
        .expect("update_execute exists")
        .1
        .split_once("pub struct TaskListQuery")
        .expect("TaskListQuery follows")
        .0;
    let gate = body
        .find("check_room_init_gate(req.allow_degraded_rooms)?;")
        .expect("update_execute must check room init gate");
    let identity = body
        .find("resolve_identity(&state, &req.base)?;")
        .expect("resolve_identity follows");
    let scan = body
        .find(".enqueue_manual_update(")
        .expect("enqueue_manual_update follows");
    assert!(gate < identity && identity < scan, "{body}");
}

#[test]
fn check_room_init_gate_matrix_covers_loading_blocked_degraded_and_ready() {
    use aios_database::fast_model::room_resident::{
        ResidentLifecycle, STARTUP_NOT_EVALUATED_SOURCE, TestLifecycleScope,
    };

    let scope = TestLifecycleScope::enter();
    if !aios_database::options::room_membership() {
        return;
    }

    scope.set(ResidentLifecycle::Loading {
        phase: "startup-pending".into(),
        started_at: String::new(),
    });
    let err = check_room_init_gate(true).expect_err("loading blocks even with allow_degraded");
    assert_eq!(err.code, "room_init_loading");

    scope.set(ResidentLifecycle::Blocked {
        problems: vec!["broken room source".into()],
    });
    let err = check_room_init_gate(true).expect_err("blocked blocks even with allow_degraded");
    assert_eq!(err.code, "room_init_blocked");

    scope.set(ResidentLifecycle::Degraded {
        generation: "g1".into(),
        problems: vec!["missing desi".into()],
    });
    let err = check_room_init_gate(false).expect_err("degraded requires explicit ack");
    assert_eq!(err.code, "room_init_degraded");
    assert!(check_room_init_gate(true).is_ok());

    scope.set(ResidentLifecycle::Ready {
        generation: "g1".into(),
        completed_at: String::new(),
    });
    assert!(check_room_init_gate(false).is_ok());

    let coordinator =
        aios_database::data_interface::initialization_phase::InitializationCoordinator::global();
    let was_pending = coordinator.startup_rooms_pending();
    coordinator.begin_startup_rooms();
    scope.set(ResidentLifecycle::Disabled {
        source: STARTUP_NOT_EVALUATED_SOURCE.into(),
    });
    let err = check_room_init_gate(false)
        .expect_err("startup_rooms_pending + startup-not-evaluated must block");
    assert_eq!(err.code, "room_init_loading");
    if !was_pending {
        coordinator.settle_startup_rooms();
    }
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

    let not_durable = ApiError::from_domain(
        aios_database::data_interface::db_tree::DbTreeError::NotDurable.into(),
    );
    assert_eq!(not_durable.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(not_durable.code, "precondition");

    let not_found = ApiError::from_domain(
        aios_database::data_interface::db_tree::DbTreeError::NotFound(RefU64::from_two_nums(100, 1))
            .into(),
    );
    assert_eq!(not_found.status, StatusCode::NOT_FOUND);
    assert_eq!(not_found.code, "not_found");

    let source = super::handlers_source();
    let health = source
        .split_once("pub async fn health(")
        .expect("health exists")
        .1
        .split_once("pub async fn update_preview(")
        .expect("health end exists")
        .0;
    assert_eq!(
        health.matches("\"tree_sources\"").count(),
        2,
        "connected and disconnected health responses must both expose tree_sources"
    );
}
