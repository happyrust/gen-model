use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use rayon::prelude::*;
use serde_json::{Value, json};

use crate::model_domain::direct_tree::{DirectTreeService, TreeDatabase};
use crate::model_domain::model_read_route::{
    MemoryReason, ModelReadSource, route_with_optional_model_watermark,
};
use crate::options::DataFace;
use crate::runtime_exec::db_manager_host::AiosDBManager;
use crate::runtime_exec::dbnum_consistency::{ConsistencyObservation, RootCensus, verdict};
use crate::runtime_exec::increment_manager::automatic_discovery_admits;
use crate::runtime_exec::manual_update::Exclusion;
use crate::store_ops::dbnum_state::DbnumState;

pub fn append_cold_read_through_dbnums(rows: &mut Vec<Value>, databases: &[TreeDatabase]) {
    append_cold_read_through_dbnums_with_sizes(rows, databases, |database| {
        std::fs::metadata(&database.file)
            .map(|metadata| metadata.len())
            .ok()
    });
}

pub fn append_cold_read_through_dbnums_with_sizes(
    rows: &mut Vec<Value>,
    databases: &[TreeDatabase],
    file_size_of: impl Fn(&TreeDatabase) -> Option<u64> + Sync,
) {
    let mut present = rows
        .iter()
        .filter_map(|row| row.get("dbnum").and_then(Value::as_u64))
        .collect::<HashSet<_>>();
    let missing: Vec<&TreeDatabase> = databases
        .iter()
        .filter(|database| present.insert(u64::from(database.dbnum)))
        .collect();
    let cold_rows: Vec<Value> = missing
        .par_iter()
        .map(|database| {
            let cold_state = DbnumState {
                dbnum: database.dbnum,
                ..Default::default()
            };
            let model = verdict(&cold_state, &RootCensus::default(), DataFace::ReadThrough)
                .columns();
            let file_size = file_size_of(database).unwrap_or_else(|| {
                std::fs::metadata(&database.file)
                    .map(|metadata| metadata.len())
                    .unwrap_or_default()
            });
            json!({
                "dbnum": database.dbnum,
                "db_type": database.db_type,
                "file_name": database.file.file_name().and_then(|name| name.to_str()).unwrap_or_default(),
                "file_path": database.file.display().to_string(),
                "file_size": file_size,
                "file_latest_sesno": database.sesno,
                "applied_sesno": 0,
                "initialized": false,
                "blocked": false,
                "excluded": false,
                "excluded_reason": Value::Null,
                "excluded_detail": Value::Null,
                "not_in_project": false,
                "model_sesno": model.model_sesno,
                "model_sesno_time": model.model_sesno_time,
                "model_verdict": model.model_verdict,
                "model_verdict_reason": model.model_verdict_reason,
                "model_caught_up_roots": model.model_caught_up_roots,
                "model_chasing_roots": model.model_chasing_roots,
                "model_dead_roots": model.model_dead_roots,
                "model_lazy_roots": model.model_lazy_roots,
                "cache_epoch": 0,
                "cached_pe_rows": 0,
                "model_source": ModelReadSource::Memory.as_str(),
                "model_source_reason": MemoryReason::ReadThrough.as_str(),
            })
        })
        .collect();
    rows.extend(cold_rows);
    rows.sort_by_key(|row| row.get("dbnum").and_then(Value::as_u64).unwrap_or_default());
}

pub fn skeleton_dbnums(databases: &[TreeDatabase]) -> Vec<Value> {
    skeleton_dbnums_with_sizes(databases, |database| {
        std::fs::metadata(&database.file)
            .map(|metadata| metadata.len())
            .ok()
    })
}

