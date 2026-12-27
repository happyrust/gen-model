use super::*;
#[cfg(feature = "rvm_verify")]
use aios_rvm_check::baseline::{
    self, RvmMember, RvmSnapshot,
    mesh_compare::{merge_trimeshes, rvm_world_meshes_by_name},
};
#[cfg(feature = "rvm_verify")]
use parry3d::shape::TriMesh;
use tty::Truth;

#[cfg(feature = "rvm_verify")]
fn world_mesh(dir: &Path, records: &[&Instance]) -> Option<TriMesh> {
    use crate::model::mesh_store::{is_valid_mesh_key, verify_content_addressed_mesh};
    use aios_core::shape::pdms_shape::PlantMesh;
    let mut meshes = vec![];
    for i in records {
        if i.meshes.is_empty() {
            return None;
        }
        for (key, cols) in &i.meshes {
            if !is_valid_mesh_key(key) || !cols.iter().all(|n| n.is_finite()) {
                return None;
            }
            let path = dir.join(format!("{key}.mesh"));
            verify_content_addressed_mesh(&path, key).ok()?;
            // Do not use pending_mesh or the model memory store for first-pass reads.
            let mesh = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                PlantMesh::des_mesh_file(&path)
            }))
            .ok()?
            .ok()?;
            meshes.push(crate::room::predicate::element_tri_mesh(
                &mesh,
                glam::Mat4::from_cols_array(cols),
            )?);
        }
    }
    merge_trimeshes(&meshes)
}
#[cfg(feature = "rvm_verify")]
fn bounds(rows: &[&Instance]) -> Option<[f64; 6]> {
    let mut merged = rows.first()?.bounds;
    for row in rows {
        for i in 0..3 {
            if !row.bounds[i].is_finite()
                || !row.bounds[i + 3].is_finite()
                || row.bounds[i] > row.bounds[i + 3]
            {
                return None;
            }
            merged[i] = merged[i].min(row.bounds[i]);
            merged[i + 3] = merged[i + 3].max(row.bounds[i + 3]);
        }
    }
    Some(merged)
}

#[cfg(feature = "rvm_verify")]
fn match_ordinal(ev: &Evidence, member: &RvmMember, parent: &str) -> Option<String> {
    let noun = member.noun.as_deref()?;
    let ordinal = member.ordinal?.checked_sub(1)?;
    let owner = ev.elements.get(parent)?;
    let r = owner
        .members
        .iter()
        .filter(|id| {
            ev.elements
                .get(*id)
                .is_some_and(|e| e.noun == noun && !e.deleted)
        })
        .nth(ordinal)?;
    let child = ev.elements.get(r)?;
    (child.owner.as_deref() == Some(parent) && child.name.eq_ignore_ascii_case(&member.name))
        .then(|| r.clone())
}

