//! 按需模型生成作用域执行、落盘冲刷、回执装配与分组生成封装。

use std::sync::Arc;
use std::time::Duration;

use aios_core::pdms_types::{RefU64, RefnoEnum};
use anyhow::Context;
use e3d_io::refno::RefNo;
use serde_json::{Value, json};

use crate::fast_model::e3d_model_service::E3dModelService;
use crate::fast_model::model_memory_store::{ModelMemoryStore, ProjectionScope};
use crate::fast_model::model_types::parse_refno;
use crate::fast_model::model_write_behind::{self, FlushBudget};
use crate::model_domain::direct_tree::{DirectTreeService, GroupGenerationScope};
use crate::model_domain::generation_root::{
    GenerationRoot, configured_delivery_unit_types, refno_from_e3d,
};
use crate::model_domain::group_membership::is_group_noun;
use crate::model_domain::model_read_route::{ModelReadRoute, route_for, scope_memory_only};
use crate::model_domain::model_root_ledger;
use crate::runtime_exec::db_manager_host::AiosDBManager;
use crate::runtime_exec::mesh_purge::MeshPurgeReport;
use crate::runtime_exec::model_records::unresolved_slots_json;
use crate::runtime_exec::on_demand_model::{
    OnDemandModelResult, OnDemandModelStatus, ScopeRootFailure,
};

fn clean_refno_text(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('=')
        .trim_start_matches("pe:")
        .trim_start_matches('=')
        .to_string()
}

/// 等本次真正生成的根（连同房间边）落盘；缓存命中的根不在名单里时直接返回。
pub async fn flush_newly_generated_roots(roots: &[String]) {
    if roots.is_empty() {
        return;
    }
    let generated_refnos: Vec<RefNo> = roots
        .iter()
        .filter_map(|root| parse_refno(&clean_refno_text(root)).ok())
        .collect();
    if generated_refnos.is_empty() {
        return;
    }
    let _ = model_write_behind::flush_roots(
        &generated_refnos,
        FlushBudget {
            max_attempts_per_root: 3,
            deadline: Duration::from_secs(10),
        },
    )
    .await;
}

/// 解析一批生成根在投影中对应的源会话号（与输入等长）。
pub fn generation_root_sesnos(
    roots: &[String],
    lookup: impl FnOnce(&[RefNo]) -> Vec<Option<u32>>,
) -> Vec<Option<u32>> {
    let parsed: Vec<Option<RefNo>> = roots
        .iter()
        .map(|root| parse_refno(&clean_refno_text(root)).ok())
        .collect();
    let known: Vec<RefNo> = parsed.iter().flatten().copied().collect();
    let mut sesnos = lookup(&known).into_iter();
    parsed
        .into_iter()
        .map(|root| root.and_then(|_| sesnos.next().flatten()))
        .collect()
}

pub fn current_generation_root_sesnos(roots: &[String]) -> Vec<Option<u32>> {
    generation_root_sesnos(roots, |known| {
        ModelMemoryStore::global().receipt_sesnos(ProjectionScope::Current, known)
    })
}

/// `/model/generate` 回执上单根的发布状态摘要（投影 ACK + 进程内根账本）。
pub fn publication_state_of(generation_root: &str, model_available: bool) -> Value {
    let mut summary = json!({ "root_refno": generation_root });
    let parsed = parse_refno(&clean_refno_text(generation_root)).ok();
    let store = ModelMemoryStore::global();
    let projection = parsed.and_then(|root| {
        let receipt = store.receipt(ProjectionScope::Current, root)?;
        let acked = store
            .publication_ack(ProjectionScope::Current, root)
            .is_some();
        Some((receipt, acked))
    });
    let ledger = parsed.and_then(|root| model_root_ledger::entry(root.dbno(), refno_from_e3d(root)));
    let fallback = if model_available { "ready" } else { "empty" };
    let publication_status = match (&projection, &ledger) {
        (Some((_, true)), _) => "ready",
        (Some((_, false)), _) => "stale",
        (None, Some(entry)) if !entry.is_settled() => "stale",
        _ => fallback,
    };
    if let Some(object) = summary.as_object_mut() {
        object.insert("publication_status".into(), json!(publication_status));
        if let Some((receipt, _)) = &projection {
            object.insert("source_sesno".into(), json!(receipt.source_sesno));
            object.insert("published_via".into(), json!(receipt.published_via));
            object.insert(
                "published_geometry_count".into(),
                json!(receipt.geometry_count),
            );
            object.insert(
                "published_line_count".into(),
                json!(receipt.published_line_count),
            );
        }
        if let Some(entry) = &ledger {
            object.insert("status".into(), json!(entry.status_label()));
            if let Some(error) = entry.error() {
                object.insert("last_error".into(), json!(error));
            }
        }
    }
    summary
}