pub fn skeleton_dbnums_with_sizes(
    databases: &[TreeDatabase],
    file_size_of: impl Fn(&TreeDatabase) -> Option<u64> + Sync,
) -> Vec<Value> {
    let mut rows = databases
        .par_iter()
        .map(|database| {
            let file_size = file_size_of(database).unwrap_or_else(|| {
                std::fs::metadata(&database.file)
                    .map(|metadata| metadata.len())
                    .unwrap_or_default()
            });
            json!({
                "dbnum": database.dbnum,
                "db_type": database.db_type,
                "file_name": database.file.file_name().and_then(|name| name.to_str()).unwrap_or_default(),
                "file_path": database.file.display().to_string(),
                "file_size": file_size,
                "file_latest_sesno": database.sesno,
                "not_in_project": false,
            })
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| row.get("dbnum").and_then(Value::as_u64).unwrap_or_default());
    rows
}

pub fn annotate_model_source(
    rows: &mut [Value],
    data_face: DataFace,
    publishing: impl Fn(u32) -> bool,
) {
    for row in rows.iter_mut() {
        let Some(object) = row.as_object_mut() else {
            continue;
        };
        let Some(dbnum) = object
            .get("dbnum")
            .and_then(Value::as_u64)
            .and_then(|dbnum| u32::try_from(dbnum).ok())
        else {
            continue;
        };
        let watermark = |key: &str| {
            object
                .get(key)
                .and_then(Value::as_i64)
                .and_then(|value| i32::try_from(value).ok())
        };
        let applied = watermark("applied_sesno").unwrap_or_default();
        let model = watermark("model_sesno");
        let route = route_with_optional_model_watermark(
            dbnum,
            data_face,
            applied,
            model,
            publishing(dbnum),
        );
        object.insert("model_source".into(), json!(route.source.as_str()));
        object.insert(
            "model_source_reason".into(),
            json!(route.reason.map(|reason| reason.as_str())),
        );
    }
}

pub fn annotate_ref0s(rows: &mut [Value], ref0s_of: impl Fn(u32) -> Vec<u32>) {
    for row in rows.iter_mut() {
        let Some(object) = row.as_object_mut() else {
            continue;
        };
        let Some(dbnum) = object
            .get("dbnum")
            .and_then(Value::as_u64)
            .and_then(|dbnum| u32::try_from(dbnum).ok())
        else {
            continue;
        };
        object.insert("ref0s".into(), json!(ref0s_of(dbnum)));
    }
}

pub fn annotate_skeleton_status(
    rows: &mut [Value],
    observations: &BTreeMap<u32, ConsistencyObservation>,
) {
    for row in rows.iter_mut() {
        let Some(object) = row.as_object_mut() else {
            continue;
        };
        let Some(dbnum) = object
            .get("dbnum")
            .and_then(Value::as_u64)
            .and_then(|dbnum| u32::try_from(dbnum).ok())
        else {
            continue;
        };
        let Some(observation) = observations.get(&dbnum) else {
            continue;
        };
        object.insert("applied_sesno".into(), json!(observation.applied_sesno));
        object.insert("initialized".into(), json!(observation.initialized));
        let model = observation.verdict.columns();
        object.insert("model_sesno".into(), json!(model.model_sesno));
        object.insert("model_sesno_time".into(), json!(model.model_sesno_time));
        object.insert("model_caught_up_at".into(), json!(model.model_caught_up_at));
        object.insert("model_verdict".into(), json!(model.model_verdict));
        object.insert(
            "model_verdict_reason".into(),
            json!(model.model_verdict_reason),
        );
        object.insert(
            "model_caught_up_roots".into(),
            json!(model.model_caught_up_roots),
        );
        object.insert(
            "model_chasing_roots".into(),
            json!(model.model_chasing_roots),
        );
        object.insert("model_dead_roots".into(), json!(model.model_dead_roots));
        object.insert("model_lazy_roots".into(), json!(model.model_lazy_roots));
    }
}

pub fn awaiting_manual_initialization_of(
    row: &serde_json::Map<String, Value>,
    auto_initialize_new_dbnums: bool,
) -> bool {
    !automatic_discovery_admits(
        row.get("db_type").and_then(Value::as_str).unwrap_or_default(),
        row.get("initialized").and_then(Value::as_bool) != Some(false),
        auto_initialize_new_dbnums,
        false,
    ) && row.get("excluded").and_then(Value::as_bool) != Some(true)
        && row.get("not_in_project").and_then(Value::as_bool) != Some(true)
}

pub fn annotate_exclusion(rows: &mut [Value], exclusion_of: impl Fn(&str, u32) -> Option<Exclusion>) {
    for row in rows.iter_mut() {
        let Some(object) = row.as_object_mut() else {
            continue;
        };
        let Some(dbnum) = object
            .get("dbnum")
            .and_then(Value::as_u64)
            .and_then(|dbnum| u32::try_from(dbnum).ok())
        else {
            continue;
        };
        let exclusion = exclusion_of(
            object
                .get("db_type")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            dbnum,
        );
        object.insert("excluded".into(), json!(exclusion.is_some()));
        object.insert(
            "excluded_reason".into(),
            json!(exclusion.as_ref().map(|exclusion| exclusion.reason)),
        );
        object.insert(
            "excluded_detail".into(),
            json!(exclusion.map(|exclusion| exclusion.detail)),
        );
    }
}

async fn query_dbnum_cache_and_dependency_meta()
-> (HashMap<i64, (u64, u64)>, HashMap<i64, (u64, u64)>) {
    let mut cache_meta = HashMap::<i64, (u64, u64)>::new();
    let mut dependency_meta = HashMap::<i64, (u64, u64)>::new();
    if let Ok(mut response) = aios_core::SUL_DB
        .query(
            "SELECT dbnum, count() AS cached_pe_rows FROM pe WHERE !deleted GROUP BY dbnum;\n\
             SELECT dbnum, cache_epoch FROM read_through_cache;\n\
             SELECT dbnum, sesno, rows FROM cata_dependency_state;",
        )
        .await
        .and_then(|response| response.check())
    {
        let states: Vec<Value> = response.take(2).unwrap_or_default();
        for row in states {
            if let Some(dbnum) = row.get("dbnum").and_then(Value::as_i64) {
                dependency_meta.insert(
                    dbnum,
                    (
                        row.get("sesno").and_then(Value::as_u64).unwrap_or_default(),
                        row.get("rows").and_then(Value::as_u64).unwrap_or_default(),
                    ),
                );
            }
        }
        let counts: Vec<Value> = response.take(0).unwrap_or_default();
        for row in counts {
            if let (Some(dbnum), Some(count)) = (
                row.get("dbnum").and_then(Value::as_i64),
                row.get("cached_pe_rows").and_then(Value::as_u64),
            ) {
                cache_meta.entry(dbnum).or_default().1 = count;
            }
        }
        let epochs: Vec<Value> = response.take(1).unwrap_or_default();
        for row in epochs {
            if let (Some(dbnum), Some(epoch)) = (
                row.get("dbnum").and_then(Value::as_i64),
                row.get("cache_epoch").and_then(Value::as_u64),
            ) {
                cache_meta.entry(dbnum).or_default().0 = epoch;
            }
        }
    }
    (cache_meta, dependency_meta)
}

/// 装配无身份参数的轻量引导 `GET /api/v1/dbnums?summary=true` 视图。
pub async fn collect_bootstrap_dbnums(
    mgr: &AiosDBManager,
    direct_tree: Arc<DirectTreeService>,
    project: &str,
    mdb: &str,
) -> anyhow::Result<Value> {
    let (skeleton, mut dbnums) = tokio::task::spawn_blocking(move || {
        let skeleton = direct_tree.metadata()?;
        let mut dbnums = skeleton_dbnums_with_sizes(skeleton.databases(), |database| {
            skeleton.file_size_of(database.dbnum)
        });
        annotate_ref0s(&mut dbnums, |dbnum| skeleton.ref0s_of(dbnum));
        Ok::<_, anyhow::Error>((skeleton, dbnums))
    })
    .await
    .map_err(|error| anyhow::anyhow!("skeleton dbnums task failed: {error}"))??;

    let mut warnings = skeleton.problems().to_vec();
    let data_face = crate::options::data_face();
    if !data_face.is_read_through() {
        let desi_dbnums = dbnums
            .iter()
            .filter(|row| {
                row.get("db_type")
                    .and_then(Value::as_str)
                    .is_some_and(|db_type| db_type.eq_ignore_ascii_case("DESI"))
            })
            .filter_map(|row| row.get("dbnum").and_then(Value::as_u64))
            .filter_map(|dbnum| u32::try_from(dbnum).ok())
            .collect();
        match crate::runtime_exec::dbnum_consistency::observations_for_all(
            &aios_core::SUL_DB,
            &desi_dbnums,
        )
        .await
        {
            Ok(observations) => annotate_skeleton_status(&mut dbnums, &observations),
            Err(error) => warnings.push(format!(
                "读不到两枚水位与模型判决（库一致性读取失败），本次不报库状态\
                 ——这是取数失败，不是「未初始化」: {error:#}"
            )),
        }
    }
    if !data_face.is_read_through() {
        let requests=crate::runtime_exec::model_rebuild::views().await.unwrap_or_else(|error|{
            warnings.push(format!("读取模型重建请求失败: {error:#}"));
            Default::default()
        });
        for row in &mut dbnums {
            let Some(n)=row["dbnum"].as_u64().and_then(|n|u32::try_from(n).ok()) else {continue};
            if let Some(request)=requests.get(&n) {
                row["rebuild_request"]=request.clone();
            }
            if let Some(reason)=crate::room::pending::reason(n) {
                row["room_pending_reason"]=reason.into();
                row["room_alignment"]=json!({"current":false,"generation":null,
                    "resident_generation":crate::room::resident::resident_room_generation()});
            }
        }
    }
    if data_face.is_read_through() {
        annotate_exclusion(&mut dbnums, |_, _| None);
    } else {
        match crate::runtime_exec::manual_update::ManualUpdateService::new(mgr)
            .update_scope(Some(mdb))
            .await
        {
            Ok(scope) => annotate_exclusion(&mut dbnums, |db_type, dbnum| {
                crate::runtime_exec::manual_update::ManualUpdateService::new(mgr)
                    .exclusion(&scope, project, db_type, dbnum)
            }),
            Err(error) => warnings.push(format!(
                "解不出本期执行范围，本次不报 excluded——这是取数失败，不是「没被排除」: {error:#}"
            )),
        }
    }
    annotate_model_source(&mut dbnums, data_face, |dbnum| {
        mgr.increment.tasks().has_running_data_batch_for(dbnum)
    });
    Ok(json!({
        "dbnums": dbnums,
        "warnings": warnings,
        "data_face": data_face.as_str(),
        "snapshot_epoch": skeleton.epoch(),
        "summary": true,
    }))
}

/// 装配 read-through 形态带身份参数的冷库清单视图。
pub async fn collect_cold_read_through_dbnums(
    direct_tree: Arc<DirectTreeService>,
) -> anyhow::Result<Value> {
    let (skeleton, dbnums) = tokio::task::spawn_blocking(move || {
        let skeleton = direct_tree.metadata()?;
        let mut dbnums = Vec::new();
        append_cold_read_through_dbnums_with_sizes(&mut dbnums, skeleton.databases(), |database| {
            skeleton.file_size_of(database.dbnum)
        });
        annotate_ref0s(&mut dbnums, |dbnum| skeleton.ref0s_of(dbnum));
        Ok::<_, anyhow::Error>((skeleton, dbnums))
    })
    .await
    .map_err(|error| anyhow::anyhow!("cold read-through dbnums task failed: {error}"))??;
    Ok(json!({
        "dbnums": dbnums,
        "warnings": skeleton.problems(),
        "data_face": crate::options::data_face().as_str(),
        "snapshot_epoch": skeleton.epoch(),
    }))
}

/// 装配 ingest 形态带身份参数的完整 `GET /api/v1/dbnums` 状态视图。
pub async fn collect_full_dbnums(
    mgr: &AiosDBManager,
    project: &str,
    mdb: &str,
) -> anyhow::Result<Value> {
    let report = crate::runtime_exec::manual_update::ManualUpdateService::new(mgr)
        .dbnum_statuses(project, Some(mdb))
        .await?;
    let mut dbnums = serde_json::to_value(&report.dbnums)?;
    let (cache_meta, dependency_meta) = query_dbnum_cache_and_dependency_meta().await;
    let data_face = crate::options::data_face();
    let auto_init = crate::options::auto_initialize_new_dbnums();
    if let Some(rows) = dbnums.as_array_mut() {
        for row in rows.iter_mut() {
            let Some(object) = row.as_object_mut() else {
                continue;
            };
            let dbnum = object
                .get("dbnum")
                .and_then(Value::as_i64)
                .unwrap_or_default();
            let (epoch, count) = cache_meta.get(&dbnum).copied().unwrap_or_default();
            object.insert("cache_epoch".into(), json!(epoch));
            object.insert("cached_pe_rows".into(), json!(count));
            let awaiting = awaiting_manual_initialization_of(object, auto_init);
            object.insert("awaiting_manual_initialization".into(), json!(awaiting));
            if let Some((sesno, dependency_rows)) = dependency_meta.get(&dbnum).copied() {
                object.insert("dependency_rows".into(), json!(dependency_rows));
                object.insert("dependency_sesno".into(), json!(sesno));
            }
        }
        annotate_model_source(rows, data_face, |dbnum| {
            mgr.increment.tasks().has_running_data_batch_for(dbnum)
        });
        if let Some(skeleton) = crate::e3d_direct::mdb_memory_store::get(project, mdb) {
            annotate_ref0s(rows, |dbnum| skeleton.ref0s_of(dbnum));
        }
    }
    // 仅完整查询提供。不能把扫描到的文件或已初始化子集当作已登记范围。
    let name = aios_core::helper::to_e3d_name(mdb);
    let mirror_scope = crate::e3d_direct::mdb_membership::get(project, name.as_ref())
        .filter(|membership| membership.declaration_complete())
        .map(|membership| {
            let expected = membership.element_databases().map(|db| db.dbnum)
                .chain(crate::options::extra_element_dbnums().iter().copied())
                .collect::<std::collections::BTreeSet<_>>();
            json!({"project":project, "mdb":mdb, "dbnums":expected})
        });
    Ok(json!({
        "dbnums": dbnums,
        "warnings": report.warnings,
        "data_face": data_face.as_str(),
        "mirror_scope": mirror_scope,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotate_model_source_and_awaiting_manual_init_match_contract() {
        let mut rows = vec![
            json!({
                "dbnum": 7997,
                "db_type": "DESI",
                "applied_sesno": 12,
                "model_sesno": 12,
                "initialized": false,
                "excluded": false,
                "not_in_project": false,
            }),
            json!({
                "dbnum": 7998,
                "db_type": "DESI",
                "applied_sesno": 12,
                "model_sesno": 10,
                "initialized": false,
                "excluded": true,
                "not_in_project": false,
            }),
        ];
        annotate_model_source(&mut rows, DataFace::Ingest, |_| false);
        assert_eq!(rows[0]["model_source"], "database");
        assert_eq!(rows[1]["model_source"], "memory");
        assert_eq!(rows[1]["model_source_reason"], "model_lagging");
        assert!(awaiting_manual_initialization_of(
            rows[0].as_object().unwrap(),
            false
        ));
        assert!(!awaiting_manual_initialization_of(
            rows[1].as_object().unwrap(),
            false
        ));
    }
}