#[cfg(feature = "rvm_verify")]
fn compare_member(
    report: &mut Report,
    policy: &Policy,
    id: &str,
    member: &RvmMember,
    rows: &[&Instance],
    rvm_mesh: Option<&TriMesh>,
    mesh_dir: &Path,
    tube: bool,
) {
    let cat = "geometry";
    let prefix = if tube {
        format!("FTUB.{}.", member.ordinal.unwrap_or_default())
    } else {
        String::new()
    };
    let label = |field: &str| format!("{prefix}{field}");
    if rows.is_empty() {
        report.check(
            id,
            cat,
            &label("exists"),
            json!(true),
            json!(false),
            false,
            "落库缺少几何",
        );
        return;
    }
    report.check(
        id,
        cat,
        &label("exists"),
        json!(true),
        json!(true),
        true,
        "",
    );
    if !tube && rows.len() > 1 {
        report.gap(
            id,
            cat,
            "identity",
            "同一对象对应多条几何记录，无法唯一核对世界变换",
        );
    }
    if !tube && rows.len() == 1 {
        let pos = member.translation_mm.map(f64::from);
        let actual = rows[0].translation;
        let ok = pos
            .iter()
            .zip(actual)
            .all(|(a, b)| (a - b).abs() <= policy.position_mm);
        report.check(
            id,
            cat,
            "translation_mm",
            json!(pos),
            json!(actual),
            ok,
            "世界位置不一致",
        );
    }
    if let (Some(expected), Some(actual)) = (member.aabb_world_mm, bounds(rows)) {
        let ok = expected
            .iter()
            .zip(actual)
            .all(|(a, b)| (a - b).abs() <= policy.position_mm);
        report.check(
            id,
            cat,
            &label("aabb_mm"),
            json!(expected),
            json!(actual),
            ok,
            "世界包围盒不一致",
        );
    } else {
        report.gap(id, cat, &label("aabb_mm"), "无有效世界包围盒");
    }
    let Some(d) = rvm_mesh.and_then(|mesh| {
        aios_rvm_check::surface_distance::two_sided_surface_distance(
            mesh,
            &world_mesh(mesh_dir, rows)?,
            4000,
        )
    }) else {
        report.gap(
            id,
            cat,
            &label("surface_mm"),
            "网格丢失、损坏、重名或无有效表面",
        );
        return;
    };
    let p95 = f64::from(d.p95);
    let max = f64::from(d.hausdorff);
    if !p95.is_finite() || !max.is_finite() {
        report.gap(id, cat, &label("surface_mm"), "表面距离无效");
        return;
    }
    report.check(
        id,
        cat,
        &label("surface_mm"),
        json!({"p95":policy.surface_p95_mm,"max":policy.surface_max_mm}),
        json!({"p95":p95,"max":max,"samples":d.samples}),
        p95 <= policy.surface_p95_mm && max <= policy.surface_max_mm,
        "双向表面距离超差",
    );
}

#[cfg(feature = "rvm_verify")]
fn implicit_tube(ev: &Evidence, m: &RvmMember, parent: &str) -> bool {
    // A real FTUB has its own RefNo and inst_relate row. Only a tube
    // without an element identity can represent a BRAN's tubi_relate row.
    if m.refno.is_some() || !matches!(m.noun.as_deref(), Some("FTUB" | "FTUBE" | "TUBI" | "TUBE")) {
        return false;
    }
    !ev.elements.get(parent).is_some_and(|owner| {
        owner.members.iter().any(|id| {
            ev.elements.get(id).is_some_and(|e| {
                !e.deleted
                    && (e.name.eq_ignore_ascii_case(&m.name)
                        || Some(e.noun.as_str()) == m.noun.as_deref())
            })
        })
    })
}