pub fn append_publication_state(payload: &mut Value, generation_root: &str) -> anyhow::Result<()> {
    let object = payload
        .as_object_mut()
        .context("model generate response is not an object")?;
    let model_available = object
        .get("model_available")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let summary = publication_state_of(generation_root, model_available);
    if let Some(error) = summary.get("last_error").cloned() {
        object.insert("last_error".into(), error);
    }
    object.insert(
        "publication_status".into(),
        summary["publication_status"].clone(),
    );
    object.insert("root_summaries".into(), json!([summary]));
    Ok(())
}

/// 统一在响应体上写入网格清理回执格与日志。
pub fn annotate_geometry_purge(
    object: &mut serde_json::Map<String, Value>,
    purge: &MeshPurgeReport,
    what: &str,
) {
    object.insert("mesh_files_removed".into(), json!(purge.removed));
    object.insert("mesh_files_absent".into(), json!(purge.absent));
    object.insert("mesh_files_failed".into(), json!(purge.failed.len()));
    object.insert("inst_geo_removed".into(), json!(purge.inst_geo_removed));
    log::info!("{what}：{}", purge.note());
    for (mesh_id, reason) in &purge.failed {
        log::warn!("{what}：网格 {mesh_id} 删除失败（{reason}）");
    }
}

pub async fn is_group_refno(tree: Arc<DirectTreeService>, refno: RefU64) -> bool {
    tokio::task::spawn_blocking(move || {
        tree.noun_of(refno)
            .is_ok_and(|noun| is_group_noun(&noun))
    })
    .await
    .unwrap_or(false)
}

pub async fn resolve_scope_route(refno_text: &str) -> anyhow::Result<Option<ModelReadRoute>> {
    let Ok(dbnum) = E3dModelService::dbnum_for_roots(&[refno_text.to_string()]).await else {
        return Ok(None);
    };
    Ok(Some(route_for(dbnum).await?))
}

pub async fn resolve_subtree_generation_roots(
    tree: Arc<DirectTreeService>,
    root: RefU64,
) -> anyhow::Result<Vec<GenerationRoot>> {
    tokio::task::spawn_blocking(move || {
        let unit_types = configured_delivery_unit_types();
        tree.generation_roots_in_subtree(root, &unit_types)
    })
    .await
    .map_err(|error| anyhow::anyhow!("direct generation-root task failed: {error}"))?
}

/// 统一单/分组作用域按需生成并冲刷本次实际生成的根（HTTP 与 Python 共用）。
pub async fn execute_scoped_generate(
    mgr: Arc<AiosDBManager>,
    refno: RefnoEnum,
    roots: Vec<GenerationRoot>,
    force: bool,
    memory_only_dbnum: Option<u32>,
) -> anyhow::Result<OnDemandModelResult> {
    let run = async move {
        let result = crate::runtime_exec::on_demand_model::OnDemandModelService::new(&mgr)
            .ensure_model_scope_generated_from_roots(refno, roots, force)
            .await?;
        flush_newly_generated_roots(&result.generated_root_refnos).await;
        Ok(result)
    };
    match memory_only_dbnum {
        Some(dbnum) => scope_memory_only(dbnum, run).await,
        None => run.await,
    }
}

