//! 从同一只读 DbSet 导出 AMS 子树 PlantMesh 和标注包，供浏览器离线验收。
#[path = "common/mbd_db.rs"]
mod mbd_db;
use aios_database::{
    mbd::{MbdTypeRules, classify_with, layout_classified, wire_refno},
    model::{
        mesh_store::{baked_mesh_id, ensure_mesh_file, verify_content_addressed_mesh},
        service::parse_refno,
    },
};
use serde_json::json;
use std::{collections::BTreeSet, fs, path::PathBuf};

#[test]
#[ignore = "需要 AMS 设计库、目录库、模板和独立输出目录"]
fn export_mesh_views() -> anyhow::Result<()> {
    let dir = PathBuf::from(std::env::var_os("MBD_GEOMETRY_DIR").expect("MBD_GEOMETRY_DIR"));
    let refs = std::env::var("MBD_GEOMETRY_REFS")?;
    anyhow::ensure!(!refs.trim().is_empty(), "未指定任何主体");
    let set = mbd_db::open_with_uda(&[
        "ams7997_0001",
        "ams7998_0001",
        "ams7999_0001",
        "ams8000_0001",
        "ams1112_0001",
    ])
    .expect("五座设计库必须可用");
    let rules = MbdTypeRules::defaults();
    let meshes = dir.join("meshes");
    fs::create_dir(&dir)?;
    fs::create_dir(&meshes)?;
    // 世界坐标毫米网格，实例使用恒等变换，Web 只执行一次毫米到米转换。
    let mut verified = BTreeSet::new();
    let mut empty = Vec::new();
    for raw in refs.split(',') {
        let input = parse_refno(raw)?;
        let c = classify_with(&set, input, &rules)?;
        let id = c.subject_wire_refno();
        anyhow::ensure!(id == raw, "请使用归属主体编号 {id}");
        let data = layout_classified(&set, &c, raw)?;
        let version = data.meta.source_version.as_ref().expect("标注包缺版本");
        anyhow::ensure!(
            version.dbnum == c.subject_refno.dbno()
                && set.pinned_sesno(version.dbnum) == Some(version.sesno),
            "标注版本与设计库不一致 {id}"
        );
        let mut roots = vec![c.subject_refno];
        if c.subject_noun == "STRU" {
            if let Some(parts) = aios_database::mbd::support_parts(&set.element(c.subject_refno))? {
                if let Some(rest) = parts.rest {
                    if !roots.contains(&rest.refno()) {
                        roots.push(rest.refno());
                    }
                }
            }
        }

        let mut items = Vec::new();
        let mut faces = 0usize;
        let mut details = Vec::new();
        for root in roots {
            let generated = e3d_model::generate_subtree(set.element(root))?;
            let total = generated.elements.len();
            let before = items.len();
            for element in generated.elements {
                let mesh =
                    aios_mesh_tessellate::manifold_csg::manifold_to_plant_mesh(&element.solid);
                if mesh.indices.is_empty() {
                    continue;
                }
                anyhow::ensure!(
                    mesh.indices.len() % 3 == 0
                        && mesh
                            .indices
                            .iter()
                            .all(|&i| (i as usize) < mesh.vertices.len()),
                    "非法网格索引 {id}"
                );
                let key = baked_mesh_id(&mesh);
                if verified.insert(key.clone()) {
                    let path = meshes.join(format!("{key}.mesh"));
                    ensure_mesh_file(&path, &mesh)?;
                    verify_content_addressed_mesh(&path, &key)?;
                }
                faces += mesh.indices.len() / 3;
                let mut lo = glam::Vec3::splat(f32::INFINITY);
                let mut hi = glam::Vec3::splat(f32::NEG_INFINITY);
                for v in &mesh.vertices {
                    let point = glam::Vec3::from_array(v.to_array());
                    anyhow::ensure!(point.is_finite(), "非有限顶点");
                    lo = lo.min(point);
                    hi = hi.max(point);
                }
                let node = wire_refno(element.refno);
                let noun = &element.noun;
                let identity = json!({"translation":[0,0,0],"rotation":[0,0,0,1],"scale":[1,1,1]});
                let tube = match &element.geometry_id {
                    e3d_model::GeometryId::ImpliedTube {
                        from_refno,
                        to_refno,
                        route_ordinal,
                        ..
                    } => Some(json!({
                        "from":from_refno.trim_start_matches('=').replace('/',"_"),
                        "to":to_refno.trim_start_matches('=').replace('/',"_"),
                        "ordinal":route_ordinal
                    })),
                    _ => None,
                };
                let mut item = json!({
                    "refno":node,"owner":wire_refno(root),"generic":noun,
                    "old_refno":null,"pts":null,"date":null,"has_neg":false,
                    "world_trans":identity,"world_aabb":{"mins":lo.to_array(),"maxs":hi.to_array()},
                    "insts":[{"geo_hash":key,"transform":identity,"is_tubi":tube.is_some(),"is_invalid_tubi":element.is_invalid_tubi}]
                });
                if let Some(tube) = tube {
                    item["tube"] = tube;
                }
                items.push(item);
            }
            details.push(json!({"root":wire_refno(root),"elements":total,"instances":items.len()-before,"line_groups":generated.marks.len()}));
        }
        println!(
            "{id} {} objects={} triangles={faces} sesno={} roots={details:?}",
            c.annotation_type.wire_name(),
            items.len(),
            version.sesno
        );
        if items.is_empty() || faces == 0 {
            empty.push(id.clone());
        }
        let path = dir.join(&id);
        fs::create_dir(&path)?;
        fs::write(path.join("mbd.json"), serde_json::to_vec(&data)?)?;
        fs::write(
            path.join("records.json"),
            serde_json::to_vec(
                &json!({"source":"model-memory","items":items,"total":items.len(),"generation_root":id.replace('_',"/"),"truncated":false,"next_cursor":null}),
            )?,
        )?;
        fs::write(
            path.join("evidence.json"),
            serde_json::to_vec_pretty(
                &json!({"subject":id,"version":version,"kind":c.annotation_type.wire_name(),"instances":items.len(),"triangles":faces,"roots":details}),
            )?,
        )?;
    }
    anyhow::ensure!(empty.is_empty(), "以下主体无三角网格 {empty:?}");
    Ok(())
}