#[cfg(feature = "rvm_verify")]
fn compare_tubes(
    ev: &Evidence,
    policy: &Policy,
    owner: &str,
    members: &[&RvmMember],
    rows: &[&Instance],
    meshes: &std::collections::HashMap<String, TriMesh>,
    mesh_dir: &Path,
    report: &mut Report,
) {
    let cat = "geometry";
    let Some(branch) = ev
        .elements
        .get(owner)
        .filter(|e| e.noun == "BRAN" && !e.deleted)
    else {
        return report.gap(owner, cat, "FTUB.owner", "隐式管属主不是可核实的支路");
    };
    let mut slots = std::collections::HashMap::from([(owner, 0)]);
    for (slot, child) in branch.members.iter().enumerate() {
        if slots.insert(child.as_str(), slot + 1).is_some() {
            return report.gap(owner, cat, "FTUB.identity", "支路成员重复");
        }
    }
    let mut ordered = Vec::new();
    let mut identities = std::collections::BTreeSet::new();
    for &row in rows {
        let Some((a, b, n)) = &row.tube else {
            return report.gap(owner, cat, "FTUB.endpoints", "隐式管端点缺失");
        };
        let Some(&leave) = slots.get(a.as_str()) else {
            return report.gap(owner, cat, "FTUB.endpoints", "无法定位隐式管起点");
        };
        if !slots.contains_key(b.as_str()) || !identities.insert((a, b, n)) {
            return report.gap(owner, cat, "FTUB.endpoints", "隐式管端点或顺序不唯一");
        }
        ordered.push((leave, row));
    }
    let mut groups = members.to_vec();
    groups.sort_by_key(|m| m.ordinal);
    for (index, m) in groups.iter().enumerate() {
        if m.ordinal != Some(index + 1)
            || m.geometries.is_empty()
            || !m.owner_desc.as_deref().is_some_and(|d| {
                d == branch.name || d.strip_prefix("BRANCH ") == Some(branch.name.as_str())
            })
        {
            return report.gap(
                owner,
                cat,
                "FTUB.identity",
                "隐式管的支路、几何或序号无法唯一确认",
            );
        }
    }
    // A missing middle segment changes every subsequent ordinal. Report
    // the cardinality error once, never attribute a shift to the next tube.
    let same = groups.len() == ordered.len();
    report.check(
        owner,
        cat,
        "FTUB.count",
        json!(groups.len()),
        json!(ordered.len()),
        same,
        if groups.len() > ordered.len() {
            "落库缺少隐式管段"
        } else {
            "落库多余隐式管段"
        },
    );
    if !same {
        return;
    }
    // Stable sort retains the stored branch slot order within a leave point.
    ordered.sort_by_key(|(rank, _)| *rank);
    for (m, (_, row)) in groups.into_iter().zip(ordered) {
        compare_member(
            report,
            policy,
            owner,
            m,
            &[row],
            meshes.get(&m.name),
            mesh_dir,
            true,
        );
    }
}