/// 分组 generate 逐批累计的统计。
pub struct GroupGenerateTally {
    pub model_instance_count: usize,
    pub generated_instance_count: usize,
    pub cached_root_count: usize,
    pub generated_root_count: usize,
    pub failed_roots: Vec<ScopeRootFailure>,
}

pub fn group_route_entry(route: &ModelReadRoute, batch_roots: &[GenerationRoot]) -> Value {
    json!({
        "dbnum": route.dbnum,
        "model_source": route.source.as_str(),
        "model_source_reason": route.reason.map(|reason| reason.as_str()),
        "durable": route.is_database(),
        "generation_roots": batch_roots
            .iter()
            .map(|root| root.root.to_pdms_str())
            .collect::<Vec<_>>(),
    })
}

pub fn group_generate_receipt(
    requested: &str,
    noun: String,
    scope: &GroupGenerationScope,
    tally: GroupGenerateTally,
    routed: &[(ModelReadRoute, Vec<GenerationRoot>)],
    routes: Vec<Value>,
) -> anyhow::Result<Value> {
    let model_available = tally.model_instance_count > 0;
    let status = if !model_available {
        OnDemandModelStatus::NoRenderableGeometry
    } else if tally.generated_root_count > 0 {
        OnDemandModelStatus::Generated
    } else {
        OnDemandModelStatus::AlreadyAvailable
    };
    let result = OnDemandModelResult {
        requested_refno: requested.to_string(),
        generation_root: requested.to_string(),
        generation_root_noun: noun,
        status,
        model_available,
        model_instance_count: tally.model_instance_count,
        generated_instance_count: tally.generated_instance_count,
        generation_root_count: scope.roots.len(),
        generation_roots: scope
            .roots
            .iter()
            .map(|root| root.root.to_pdms_str())
            .collect(),
        cached_root_count: tally.cached_root_count,
        generated_root_count: tally.generated_root_count,
        generated_root_refnos: Vec::new(),
        failed_root_count: tally.failed_roots.len(),
        failed_roots: tally.failed_roots,
    };
    let mut payload = serde_json::to_value(&result)?;
    let object = payload
        .as_object_mut()
        .context("model generate response is not an object")?;
    let single = match routed {
        [(route, _)] => Some(*route),
        _ => None,
    };
    object.insert(
        "dbnum".into(),
        json!(single.as_ref().map(|route| route.dbnum)),
    );
    object.insert(
        "model_source".into(),
        json!(single.as_ref().map(|route| route.source.as_str())),
    );
    object.insert(
        "model_source_reason".into(),
        json!(
            single
                .as_ref()
                .and_then(|route| route.reason.map(|reason| reason.as_str()))
        ),
    );
    object.insert(
        "durable".into(),
        json!(!routed.is_empty() && routed.iter().all(|(route, _)| route.is_database())),
    );
    object.insert("scope_kind".into(), json!("group"));
    object.insert(
        "scope_refnos".into(),
        json!(
            scope
                .members
                .iter()
                .map(|member| RefnoEnum::from(*member).to_pdms_str())
                .collect::<Vec<_>>()
        ),
    );
    object.insert("unresolved_count".into(), json!(scope.unresolved.len()));
    if !scope.unresolved.is_empty() {
        object.insert(
            "unresolved".into(),
            Value::Array(unresolved_slots_json(&scope.unresolved)),
        );
    }
    object.insert("routes".into(), json!(routes));
    object.insert(
        "publication_status".into(),
        json!(if model_available { "ready" } else { "empty" }),
    );
    Ok(payload)
}

