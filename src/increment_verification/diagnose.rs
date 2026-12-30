//! Isolated regeneration for discrepancies and opt-in SITE regression runs.
use super::*;
use crate::model::{
    record_reader::{ModelRecord, TubeMeta, projection_record_to_query},
    service::{E3dModelService, project_historical_records},
};
use crate::store_ops::geom_error::GeometryFailurePolicy;
use anyhow::{Result, ensure};
use std::process::Stdio;
use tty::Truth;

async fn rebuild(t: &Ticket, mesh_dir: &Path) -> Result<Evidence> {
    let source = capture::verify_source(t)?;
    let mut evidence = capture::parsed(t).await?;
    evidence.exclude_db_metadata(&t.scope);
    // Keep the same MDB-aware locator, dictionary and catalogue selection as
    // incremental generation. PLANT_ASSET_ROOT belongs to this process alone.
    let service = E3dModelService::from_frozen_source(&source).await?;
    for id in &evidence.roots {
        if evidence.elements.get(id).is_some_and(|e| e.deleted) {
            continue;
        }
        let r = parse_ref(id).context("无效的重算根")?;
        let generated = service
            .generate_snapshot_source(t.dbnum, r, t.end as u32, GeometryFailurePolicy::Required)
            .await?;
        let projection = project_historical_records(
            t.dbnum,
            t.end as u32,
            generated.elements,
            &generated.owners,
            mesh_dir,
            None,
        )?;
        for record in projection.into_records() {
            let tube = record.tube.as_ref().map(|x| TubeMeta {
                from: id_of(x.from),
                to: id_of(x.to),
                ordinal: x.route_ordinal,
            });
            let inst = projection_record_to_query(record, r);
            evidence
                .instances
                .push(capture::instance(id, ModelRecord { tube, inst, model_session: None }));
        }
    }
    capture::verify_source(t)?;
    Ok(evidence)
}

pub async fn diagnose_in_child() -> Result<()> {
    // This CLI branch runs before run_server/init_mdb. Never open the production
    // database, run persistence callbacks or enqueue a second verification.
    let dir =
        PathBuf::from(std::env::var_os("AIOS_VERIFICATION_CHILD").context("仅允许隔离诊断子进程")?);
    let (t, truth, requested): (Ticket, Truth, Set) =
        serde_json::from_slice(&std::fs::read(dir.join("input.json"))?)?;
    ensure!(
        store::valid_key(&t.key) && t.site == Service::of(aios_core::get_db_option()).site,
        "诊断项目不一致"
    );
    ensure!(
        truth.source == digest(&t.source_token),
        "诊断输入与增量会话不一致"
    );
    let meshes = dir.join("meshes");
    std::fs::create_dir(&meshes)?;
    let mut rebuilt = rebuild(&t, &meshes).await?;
    // Only the new directory is eligible. A file left by an earlier attempt
    // or an asset with the same numeric key cannot serve as a substitute.
    for inst in &rebuilt.instances {
        for (key, _) in &inst.meshes {
            ensure!(
                crate::model::mesh_store::is_valid_mesh_key(key),
                "无效网格键"
            );
            if !rebuilt.mesh_sha256.contains_key(key) {
                let bytes = std::fs::read(meshes.join(format!("{key}.mesh")))?;
                ensure!(!bytes.is_empty(), "重算网格为空");
                rebuilt.mesh_sha256.insert(key.clone(), digest(bytes));
            }
        }
    }
    let mut result = Report {
        observations: requested.into_iter().map(|key| (key, None)).collect(),
        ..Default::default()
    };
    geometry::compare(&t, &rebuilt, &truth, &meshes, &mut result);
    compare::attributes(&t, &rebuilt, &truth, &mut result, false);
    result.complete(&rebuilt);
    store::save(
        &dir.join("result.json"),
        &serde_json::to_vec(&(rebuilt, result))?,
    )?;
    Ok(())
}