#[cfg(feature = "rvm_verify")]
fn compare_root(
    ev: &Evidence,
    truth: &Truth,
    policy: &Policy,
    root: &str,
    snap: &RvmSnapshot,
    meshes: &std::collections::HashMap<String, TriMesh>,
    mesh_dir: &Path,
    report: &mut Report,
) {
    let cat = "geometry";
    let mut resolved = std::collections::HashMap::new();
    let mut seen = Set::new();
    let mut has_ambiguous = false;
    let mut counted = false;
    let rows: Vec<_> = ev.instances.iter().filter(|i| i.root == root).collect();
    let mut by_id = std::collections::HashMap::new();
    let mut name_counts = Map::<usize>::new();
    let mut roots = Vec::new();
    for m in &snap.members {
        if by_id.insert(m.stable_id, m).is_some() {
            return report.gap(root, cat, "identity", "RVM 路径不唯一");
        }
        if m.refno.as_deref().and_then(canonical_ref).as_deref() == Some(root) {
            roots.push(m);
        }
        *name_counts.entry(m.name.to_ascii_uppercase()).or_default() += 1
    }
    let [target] = roots.as_slice() else {
        return report.gap(root, cat, "root", "RVM 无唯一的目标根");
    };
    // A narrow export can include SITE, ZONE and PIPE wrappers above the
    // selected root. Only its strict ancestor chain is outside this export.
    let mut ancestors = std::collections::HashSet::new();
    let mut parent_id = target.parent_stable_id;
    while let Some(id) = parent_id {
        let Some(p) = by_id.get(&id) else {
            return report.gap(root, cat, "identity", "RVM 祖先层级不完整");
        };
        if !ancestors.insert(id)
            || id == target.stable_id
            || !p.geometries.is_empty()
            || name_counts[&p.name.to_ascii_uppercase()] != 1
        {
            return report.gap(
                root,
                cat,
                "identity",
                "RVM 祖先重名、循环或含导出范围外几何",
            );
        }
        if parent_id == target.parent_stable_id
            && let Some(parent) = p.refno.as_deref().and_then(canonical_ref)
            && ev.elements.get(root).and_then(|e| e.owner.as_ref()) != Some(&parent)
        {
            return report.gap(root, cat, "identity", "RVM 目标根属主与解析结果不一致");
        }
        parent_id = p.parent_stable_id;
    }
    let mut implicit = Map::<Vec<&RvmMember>>::new();
    let mut invalid_tubes = Set::new();
    for m in &snap.members {
        if ancestors.contains(&m.stable_id) {
            continue;
        }
        let parent: Option<String> = m.parent_stable_id.and_then(|x| resolved.get(&x)).cloned();
        if let Some(owner) = parent.as_deref()
            && implicit_tube(ev, m, owner)
        {
            if name_counts[&m.name.to_ascii_uppercase()] != 1 {
                report.gap(owner, cat, "FTUB.identity", "隐式管组名不唯一");
                invalid_tubes.insert(owner.to_string());
                continue;
            }
            implicit.entry(owner.to_owned()).or_default().push(m);
            counted = true;
            continue;
        }
        let id = match &m.refno {
            Some(r) => canonical_ref(r),
            None => parent.as_deref().and_then(|p| match_ordinal(ev, m, p)),
        };
        let Some(id) = id else {
            if !m.geometries.is_empty() {
                has_ambiguous = true;
                report.gap(root, cat, "identity", format!("RVM 身份不明 {}", m.name));
            }
            continue;
        };
        if name_counts[&m.name.to_ascii_uppercase()] != 1
            || truth.gaps.contains_key(&id)
            || !ev.elements.get(&id).is_some_and(|e| {
                !e.deleted
                    && e.name.eq_ignore_ascii_case(&m.name)
                    && m.noun.as_ref().is_none_or(|noun| noun == &e.noun)
                    && (id == root || parent.as_ref().is_some_and(|p| e.owner.as_ref() == Some(p)))
            })
        {
            has_ambiguous = true;
            report.gap(&id, cat, "identity", "RVM、ATT 与解析层级不一致或同名");
            continue;
        }
        resolved.insert(m.stable_id, id.clone());
        if m.geometries.is_empty() {
            continue;
        }
        if !seen.insert(id.clone()) {
            has_ambiguous = true;
            report.gap(&id, cat, "identity", "同一 RefNo 对应多个几何组");
            continue;
        }
        // Only bind a Design volume after the RVM / ATT identity and owner checks.
        if ev.spatial_index.contains_key(&id)
            && let Some(bounds) = m.aabb_world_mm
        {
            report
                .design_bounds_mm
                .insert(id.clone(), bounds.map(f64::from));
        }
        let instances: Vec<_> = rows
            .iter()
            .copied()
            .filter(|i| i.refno == id && i.tube.is_none())
            .collect();
        if !instances.is_empty() && ev.elements[&id].fields.contains_key("ORI") {
            let rotation = truth.objects.get(&id).and_then(|o| o.rotation);
            if let Some(expected) = rotation
                && instances.len() == 1
            {
                let actual = glam::DQuat::from_array(instances[0].rotation);
                if actual.is_finite() && (actual.length() - 1.).abs() <= 0.001 {
                    let angle = actual
                        .normalize()
                        .angle_between(glam::DQuat::from_array(expected))
                        .to_degrees();
                    report.check(
                        &id,
                        cat,
                        "rotation_xyzw",
                        json!(expected),
                        json!(instances[0].rotation),
                        angle <= policy.angle_deg,
                        "世界朝向不一致",
                    );
                } else {
                    report.gap(&id, cat, "rotation_xyzw", "落库世界朝向无效");
                }
            } else {
                report.gap(&id, cat, "rotation_xyzw", "无法确认唯一世界朝向");
            }
        }
        compare_member(
            report,
            policy,
            &id,
            m,
            &instances,
            meshes.get(&m.name),
            mesh_dir,
            false,
        );
        counted = true;
    }
    if !resolved.values().any(|id| id == root) {
        report.gap(root, cat, "root", "RVM 无可确认的目标根");
        return;
    }
    let mut tube_rows = Map::<Vec<&Instance>>::new();
    for &row in &rows {
        if row.tube.is_some() {
            tube_rows.entry(row.refno.clone()).or_default().push(row);
        } else if !has_ambiguous && !seen.contains(&row.refno) {
            report.check(
                &row.refno,
                cat,
                "extra",
                json!(false),
                json!(true),
                false,
                "落库多余几何",
            );
        }
    }
    for owner in tube_rows
        .keys()
        .chain(implicit.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        if invalid_tubes.contains(owner) {
            continue;
        }
        if has_ambiguous && !implicit.contains_key(owner) {
            report.gap(
                owner,
                cat,
                "FTUB.identity",
                "RVM 层级不完整，无法确认多余隐式管",
            );
            continue;
        }
        compare_tubes(
            ev,
            policy,
            owner,
            implicit.get(owner).map(Vec::as_slice).unwrap_or_default(),
            tube_rows.get(owner).map(Vec::as_slice).unwrap_or_default(),
            meshes,
            mesh_dir,
            report,
        );
    }
    if !counted && rows.is_empty() {
        report.gap(root, cat, "geometry", "两侧无有效几何，无法核实模型");
    }
}

