//! Run explicitly with MBD_AMS_ROOT and AIOS_E3D_TEMPLATE_DIR. A missing database is a failure.
#[path = "../../../tests/common/mbd_db.rs"]
mod mbd_db;

use aios_database::mbd::layout_object_refno;
use aios_server::mbd::{PreviewRequest, respond_preview};
use e3d_io::refno::RefNo;
use serde_json::json;

#[tokio::test]
#[ignore = "requires the isolated AMS design, dictionary and catalogue set"]
async fn preview_ams_equipment_changes_only_the_requested_result() {
    let set = mbd_db::open_with_uda(&[
        "ams7999_0001",
        "ams7997_0001",
        "ams8000_0001",
        "ams1112_0001",
    ])
    .expect("请提供 AMS 和 E3D 完整模板，缺库不能判定通过");
    for (word, index) in [(24383, 76416), (24381, 156667)] {
        let r = RefNo::new(word, index);
        let id = format!("{word}_{index}");
        let original = layout_object_refno(&set, r, &id).unwrap();
        let version = original.meta.source_version.clone().unwrap();
        let view = aios_database::mbd::query_equipment(&set, r).unwrap();
        let base = view.elconn_pos.or(view.origin).unwrap();
        let mut xyz = base.map(|x| x / 1000.);
        xyz[0] += 0.01;
        let req: PreviewRequest = serde_json::from_value(json!({
            "source_version":version, "base_point_design_m": xyz, "params":{"dim_cheight":75}
        }))
        .unwrap();
        let next = respond_preview(set.clone(), r, id.clone(), req)
            .await
            .unwrap()
            .0;
        assert_eq!(original.subject, next.subject);
        assert_eq!(next.meta.source_version, Some(version.clone()));
        let coordinates = |data: &plant_mbd::MbdV2PipeData| -> String {
            let value = serde_json::to_value(data).unwrap();
            value["primitives"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["function"] == "设备坐标")
                .unwrap()["text"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_ne!(coordinates(&original), coordinates(&next));
        if word == 24383 {
            let wall = "17496_105793";
            let req =
                serde_json::from_value(json!({"source_version":version,"wall_refnos":[wall]}))
                    .unwrap();
            let one = respond_preview(set.clone(), r, id.clone(), req)
                .await
                .unwrap()
                .0;
            let encoded = serde_json::to_value(&one).unwrap();
            let dims: Vec<_> = encoded["primitives"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|p| p["kind"] == "linear_dim")
                .collect();
            assert_eq!(dims.len(), 1);
            assert_eq!(dims[0]["object_refno"], id);
            assert_eq!(dims[0]["text"], "5069");
            let wall_labels = encoded["primitives"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|p| p["function"] == "定位墙体")
                .collect::<Vec<_>>();
            assert_eq!(wall_labels.len(), 1);
            assert_eq!(wall_labels[0]["object_refno"], wall);
            let req = serde_json::from_value(json!({"source_version":version,
                "wall_refnos":[wall, "17496_105791"], "floor_refno":"24381_38695",
                "base_point_design_m":[1.07,-13.669,0.92455]
            }))
            .unwrap();
            let adjusted = respond_preview(set.clone(), r, id.clone(), req)
                .await
                .unwrap()
                .0;
            let points = serde_json::to_value(&adjusted).unwrap();
            let readings: Vec<_> = points["primitives"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|p| p["kind"] == "linear_dim")
                .map(|p| p["text"].as_str().unwrap())
                .collect();
            assert_eq!(readings.len(), 2);
            assert_eq!(readings[0], "5069");
            assert_eq!(readings[1], "730");
            assert!(
                points["primitives"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|p| p["function"] == "定位楼板" && p["object_refno"] == "24381_38695")
            );
            if let Some(path) = std::env::var_os("MBD_PREVIEW_EVIDENCE_DIR") {
                let folder = std::path::PathBuf::from(path);
                std::fs::create_dir_all(&folder).unwrap();
                for (name, data) in [("auto", &original), ("manual", &adjusted)] {
                    let out =
                        std::fs::File::create_new(folder.join(format!("{name}.json"))).unwrap();
                    serde_json::to_writer_pretty(out, data).unwrap();
                }
            }
            let req =
                serde_json::from_value(json!({"source_version":version,"wall_refnos":[wall,wall]}))
                    .unwrap();
            assert_eq!(
                respond_preview(set.clone(), r, id.clone(), req)
                    .await
                    .unwrap_err()
                    .status
                    .as_u16(),
                422
            );
        }
        let mut stale = version.clone();
        stale.sesno += 1;
        let req = serde_json::from_value(json!({"source_version":stale})).unwrap();
        let rejected = respond_preview(set.clone(), r, id.clone(), req)
            .await
            .unwrap_err();
        assert_eq!(
            axum::response::IntoResponse::into_response(rejected)
                .status()
                .as_u16(),
            409
        );
        let again = layout_object_refno(&set, r, &id).unwrap();
        assert_eq!(original.primitives, again.primitives);
    }
}

#[tokio::test]
#[ignore = "requires the isolated AMS design, dictionary and catalogue set"]
async fn ams_eight_types_keep_identity_and_source_on_default_preview() {
    let set = mbd_db::open_with_uda(&[
        "ams7999_0001",
        "ams7997_0001",
        "ams8000_0001",
        "ams1112_0001",
    ])
    .expect("请提供 AMS 和 E3D 完整模板");
    for (word, index, expected) in [
        (24383, 76416, "em4_equi"),
        (24381, 156667, "em9_equi"),
        (24383, 69033, "em4_supp"),
        (24381, 177936, "em9_pipe_supp"),
        (17496, 106424, "civil"),
        (24381, 38614, "arch"),
        (24383, 76191, "em4_pipe"),
        (24381, 177376, "em9_pipe"),
    ] {
        let r = RefNo::new(word, index);
        let id = format!("{word}_{index}");
        let data = layout_object_refno(&set, r, &id).unwrap();
        assert_eq!(data.annotation_type.unwrap().wire_name(), expected);
        assert!(!data.primitives.is_empty(), "{id}");
        let req =
            serde_json::from_value(json!({"source_version":data.meta.source_version})).unwrap();
        let result = respond_preview(set.clone(), r, id.clone(), req)
            .await
            .unwrap()
            .0;
        assert_eq!(result.subject, data.subject);
        assert_eq!(result.meta.source_version, data.meta.source_version);
        assert_eq!(result.primitives, data.primitives, "{id}");
        println!("{} {} {} primitives", id, expected, data.primitives.len());
    }
}