async fn run(t: &Ticket, truth: &Truth, requested: &Set) -> Result<(Evidence, Report)> {
    let dir = tempfile::Builder::new().prefix("rvm-diagnose-").tempdir()?;
    store::save(
        &dir.path().join("input.json"),
        &serde_json::to_vec(&(t, truth, requested))?,
    )?;
    let mut cmd = tokio::process::Command::new(std::env::current_exe()?);
    cmd.arg("increment-verification-child")
        .env("AIOS_VERIFICATION_CHILD", dir.path())
        .env("PLANT_ASSET_ROOT", dir.path().join("assets"))
        .env_remove("RVM_CHECK_PASSWORD")
        .env_remove("L3_E3D_LOGIN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    let mut child = cmd.spawn()?;
    match tokio::time::timeout(Duration::from_secs(300), child.wait()).await {
        Ok(s) => ensure!(s?.success(), "隔离重算失败"),
        Err(_) => {
            let _ = child.kill().await;
            anyhow::bail!("隔离重算超时")
        }
    }
    Ok(serde_json::from_slice(
        &tokio::fs::read(dir.path().join("result.json")).await?,
    )?)
}

// A successfully written child report can still contain a discrepancy or
// lack a witness. Keep the child decision separate from actual Design reads.
fn assess_rebuild(report: &mut Report, check: &Report) {
    if check.verdict() == "different" {
        report.check(
            "",
            "rebuild",
            "verdict",
            json!("passed"),
            json!("different"),
            false,
            "同版独立重算与 Design 存在差异",
        );
    } else if check.verdict() != "passed"
        || check.objects != report.objects
        || check.attributes.checked == 0
        || check.attributes.checked != report.attributes.checked
        || check.not_applicable != report.not_applicable
        || check.reserved_slots != report.reserved_slots
    {
        report.gap(
            "",
            "rebuild",
            "coverage",
            "同版独立重算的对象、属性或分类证据不完整",
        );
        report.verified_objects = 0;
    } else {
        report.rebuild.checked += 1;
    }
}

pub(super) async fn classify(t: &Ticket, truth: &Truth, report: &mut Report) {
    let regression = std::env::var("RVM_INCREMENT_REBUILD_ROOTS").as_deref() == Ok("1");
    let different = report.findings.iter().any(|f| !f.gap);
    if !different && !regression {
        report.diagnosis_status = "not_required".into();
        return;
    }
    let requested: Set = report
        .findings
        .iter()
        .filter(|f| !f.gap && f.category != "storage")
        .map(|f| observation_key(&f.refno, &f.category, &f.field))
        .collect();
    let rebuilt = if truth.source == digest(&t.source_token) && !truth.objects.is_empty() {
        run(t, truth, &requested).await.ok()
    } else {
        None
    };
    if regression {
        let saved = if let Some((ev, check)) = &rebuilt {
            assess_rebuild(report, check);
            let snapshot = json!({
                "verdict": check.verdict(), "objects": check.objects, "verified_objects": check.verified_objects,
                "attributes": check.attributes, "not_applicable": check.not_applicable,
                "reserved_slots": check.reserved_slots,
                "job_key": t.key, "source_sha256": report.source_sha256,
                "truth_sha256": report.truth_sha256, "rules": t.rules, "generator": t.generator,
                "roots": ev.roots, "instances": ev.instances, "mesh_sha256": ev.mesh_sha256,
                "geometry": check.geometry, "gaps": ev.gaps, "unreadable_roots": ev.unreadable_roots,
            });
            let key = t.key.clone();
            tokio::task::spawn_blocking(move || -> Result<String> {
                let bytes = serde_json::to_vec(&snapshot)?;
                let path = store::dir(&key)?.join(format!("rebuild-{}.json", digest(&bytes)));
                store::save(&path, &bytes)
            })
            .await
            .ok()
            .and_then(Result::ok)
        } else {
            None
        };
        if let Some(hash) = saved {
            report.rebuild_sha256 = hash;
        } else {
            report.gap(
                "",
                "geometry",
                "rebuild",
                "已要求同版独立重算，但结果不可用",
            );
            report.verified_objects = 0;
        }
    }
    if different {
        attribute_causes(t, truth, report, rebuilt.as_ref());
    } else {
        report.diagnosis_status = "not_required".into();
    }
}

pub(super) fn attribute_causes(
    t: &Ticket,
    truth: &Truth,
    report: &mut Report,
    rebuilt: Option<&(Evidence, Report)>,
) {
    report.diagnosis_status = if rebuilt.is_some() {
        "complete"
    } else {
        "unavailable"
    }
    .into();
    for f in report.findings.iter_mut().filter(|f| !f.gap) {
        f.diagnosis = "unverified".into();
        if let Some((ev, r)) = rebuilt
            && let Some(e) = ev.elements.get(&f.refno)
            && truth.objects.contains_key(&f.refno)
            && !truth.gaps.contains_key(&f.refno)
        {
            let uncertain = r.findings.iter().any(|x| {
                let relevant = x.refno.is_empty()
                    || x.refno == f.refno
                    || ev.root_of.get(&f.refno) == Some(&x.refno);
                let corresponding = f
                    .field
                    .strip_prefix("noun.")
                    .or_else(|| f.field.strip_prefix("pe."));
                let same_field = x.field == f.field
                    || corresponding.is_some_and(|key| key.eq_ignore_ascii_case(&x.field))
                    || matches!(
                        x.field.as_str(),
                        "identity" | "scope" | "RVM" | "root" | "ATTLIST"
                    );
                relevant
                    && ((x.gap && same_field)
                        || (f.category == "storage"
                            && x.category == "attributes"
                            && (same_field
                                || matches!(
                                    x.field.as_str(),
                                    "TYPE" | "NAME" | "OWNER" | "delete"
                                ))))
            });
            if !uncertain {
                if f.category == "storage" {
                    let parsed =
                        e.fields.get(&f.field).map(|v| v.value.clone()).or_else(|| {
                            match f.field.as_str() {
                                "pe.exists" | "noun.exists" => Some(json!(!e.deleted)),
                                "pe.name" | "noun.NAME" => Some(json!(
                                    e.stored_name
                                        .as_deref()
                                        .unwrap_or_default()
                                        .trim_start_matches('/')
                                )),
                                "pe.owner" | "noun.OWNER" => Some(json!(e.owner)),
                                "pe.noun" | "noun.TYPE" => Some(json!(e.noun)),
                                "pe.refno" | "noun.REFNO" => Some(json!(f.refno)),
                                "pe.dbnum" => Some(json!(t.dbnum)),
                                "pe_owner.out" => Some(json!(if e.deleted {
                                    vec![]
                                } else {
                                    e.owner.clone().into_iter().collect::<Vec<_>>()
                                })),
                                "pe_owner.in" => Some(json!(e.members)),
                                _ => None,
                            }
                        });
                    if parsed.as_ref() == Some(&f.expected) {
                        f.diagnosis = "persistence".into()
                    }
                    f.rebuilt = parsed;
                } else if let Some(Some(other)) =
                    r.observations
                        .get(&observation_key(&f.refno, &f.category, &f.field))
                    && other.expected == f.expected
                {
                    f.rebuilt = Some(other.actual.clone());
                    if other.matches {
                        f.diagnosis = "increment".into()
                    } else if other.actual == f.actual {
                        f.diagnosis = if f.category == "geometry" {
                            "generator"
                        } else {
                            "parser"
                        }
                        .into()
                    } else {
                        f.diagnosis = "three_way_conflict".into()
                    }
                }
            }
        }
        report.samples.push(json!({"dbnum":t.dbnum,"start":t.start,"end":t.end,"refno":f.refno,
            "category":f.category,"field":f.field,"expected":f.expected,"actual":f.actual,
            "rebuilt":f.rebuilt,"diagnosis":f.diagnosis,"source_sha256":report.source_sha256,
            "evidence_sha256":report.evidence_sha256,"truth_sha256":report.truth_sha256,"rules":t.rules,
            "job_key":t.key,"policy_revision":t.policy.revision,"generator":t.generator}));
    }
    if report.diagnosis_status == "complete"
        && report
            .findings
            .iter()
            .any(|f| !f.gap && f.diagnosis == "unverified")
    {
        report.diagnosis_status = "partial".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn each_cause_requires_its_own_observed_value_and_preserves_first_pass() {
        let t = test_ticket();
        let id = "24384/42";
        let mut truth = Truth::default();
        truth.objects.insert(id.into(), Default::default());
        let mut ev = Evidence::default();
        ev.elements.insert(
            id.into(),
            Element {
                stored_name: Some("/E".into()),
                ..Default::default()
            },
        );
        for (value, diagnosis) in [
            (Some(1900), "increment"),
            (Some(1400), "generator"),
            (Some(1700), "three_way_conflict"),
            (None, "unverified"),
        ] {
            let mut first = Report::default();
            first.check(
                id,
                "geometry",
                "translation_mm",
                json!(1900),
                json!(1400),
                false,
                "错位",
            );
            first.check(
                id,
                "storage",
                "pe.name",
                json!("E"),
                json!("stale"),
                false,
                "名称未更新",
            );
            let mut second = Report::default();
            second
                .observations
                .insert(observation_key(id, "geometry", "translation_mm"), None);
            second.check(
                "24384/43",
                "geometry",
                "translation_mm",
                json!(1900),
                json!(1900),
                true,
                "",
            );
            if let Some(v) = value {
                second.check(
                    id,
                    "geometry",
                    "translation_mm",
                    json!(1900),
                    json!(v),
                    v == 1900,
                    "错位",
                );
            }
            attribute_causes(&t, &truth, &mut first, Some(&(ev.clone(), second)));
            assert_eq!(first.findings[0].diagnosis, diagnosis);
            assert_eq!(first.findings[0].rebuilt, value.map(Value::from));
            assert_eq!(first.findings[0].actual, 1400);
            assert_eq!(first.findings[1].diagnosis, "persistence");
            assert_eq!(first.samples.len(), 2);
            assert_eq!(first.verdict(), "different");
        }
    }

    #[test]
    fn independent_rebuild_cannot_hide_attribute_gaps() {
        let mut clean = Report {
            objects: 1,
            verified_objects: 1,
            attributes: Counts {
                checked: 3,
                ..Default::default()
            },
            ..Default::default()
        };
        clean
            .not_applicable
            .insert("24382/87".into(), [":A".into()].into());
        let mut parent = clean.clone();
        assess_rebuild(&mut parent, &clean);
        assert_eq!(parent.verdict(), "passed");
        assert_eq!(parent.attributes.checked, 3);
        assert_eq!(parent.rebuild.checked, 1);
        for failure in 0..6 {
            let mut child = clean.clone();
            match failure {
                0 => child.attributes.unavailable = 1,
                1 => child.attributes.checked = 2,
                2 => child.verified_objects = 0,
                3 => child.not_applicable.clear(),
                4 => {
                    child
                        .reserved_slots
                        .insert("24382/87".into(), ["UNUSED".into()].into());
                }
                _ => child.attributes.different = 1,
            }
            let mut parent = clean.clone();
            assess_rebuild(&mut parent, &child);
            assert_eq!(
                parent.verdict(),
                if failure == 5 {
                    "different"
                } else {
                    "incomplete"
                }
            );
            assert_eq!(parent.attributes, clean.attributes);
        }
    }
}