#[cfg(feature = "rvm_verify")]
pub(super) fn compare(
    t: &Ticket,
    ev: &Evidence,
    truth: &Truth,
    mesh_dir: &Path,
    report: &mut Report,
) {
    use baseline::{ExportScope, ImportOptions};
    let Ok(dir) = store::dir(&t.key) else {
        return report.gap("", "geometry", "scope", "批次编号无效");
    };
    let att_file = dir.join(format!("{}.att", digest(&truth.att)));
    if store::save(&att_file, truth.att.as_bytes()).is_err() {
        return report.gap("", "geometry", "ATT", "ATT 无法保存");
    }
    for root in &ev.roots {
        if ev.unreadable_roots.contains(root) {
            report.gap(
                root,
                "geometry",
                "read",
                "落库几何读取失败，无法判定是否漏件",
            );
            continue;
        }
        if ev.elements.get(root).is_some_and(|e| e.deleted) {
            let residual = ev.instances.iter().filter(|r| &r.root == root).count();
            report.check(
                root,
                "geometry",
                "delete",
                json!(0),
                json!(residual),
                residual == 0,
                "删除后仍有几何",
            );
            continue;
        }
        let Some(hash) = truth.rvm.get(root).filter(|s| store::valid_key(s)) else {
            report.gap(root, "geometry", "RVM", "没有可验证的 RVM");
            continue;
        };
        let file = dir.join(format!("{hash}.rvm"));
        if !std::fs::read(&file).is_ok_and(|b| digest(&b) == *hash) {
            report.gap(root, "geometry", "RVM", "RVM 摘要不匹配");
            continue;
        }
        let opts = ImportOptions {
            dbnum: t.dbnum,
            rvm_path: file.clone(),
            att_paths: vec![att_file.clone()],
            out_path: PathBuf::new(),
            root_refno: None,
            export_scope: ExportScope::Narrow,
            verbose: false,
        };
        match (baseline::import_rvm(&opts), rvm_world_meshes_by_name(&file)) {
            (Ok(snap), Ok(meshes)) => {
                let before = (report.geometry.checked, report.geometry.unavailable);
                compare_root(ev, truth, &t.policy, root, &snap, &meshes, mesh_dir, report);
                if report.geometry.checked > before.0 && report.geometry.unavailable == before.1 {
                    report.compared_roots.insert(root.clone());
                }
            }
            _ => report.gap(root, "geometry", "RVM", "RVM 或 ATT 解析失败"),
        }
    }
}
#[cfg(not(feature = "rvm_verify"))]
pub(super) fn compare(_: &Ticket, _: &Evidence, _: &Truth, _: &Path, report: &mut Report) {
    report.gap("", "geometry", "RVM", "未启用 rvm_verify");
}