/// 统一为单作用域按需生成响应补充会话、路由、读透/内存发布状态与镜像诊断字段。
pub fn enrich_single_generate_payload(
    payload: &mut Value,
    result: &OnDemandModelResult,
    route: Option<ModelReadRoute>,
    memory_only_dbnum: Option<u32>,
    snapshot_epoch: u64,
    mirror: Option<Value>,
) -> anyhow::Result<()> {
    if let Some(object) = payload.as_object_mut() {
        object.insert(
            "generation_root_sesnos".into(),
            json!(current_generation_root_sesnos(&result.generation_roots)),
        );
    }
    if let Some(route) = route {
        let object = payload
            .as_object_mut()
            .context("model generate response is not an object")?;
        object.insert("dbnum".into(), json!(route.dbnum));
        object.insert("model_source".into(), json!(route.source.as_str()));
        object.insert(
            "model_source_reason".into(),
            json!(route.reason.map(|reason| reason.as_str())),
        );
        object.insert("durable".into(), json!(route.is_database()));
    }
    if crate::options::data_face().is_read_through() {
        let object = payload
            .as_object_mut()
            .context("model generate response is not an object")?;
        object.insert("generation_roots".into(), json!(result.generation_roots));
        object.insert("snapshot_epoch".into(), json!(snapshot_epoch));
        object.insert(
            "publication_status".into(),
            json!(if result.model_available {
                "ready"
            } else {
                "empty"
            }),
        );
        if let Some(mirror) = mirror {
            object.insert("mirror".into(), mirror);
        }
    } else if memory_only_dbnum.is_some() {
        let object = payload
            .as_object_mut()
            .context("model generate response is not an object")?;
        object.insert("generation_roots".into(), json!(result.generation_roots));
        object.insert(
            "publication_status".into(),
            json!(if result.model_available {
                "ready"
            } else {
                "empty"
            }),
        );
    } else {
        append_publication_state(payload, &result.generation_root)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_domain::generation_root::GenerationRootKind;
    use crate::model_domain::group_membership::{UnresolvedReason, UnresolvedSlot};
    use crate::model_domain::model_read_route::{MemoryReason, ModelReadSource};

    #[test]
    fn generation_root_sesnos_handles_pe_prefixes_and_invalid_items() {
        let roots = vec![
            "24383/10".to_string(),
            "bad-refno".to_string(),
            "=24383/20".to_string(),
            "pe:24383_30".to_string(),
        ];
        let mut seen = Vec::new();
        let sesnos = generation_root_sesnos(&roots, |known| {
            seen.extend_from_slice(known);
            vec![Some(11), None, Some(33)]
        });
        assert_eq!(seen, vec![RefNo::new(24383, 10), RefNo::new(24383, 20), RefNo::new(24383, 30)]);
        assert_eq!(sesnos, vec![Some(11), None, None, Some(33)]);
    }

    #[test]
    fn publication_state_falls_back_when_no_projection_or_ledger() {
        let ready = publication_state_of("99999/1", true);
        assert_eq!(ready["publication_status"], "ready");
        let empty = publication_state_of("99999/1", false);
        assert_eq!(empty["publication_status"], "empty");
    }

    #[test]
    fn group_generate_receipt_marks_routes_and_unresolved_slots() {
        let scope = GroupGenerationScope {
            members: vec![RefU64::from_two_nums(24383, 1)],
            roots: vec![GenerationRoot {
                root: RefnoEnum::from("24383/10"),
                noun: "BRAN".to_string(),
                name: String::new(),
                kind: GenerationRootKind::DeliveryUnit,
            }],
            unresolved: vec![UnresolvedSlot {
                via: RefU64::from_two_nums(24383, 2),
                target: None,
                reason: UnresolvedReason::GroupEmpty,
            }],
        };
        let route = ModelReadRoute {
            dbnum: 7997,
            source: ModelReadSource::Memory,
            reason: Some(MemoryReason::ModelLagging),
        };
        let routed = vec![(route, scope.roots.clone())];
        let routes = vec![group_route_entry(&route, &scope.roots)];
        let receipt = group_generate_receipt(
            "2/1",
            "GPSET".into(),
            &scope,
            GroupGenerateTally {
                model_instance_count: 5,
                generated_instance_count: 2,
                cached_root_count: 0,
                generated_root_count: 1,
                failed_roots: Vec::new(),
            },
            &routed,
            routes,
        )
        .expect("receipt builds");
        assert_eq!(receipt["scope_kind"], "group");
        assert_eq!(receipt["publication_status"], "ready");
        assert_eq!(receipt["unresolved_count"], 1);
        assert_eq!(receipt["dbnum"], 7997);
    }
}
