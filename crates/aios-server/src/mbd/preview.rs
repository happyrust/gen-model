use super::{
    ApiError, AppState, Json, Path, State, object_error_to_api_error, parse_refno, service,
};
use aios_database::mbd::{
    SubjectKind, classify, object::layout_with_options, preview::PreviewOptions,
};
use plant_mbd::{AnnotationType, LayoutParams, MbdV2PipeData, MbdV2SourceVersion};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewRequest {
    source_version: MbdV2SourceVersion,
    #[serde(default)]
    params: serde_json::Map<String, serde_json::Value>,
    base_point_design_m: Option<[f64; 3]>,
    #[serde(default)]
    wall_refnos: Vec<String>,
    floor_refno: Option<String>,
}

fn options(
    input: &PreviewRequest,
    kind: SubjectKind,
    ty: AnnotationType,
) -> Result<PreviewOptions, ApiError> {
    let defaults = serde_json::to_value(LayoutParams::defaults_for(ty))
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    for (key, value) in &input.params {
        if key == "rack_zone_keyword"
            || (matches!(
                ty,
                AnnotationType::Em9InstSupp | AnnotationType::Em9PipeSupp
            ) && key == "plus_text_ratio")
            || defaults[key].is_null()
            || value.is_null()
            || (ty == AnnotationType::Arch
                && matches!(key.as_str(), "opening_pos" | "wall_thick_after_name"))
        {
            return Err(ApiError::bad_request(format!("当前标注不支持参数 {key}")));
        }
        if let Some(n) = value.as_f64() {
            let valid = match key.as_str() {
                "look_angle" => (0.0..=180.0).contains(&n),
                "text_offset_mm" => (0.0..=100000.0).contains(&n),
                "min_cheight_ratio" => {
                    (n > 0.0
                        || (n == 0.0 && matches!(ty, AnnotationType::Civil | AnnotationType::Arch)))
                        && n <= 1.0
                }
                "cheight_ratio" | "plus_text_ratio" => n > 0.0 && n <= 10.0,
                _ => n > 0.0 && n <= 10000.0,
            };
            if !valid {
                return Err(ApiError::bad_request(format!("{key} 超出范围")));
            }
        }
    }
    let params = serde_json::from_value(serde_json::Value::Object(input.params.clone()))
        .map_err(|e| ApiError::bad_request(format!("标注参数有误 {e}")))?;
    let parse = |s: &String| {
        parse_refno(s).map_err(|_| ApiError::bad_request(format!("无效的墙板编号 {s}")))
    };
    if input.wall_refnos.len() > 2 {
        return Err(ApiError::bad_request("最多选择两面定位墙"));
    }
    let o = PreviewOptions {
        params,
        base_point_design_m: input.base_point_design_m,
        walls: input
            .wall_refnos
            .iter()
            .map(parse)
            .collect::<Result<Vec<_>, _>>()?,
        floor: input.floor_refno.as_ref().map(parse).transpose()?,
    };
    if kind != SubjectKind::Equipment && o.manual() {
        return Err(ApiError::bad_request("仅设备支持指定定位点、墙体和楼板"));
    }
    if o.walls.len() == 2 && o.walls[0] == o.walls[1] {
        return Err(ApiError::precondition("定位墙不能重复"));
    }
    Ok(o)
}

fn same_version(a: &MbdV2SourceVersion, b: &MbdV2SourceVersion) -> bool {
    let sorted = |v: &MbdV2SourceVersion| {
        let mut deps = v.databases.clone();
        deps.sort_by_key(|d| d.dbnum);
        deps
    };
    a.dbnum == b.dbnum && a.sesno == b.sesno && sorted(a) == sorted(b)
}

/// 只读预览。用同一个钉住的 MDB 视图判型、取数和重算，拒绝旧会话。
pub async fn mbd_v2_preview(
    State(_): State<AppState>,
    Path(raw): Path<String>,
    Json(input): Json<PreviewRequest>,
) -> Result<Json<MbdV2PipeData>, ApiError> {
    let r = parse_refno(&raw).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let set = service()
        .await?
        .build_set(r.dbno(), None)
        .map_err(ApiError::from_domain)?;
    respond_preview(set, r, raw, input).await
}

pub async fn respond_preview(
    set: std::sync::Arc<e3d_io::db_element::DbSet>,
    r: e3d_io::refno::RefNo,
    raw: String,
    input: PreviewRequest,
) -> Result<Json<MbdV2PipeData>, ApiError> {
    tokio::task::spawn_blocking(move || {
        let c = classify(&set, r).map_err(object_error_to_api_error)?;
        let o = options(&input, c.kind, c.annotation_type)?;
        let data =
            layout_with_options(&set, &c, &raw, Some(&o)).map_err(object_error_to_api_error)?;
        if !data
            .meta
            .source_version
            .as_ref()
            .is_some_and(|v| same_version(v, &input.source_version))
        {
            return Err(ApiError::conflict(
                "标注引用的模型版本已变化，请重新加载后调整",
            ));
        }
        Ok(Json(data))
    })
    .await
    .map_err(|e| ApiError::from_domain(anyhow::anyhow!("MBD preview: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn request() -> PreviewRequest {
        serde_json::from_value(json!({"source_version":{"dbnum":1,"sesno":2,
            "databases":[{"dbnum":1,"sesno":2,"db_type":"DESI"},{"dbnum":2,"sesno":4,"db_type":"CATA"}]}})).unwrap()
    }
    #[test]
    fn changed_catalogue_is_a_conflict_but_order_does_not_matter() {
        let a = request().source_version;
        let mut b = a.clone();
        b.databases.reverse();
        assert!(same_version(&a, &b));
        b.databases[0].sesno += 1;
        assert!(!same_version(&a, &b));
    }
    #[test]
    fn validate_before_layout() {
        let mut r = request();
        r.params.insert("dim_cheight".into(), json!(80));
        assert!(options(&r, SubjectKind::Equipment, AnnotationType::Em4Equi).is_ok());
        r.params.insert("dim_cheight".into(), json!(-1));
        assert!(options(&r, SubjectKind::Equipment, AnnotationType::Em4Equi).is_err());
        r.params.clear();
        r.base_point_design_m = Some([0.; 3]);
        assert!(options(&r, SubjectKind::Support, AnnotationType::Em4Supp).is_err());
    }
    #[test]
    fn rejects_unknown_values_and_duplicate_walls() {
        let mut input = request();
        input.params.insert("unknown_field".into(), json!(true));
        assert!(options(&input, SubjectKind::Equipment, AnnotationType::Em4Equi).is_err());
        input.params.clear();
        input.wall_refnos = vec!["17496_105793".into(), "17496/105793".into()];
        assert_eq!(
            options(&input, SubjectKind::Equipment, AnnotationType::Em4Equi)
                .err()
                .unwrap()
                .status
                .as_u16(),
            422
        );
        input.wall_refnos.clear();
        input.params.insert("opening_pos".into(), json!(true));
        assert!(options(&input, SubjectKind::Civil, AnnotationType::Civil).is_ok());
        assert!(options(&input, SubjectKind::Civil, AnnotationType::Arch).is_err());
        input.params.clear();
        input.params.insert("look_dir".into(), json!("INVALID"));
        assert!(options(&input, SubjectKind::Civil, AnnotationType::Civil).is_err());
    }
}