#[cfg(all(test, feature = "rvm_verify"))]
mod tests {
    use super::*;
    #[test]
    fn binary_rvm_joins_tty_att_and_detects_surface_shift_even_when_bounds_match()
    -> anyhow::Result<()> {
        use aios_core::shape::pdms_shape::PlantMesh;
        let work = tempfile::tempdir()?;
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_data/rvm/C-OR-1R345-C.rvm");
        let name = "BEND 1 of BRANCH /C-OR-1R345-C";
        let id = "24384/42";
        let mut ev = Evidence::default();
        ev.elements.insert(
            id.into(),
            Element {
                name: name.into(),
                noun: "BEND".into(),
                ..Default::default()
            },
        );
        let truth = tty::parse(
            &format!(
                "VERIFY-0-BEGIN\n{name}\nRef ={id}\nType BEND\nNOUN-ATTLIST-BEGIN\nZZA Name\nName {name}\nNOUN-ATTLIST-END\nVERIFY-0-END"
            ),
            &ev,
        );
        let att = work.path().join("fixture.att");
        store::save(&att, truth.att.as_bytes())?;
        let opts = baseline::ImportOptions {
            dbnum: 8000,
            rvm_path: path.clone(),
            att_paths: vec![att],
            out_path: PathBuf::new(),
            root_refno: None,
            export_scope: baseline::ExportScope::Narrow,
            verbose: false,
        };
        let snap = baseline::import_rvm(&opts)?;
        let member = snap.members.iter().find(|m| m.name == name).unwrap();
        assert_eq!(member.refno.as_deref(), Some(id));
        let meshes = rvm_world_meshes_by_name(&path)?;
        let mesh = &meshes[name];
        let plant = PlantMesh {
            vertices: mesh
                .vertices()
                .iter()
                .map(|p| glam::Vec3::new(p.x, p.y, p.z))
                .collect(),
            indices: mesh.indices().iter().flatten().copied().collect(),
            normals: Vec::new(),
            wire_vertices: Vec::new(),
            aabb: None,
        };
        plant.ser_to_file(&work.path().join("42.mesh"))?;
        for shift in [0., 500.] {
            let instance = Instance {
                refno: id.into(),
                bounds: member.aabb_world_mm.unwrap(),
                translation: member.translation_mm.map(f64::from),
                meshes: vec![(
                    "42".into(),
                    glam::Mat4::from_translation(glam::Vec3::Z * shift).to_cols_array(),
                )],
                ..Default::default()
            };
            let mut report = Report::default();
            compare_member(
                &mut report,
                &Policy::default(),
                id,
                member,
                &[&instance],
                Some(mesh),
                work.path(),
                false,
            );
            report.complete(&ev);
            assert_eq!(report.geometry.unavailable, 0, "{:?}", report.findings);
            if shift == 0. {
                assert_eq!(report.verdict(), "passed", "{:?}", report.findings);
            } else {
                assert_eq!(report.verdict(), "different");
                assert_eq!(report.findings.len(), 1);
                assert_eq!(report.findings[0].field, "surface_mm");
            }
        }
        Ok(())
    }

    #[test]
    fn real_ftub_elements_and_implied_tubes_use_separate_identities() {
        let mut snap: RvmSnapshot =
            serde_json::from_str(include_str!("../../test_data/rvm/C-OR-1R345-C.rvm.json"))
                .unwrap();
        let root = "24384/10";
        let mut ev = Evidence::default();
        snap.members[3].refno = Some(root.into());
        let mut branch = Element {
            noun: "BRAN".into(),
            name: snap.members[3].name.clone(),
            ..Default::default()
        };
        for (i, m) in snap.members.iter_mut().skip(4).enumerate() {
            let id = format!("24384/{}", 11 + i);
            branch.members.push(id.clone());
            ev.elements.insert(
                id.clone(),
                Element {
                    noun: m.noun.clone().unwrap(),
                    name: m.name.clone(),
                    owner: Some(root.into()),
                    ..Default::default()
                },
            );
            if i != 0 {
                m.refno = Some(id.clone());
            }
            ev.instances.push(Instance {
                refno: id,
                root: root.into(),
                bounds: m.aabb_world_mm.unwrap(),
                translation: m.translation_mm.map(f64::from),
                ..Default::default()
            });
        }
        ev.elements.insert(root.into(), branch);
        let run = |ev: &Evidence, snap: &RvmSnapshot| {
            let mut report = Report::default();
            compare_root(
                ev,
                &Truth::default(),
                &Policy::default(),
                root,
                snap,
                &Default::default(),
                Path::new(""),
                &mut report,
            );
            report
        };
        let joined = run(&ev, &snap);
        assert_eq!(joined.geometry.different, 0, "{:?}", joined.findings);
        assert_eq!(joined.geometry.checked, 27);
        assert!(joined.findings.iter().all(|f| f.field == "surface_mm"));
        let mut lost = ev.clone();
        lost.instances.remove(3);
        let result = run(&lost, &snap);
        assert_eq!(result.geometry.different, 1);
        assert!(
            result
                .findings
                .iter()
                .any(|f| f.field == "exists" && f.refno == "24384/14")
        );
        // Legacy exports without any FTUB elements can still carry implicit
        // branch segments. Real and implied segments may also coexist.
        let mut legacy = ev.clone();
        legacy
            .elements
            .get_mut(root)
            .unwrap()
            .members
            .retain(|id| ev.elements[id].noun == "BEND");
        legacy
            .instances
            .retain(|r| ev.elements[&r.refno].noun == "BEND");
        legacy.elements.retain(|_, e| e.noun != "FTUB");
        let mut ordinal = 0;
        for m in &mut snap.members {
            if m.noun.as_deref() != Some("FTUB") {
                continue;
            }
            m.refno = None;
            legacy.instances.push(Instance {
                root: root.into(),
                refno: root.into(),
                bounds: m.aabb_world_mm.unwrap(),
                tube: Some((root.into(), "24384/12".into(), ordinal)),
                ..Default::default()
            });
            ordinal += 1;
        }
        assert_eq!(ordinal, 7);
        let attached = run(&legacy, &snap);
        assert_eq!(attached.geometry.different, 0, "{:?}", attached.findings);
        assert_eq!(attached.geometry.checked, 21);
        for extra in [false, true] {
            let mut bad = legacy.clone();
            if extra {
                bad.instances.push(Instance {
                    root: root.into(),
                    refno: root.into(),
                    tube: Some(("24384/12".into(), root.into(), 0)),
                    ..Default::default()
                });
            } else {
                bad.instances.remove(5);
            }
            let r = run(&bad, &snap);
            assert_eq!(r.geometry.different, 1);
            assert!(r.findings.iter().any(|f| f.field == "FTUB.count"
                && f.expected == 7
                && f.actual == if extra { 8 } else { 6 }));
        }
        for endpoint in [root, "24384/404"] {
            let mut bad = legacy.clone();
            bad.instances[3].tube = Some((endpoint.into(), "24384/12".into(), 0));
            let r = run(&bad, &snap);
            assert_eq!(r.geometry.different, 0);
            assert!(
                r.findings
                    .iter()
                    .any(|f| f.gap && f.field == "FTUB.endpoints")
            );
        }
        snap.members[6].ordinal = Some(1);
        let r = run(&legacy, &snap);
        assert!(
            r.findings
                .iter()
                .any(|f| f.gap && f.field == "FTUB.identity")
        );
    }

    #[test]
    fn ams_real_727_anonymous_box_uses_parent_and_detects_stale_725() {
        let snap: RvmSnapshot = serde_json::from_str(include_str!(
            "../../tests/fixtures/sessions/ams8000-equi-move-chain/rvm-truth/727.json"
        ))
        .unwrap();
        let old: RvmSnapshot = serde_json::from_str(include_str!(
            "../../tests/fixtures/sessions/ams8000-equi-move-chain/rvm-truth/725.json"
        ))
        .unwrap();
        let root = "24384/24776";
        let id = "24384/999";
        let mut ev = Evidence::default();
        let parent = snap
            .members
            .iter()
            .find(|m| m.refno.as_deref() == Some(root))
            .unwrap();
        let child = snap
            .members
            .iter()
            .find(|m| m.noun.as_deref() == Some("BOX"))
            .unwrap();
        assert!(child.refno.is_none());
        ev.elements.insert(
            root.into(),
            Element {
                name: parent.name.clone(),
                members: vec![id.into()],
                ..Default::default()
            },
        );
        ev.elements.insert(
            id.into(),
            Element {
                name: child.name.clone(),
                noun: "BOX".into(),
                owner: Some(root.into()),
                ..Default::default()
            },
        );
        let stale = old
            .members
            .iter()
            .find(|m| m.noun.as_deref() == Some("BOX"))
            .unwrap();
        ev.instances.push(Instance {
            root: root.into(),
            refno: id.into(),
            translation: stale.translation_mm.map(f64::from),
            bounds: stale.aabb_world_mm.unwrap(),
            ..Default::default()
        });
        let mut report = Report::default();
        compare_root(
            &ev,
            &Truth::default(),
            &Policy::default(),
            root,
            &snap,
            &Default::default(),
            Path::new(""),
            &mut report,
        );
        assert!(report.findings.iter().any(|f| f.field == "translation_mm"
            && f.expected[2] == 1900.
            && f.actual[2] == 1400.));
        assert_eq!(report.geometry.different, 2);
        assert_eq!(report.geometry.unavailable, 1);
        // A changed ZONE is present in ATT even when the SITE above it
        // was not part of the window. Only this ancestor is out of scope.
        let mut wrapped = snap.clone();
        let zone = "24384/24775";
        wrapped.members[1].refno = Some(zone.into());
        ev.elements.get_mut(root).unwrap().owner = Some(zone.into());
        ev.elements.insert(
            zone.into(),
            Element {
                name: wrapped.members[1].name.clone(),
                noun: "ZONE".into(),
                ..Default::default()
            },
        );
        let run = |ev: &Evidence, snap: &RvmSnapshot| {
            let mut r = Report::default();
            compare_root(
                ev,
                &Truth::default(),
                &Policy::default(),
                root,
                snap,
                &Default::default(),
                Path::new(""),
                &mut r,
            );
            r
        };
        let result = run(&ev, &wrapped);
        assert_eq!(result.geometry, report.geometry);
        let mut extra = ev.clone();
        extra.instances.push(Instance {
            root: root.into(),
            refno: "24384/800".into(),
            ..Default::default()
        });
        assert!(
            run(&extra, &wrapped)
                .findings
                .iter()
                .any(|f| f.field == "extra" && !f.gap)
        );
        let mut wrong = wrapped.clone();
        wrong.members[3].parent_stable_id = Some(wrong.members[1].stable_id);
        assert!(
            run(&ev, &wrong)
                .findings
                .iter()
                .any(|f| f.field == "identity" && f.gap)
        );
        let mut wrong = wrapped.clone();
        wrong.members[1].refno = Some("24384/24800".into());
        assert_eq!(run(&ev, &wrong).geometry.checked, 0);
        let mut wrong = wrapped.clone();
        wrong.members[1].geometries = child.geometries.clone();
        assert!(
            run(&ev, &wrong)
                .findings
                .iter()
                .any(|f| f.field == "identity" && f.gap)
        );
        let mut wrong = wrapped.clone();
        wrong.members[0].refno = Some(root.into());
        assert!(
            run(&ev, &wrong)
                .findings
                .iter()
                .any(|f| f.field == "root" && f.gap)
        );
        let mut ambiguous = snap.clone();
        ambiguous.members.push(child.clone());
        let mut report = Report::default();
        compare_root(
            &ev,
            &Truth::default(),
            &Policy::default(),
            root,
            &ambiguous,
            &Default::default(),
            Path::new(""),
            &mut report,
        );
        report.complete(&ev);
        assert_eq!(report.verdict(), "incomplete");
        assert_eq!(report.geometry.different, 0);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.field == "identity" && f.gap)
        );
    }
}
