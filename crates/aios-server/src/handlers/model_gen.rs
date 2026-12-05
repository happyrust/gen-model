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

#[derive(Debug, Deserialize)]
pub struct DeleteModelSubtreeReq {
    pub refno: String,
    #[serde(default)]
    pub confirm: Option<String>,
    /// 清理模型确认框上「一并删除网格文件」那一格（2026-10-22）：产物行删完之后，把这片范围
    /// 引用过的内容寻址几何（`inst_geo` 行 + `.mesh`）也清掉，靠重新生成写回（单位几何除外，见
    /// `mesh_purge`）。默认 `false`——老客户端只说「清理产物」。
    #[serde(default)]
    pub purge_meshes: bool,
    #[serde(flatten)]
    pub identity: ProjectReq,
}

/// DELETE /api/v1/model/subtree — delete generated data below exactly one refno（spec §4.5.1；
/// plant-ui 右键「清理模型」）。
///
/// 与 `/model/generate` 的 `force = true` 共用**同一份**清理 `AiosDBManager::clear_model_scope`
/// （2026-10-10 清理模型计划 G1）：此前这里直调摄入形态的 `delete_model_subtree`，既不按
/// `model_read_route` 路由（Memory 路由的库——初始化未落 / 读透——会撞初始化门或删到 durable 库那边，
/// 而同一库上 `force = true` 清的是进程内投影），读透分支也不先对范围内生成根 try-lock（spec 写的
/// 「范围内有根正在生成回 409」在读透不成立）。现在路由段照 `model_generate`：解出所属库 →
/// 非 Database 进「只写内存」作用域；范围内生成根由 e3d-io 骨架给，只用来拿锁。
pub async fn model_delete_subtree(
    State(state): State<AppState>,
    Query(query): Query<DeleteModelSubtreeReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &query.identity)?;
    if query.confirm.as_deref() != Some(query.refno.as_str()) {
        return Err(ApiError::bad_request(format!(
            "confirm must equal refno: confirm={:?}, refno={}",
            query.confirm, query.refno
        )));
    }
    let Ok(refu) = RefU64::from_str(&query.refno) else {
        return Err(ApiError::bad_request(format!(
            "refno 格式非法（应为 a/b，如 24381/100677）: {}",
            query.refno
        )));
    };
    let refno = RefnoEnum::from(refu);
    if requested_is_group(&state, refu).await {
        return Err(ApiError::group_scope(format!(
            "{} 是分组（GPWL / GPSET）：分组只登记成员、不拥有模型，清理请对成员或它们的主链节点做",
            query.refno
        )));
    }
    // 读路由（与 `model_generate` 同一段）：解不出所属库就不路由，交给清理路径报它该报的错。
    let route = match aios_database::fast_model::e3d_model_service::E3dModelService::dbnum_for_roots(
        std::slice::from_ref(&query.refno),
    )
    .await
    {
        Ok(dbnum) => Some(
            aios_database::data_interface::model_read_route::route_for(dbnum)
                .await
                .map_err(ApiError::from_domain)?,
        ),
        Err(_) => None,
    };
    let memory_only_dbnum = route
        .filter(|route| !route.is_database())
        .map(|route| route.dbnum);
    if let Some(dbnum) = memory_only_dbnum
        && let Some(task) = aios_database::data_interface::task_registry::TaskRegistry::global()
            .active_dbnum_model_ensure(dbnum)
    {
        return Err(ApiError::conflict(format!(
            "dbnum={dbnum} 已有整库模型任务 {} 在运行；范围清理不与它并发写同一库",
            task.task_id
        )));
    }
    let mgr = state.mgr.clone();
    let direct_tree = state.direct_tree.clone();
    // 「一并删除网格文件」那一格只是一个开关：收键 / 删行 / 删几何的先后都在 `clear_model_scope`
    // 里（spec §4.5.1；`mesh_purge` 模块文档），handler 自己不收键、不删文件。
    let geometry = aios_database::data_interface::mesh_purge::ClearGeometry::from_flag(query.purge_meshes);
    let clear = async move {
        let tree = direct_tree.get().await?;
        let lookup = tree.clone();
        let root = refno.refno();
        let unit_types = aios_database::data_interface::generation_root::configured_delivery_unit_types();
        let roots = tokio::task::spawn_blocking(move || {
            tree.generation_roots_in_subtree(root, &unit_types)
        })
        .await
        .map_err(|error| anyhow::anyhow!("direct generation-root task failed: {error}"))??;
        let purge = mgr.clear_model_scope(refno, &roots, geometry).await?;
        // 清理模型 = 这片范围不要模型：它覆盖的强制重生成留痕一并撤掉，启动续跑别把它生成回来。
        aios_database::data_interface::model_scope_regen::discard_covered_by(refno, lookup).await;
        anyhow::Ok(purge)
    };
    let purge = match memory_only_dbnum {
        Some(dbnum) => {
            aios_database::data_interface::model_read_route::scope_memory_only(dbnum, clear).await
        }
        None => clear.await,
    }
    .map_err(ensure_error)?;
    let mut payload = json!({
        "requested_refno": refno.to_pdms_str(),
        "scope": "exact_subtree",
        "status": "deleted",
    });
    if let Some(purge) = &purge
        && let Some(object) = payload.as_object_mut()
    {
        annotate_geometry_purge(object, purge, "清理模型");
    }
    if let Some(route) = route
        && let Some(object) = payload.as_object_mut()
    {
        // 回执说清清的是哪一面：`memory` = 只清了进程内投影（读透另进 spool 墓碑），`database` = 库 + 投影 + 账本。
        object.insert("dbnum".into(), json!(route.dbnum));
        object.insert("model_source".into(), json!(route.source.as_str()));
        object.insert(
            "model_source_reason".into(),
            json!(route.reason.map(|reason| reason.as_str())),
        );
    }
    Ok(Json(payload))
}

/// 「一并删除网格文件」的回执格（spec §4.5.1 / §4.5.1D）：`mesh_files_removed` / `_absent` / `_failed`
/// 与 `inst_geo_removed`；不勾时这几格不出现。账进一条 info，删失败的逐条 `log::warn!`。
pub(crate) fn annotate_geometry_purge(
    object: &mut serde_json::Map<String, Value>,
    purge: &aios_database::data_interface::mesh_purge::MeshPurgeReport,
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

#[derive(Debug, Deserialize)]
pub struct EnsureModelReq {
    pub refno: String,
    /// 人明确要求重生成时置 true（plant-ui 右键「重新生成模型」就是 `force = true`，ADR-0030 D2）：
    /// **先删后生成**——先把请求子树下已发布的产物全部清掉，再逐根重新发布（2026-10-10 定，
    /// `AiosDBManager::clear_model_scope`，与 `DELETE /model/subtree` 同一份清理）。不传时凭证当前的根直接回 `AlreadyAvailable`，
    /// 不把生成再跑一遍。显示从 2026-10-09 起不再调这条接口（只按祖先查 `/model/records`，ADR-086 D1）。
    #[serde(default)]
    pub force: bool,
    #[serde(flatten)]
    pub identity: ProjectReq,
}

pub(crate) async fn await_background_without_cancelling<F, T>(
    timeout: Duration,
    future: F,
) -> Result<Result<T, tokio::task::JoinError>, tokio::time::error::Elapsed>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let mut task = tokio::spawn(future);
    match tokio::time::timeout(timeout, &mut task).await {
        Ok(result) => Ok(result),
        Err(elapsed) => {
            tokio::spawn(async move {
                if let Err(error) = task.await {
                    log::error!("按需生成后台任务异常结束: {error}");
                }
            });
            Err(elapsed)
        }
    }
}

/// POST /api/v1/model/ensure — `/api/v1/model/generate` 的旧名（ADR-086 D4）：同一 handler、同一请求体、同一回执，
/// 只多打一行 deprecated。留一个版本给还在调旧名的客户端（plant3d-web 的 e2e 钉着这条路径），下一版删。
pub async fn model_ensure(
    state: State<AppState>,
    req: Json<EnsureModelReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // 走控制台（与 `[http.model.generate]` 诊断行、启动的 `***` 点名同一条路）：`tracing` 在服务进程里
    // 没有订阅者，`log` 在 read-through 形态下也没装日志器——2026-10-09 本机实测两者都打了等于没打。
    println!(
        "*** deprecated: POST /api/v1/model/ensure is an alias of /api/v1/model/generate and will be removed next \
         version (refno={}) ***",
        req.refno
    );
    model_generate(state, req).await
}

/// 等本次真正生成的根（连同房间边）落盘。缓存命中的根不在名单里，直接返回。
pub(crate) async fn flush_newly_generated_roots(roots: &[String]) {
    if roots.is_empty() {
        return;
    }
    let generated_refnos: Vec<e3d_io::refno::RefNo> = roots
        .iter()
        .filter_map(|root| aios_database::fast_model::e3d_model_service::parse_refno(root).ok())
        .collect();
    if generated_refnos.is_empty() {
        return;
    }
    let _ = aios_database::fast_model::model_write_behind::flush_roots(
        &generated_refnos,
        aios_database::fast_model::model_write_behind::FlushBudget {
            max_attempts_per_root: 3,
            deadline: Duration::from_secs(10),
        },
    )
    .await;
}

/// POST /api/v1/model/generate — 对节点范围内全部生成根生成最新模型（同步，spec §4.5；旧名 `/model/ensure`，ADR-086 D4）。
/// 服务端自己解根、判新旧（`force = false` 时凭证当前的根直接命中）、删旧、重算；客户端只说「生成这个范围」。
pub async fn model_generate(
    State(state): State<AppState>,
    Json(req): Json<EnsureModelReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut diagnostic = aios_database::process_diagnostics::Operation::begin(
        "http.model.generate",
        format!("refno={} force={}", req.refno, req.force),
    );
    resolve_identity(&state, &req.identity)?;
    let Ok(refu) = RefU64::from_str(&req.refno) else {
        return Err(ApiError::bad_request(format!(
            "refno 格式非法（应为 a/b，如 24381/100677）: {}",
            req.refno
        )));
    };
    let refno = RefnoEnum::from(refu);
    if requested_is_group(&state, refu).await {
        if req.force {
            return Err(ApiError::group_scope(format!(
                "{} 是分组（GPWL / GPSET）：重新生成要先清理，分组不拥有模型、不做清理；请对成员或它们的主链节点重新生成",
                req.refno
            )));
        }
        let outcome = generate_group_scope(&state, refno).await;
        diagnostic.finish(format!("group refno={} ok={}", req.refno, outcome.is_ok()));
        return outcome.map(Json);
    }
    // 模型取数源路由（plan 2026-09-06 §8 R1/R2）：这个 refno 所属的库在 rocksdb 里准备好了没有。
    // 没准备好（基线未落 / 初始化发布 run 在飞）就整段按需生成进「只写内存」作用域——不等队列、
    // 不进数据批次队列、不盖水位，投影由 `/model/records` 供数。「只写内存」说的是读源：外部持久层下
    // 这些根照样经写后台落库（2026-11-11 用户定：基线没落的库，按需生成的结果也会写进库；之后由初始化入口
    // 清掉重建，`model_read_route` 模块文档）。回执里的 `durable = false` 说的是读者不能指望重启后还读得到，
    // 不是库里没有行。解不出所属库（不在 MDB）就不路由，交给下面的正常路径报它该报的错。
    let route = match aios_database::fast_model::e3d_model_service::E3dModelService::dbnum_for_roots(
        std::slice::from_ref(&req.refno),
    )
    .await
    {
        Ok(dbnum) => Some(
            aios_database::data_interface::model_read_route::route_for(dbnum)
                .await
                .map_err(ApiError::from_domain)?,
        ),
        Err(_) => None,
    };
    let memory_only_dbnum = route
        .filter(|route| !route.is_database())
        .map(|route| route.dbnum);
    // 房间参照不在这里对齐：缓存命中不生成，付文件版本探针会把
    // `generate_cached_ms` 抬过回归线。真正生成前由
    // `align_room_reference_before_generate` 对齐，换代时同样立刻扫房间债。
    require_room_resident_ready()?;
    if let Some(dbnum) = memory_only_dbnum
        && let Some(task) = aios_database::data_interface::task_registry::TaskRegistry::global()
            .active_dbnum_model_ensure(dbnum)
    {
        return Err(ApiError::conflict(format!(
            "dbnum={dbnum} 已有整库模型任务 {} 在运行；单根 generate 不与它并发写同一库",
            task.task_id
        )));
    }
    let mgr = state.mgr.clone();
    let force = req.force;
    let worker_refno = req.refno.clone();
    let direct_tree = state.direct_tree.clone();
    let task_result = await_background_without_cancelling(Duration::from_secs(120), async move {
        let mut worker_log = aios_database::process_diagnostics::Operation::begin(
            "model.worker.begin",
            format!("refno={worker_refno} dbnum={memory_only_dbnum:?} force={force}"),
        );
        let generate = async move {
            let mut root_log = aios_database::process_diagnostics::Operation::begin(
                "model.roots.begin",
                format!("refno={refno}"),
            );
            // 范围下的生成根由 e3d-io 骨架给（唯一路：legacy 那条经 SurrealDB `pe` 子树上溯的
            // `ensure_model_scope_generated` 随 db 读路由于 2026-09-08 退役）。
            let tree = direct_tree.get().await?;
            let root = refno.refno();
            let unit_types =
                aios_database::data_interface::generation_root::configured_delivery_unit_types();
            let roots = tokio::task::spawn_blocking(move || {
                tree.generation_roots_in_subtree(root, &unit_types)
            })
            .await
            .map_err(|error| anyhow::anyhow!("direct generation-root task failed: {error}"))??;
            root_log.finish(format!("refno={refno} generation_roots={}", roots.len()));
            let result = mgr
                .ensure_model_scope_generated_from_roots(refno, roots, force)
                .await?;
            flush_newly_generated_roots(&result.generated_root_refnos).await;
            Ok(result)
        };
        let result = match memory_only_dbnum {
            Some(dbnum) => {
                aios_database::data_interface::model_read_route::scope_memory_only(dbnum, generate).await
            }
            None => generate.await,
        };
        if let Err(error) = &result {
            worker_log.finish(format!("failed refno={worker_refno} error={error:#}"));
            log::error!("按需生成后台失败 refno={worker_refno}: {error:#}");
        } else {
            worker_log.finish(format!("success refno={worker_refno}"));
        }
        result
    })
    .await
    .map_err(|_| {
        // 超时不取消后台生成；生成根忙时后续请求会收到 conflict，不会排队。
        ApiError::timeout(format!(
            "按需生成超时(120s)，后台继续执行，请稍后查询状态: {}",
            req.refno
        ))
    })?;
    let result = task_result
        .map_err(|error| {
            diagnostic.finish(format!("worker_join_failed: {error}"));
            ApiError::from_domain(anyhow::anyhow!("按需生成后台任务异常结束: {error}"))
        })?
        .map_err(|error| {
            diagnostic.finish(format!("generation_failed: {error:#}"));
            ensure_error(error)
        })?;
    diagnostic.finish(format!(
        "generated refno={} available={}",
        req.refno, result.model_available
    ));
    let mut payload = serde_json::to_value(&result).map_err(|e| ApiError::from_domain(e.into()))?;
    // 逐根的生成会话（ADR-099 D7，spec §4.5）：与 `generation_roots` 逐项对应。前端拿它记「装的时候是哪一版」，
    // 与节点模型状态读的是同一个字段（投影回执的 `source_sesno`）。
    if let Some(object) = payload.as_object_mut() {
        object.insert(
            "generation_root_sesnos".into(),
            json!(generation_root_sesnos(&result.generation_roots, |roots| {
                aios_database::fast_model::model_memory_store::ModelMemoryStore::global().receipt_sesnos(
                    aios_database::fast_model::model_memory_store::ProjectionScope::Current,
                    roots,
                )
            })),
        );
    }
    if let Some(route) = route {
        let object = payload.as_object_mut().ok_or_else(|| {
            ApiError::from_domain(anyhow::anyhow!("model generate response is not an object"))
        })?;
        // 回执说清这一批模型现在从哪读、活不活得过重启：`durable = false` 的读透档
        // 仍会发布到本进程 kv-mem，只是不跨重启保存。
        object.insert("dbnum".into(), json!(route.dbnum));
        object.insert("model_source".into(), json!(route.source.as_str()));
        object.insert(
            "model_source_reason".into(),
            json!(route.reason.map(|reason| reason.as_str())),
        );
        object.insert("durable".into(), json!(route.is_database()));
    }
    if aios_database::options::data_face().is_read_through() {
        let object = payload.as_object_mut().ok_or_else(|| {
            ApiError::from_domain(anyhow::anyhow!("model generate response is not an object"))
        })?;
        object.insert("generation_roots".into(), json!(result.generation_roots));
        object.insert(
            "snapshot_epoch".into(),
            json!(
                aios_database::data_interface::mdb_memory_store::get(
                    &state.identity.project,
                    &state.identity.mdb,
                )
                .map(|snapshot| snapshot.epoch())
                .unwrap_or_default()
            ),
        );
        object.insert(
            "publication_status".into(),
            json!(if result.model_available {
                "ready"
            } else {
                "empty"
            }),
        );
        object.insert(
            "mirror".into(),
            serde_json::to_value(state.element_attributes.health().await).unwrap_or(Value::Null),
        );
    } else if memory_only_dbnum.is_some() {
        // 只写内存（摄入形态、库未初始化）：`gen_root` 上没有这根的行，发布状态由投影里
        // 有没有可画的东西说话；`/model/records` 会从同一份投影供数。
        let object = payload.as_object_mut().ok_or_else(|| {
            ApiError::from_domain(anyhow::anyhow!("model generate response is not an object"))
        })?;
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
        append_publication_state(&mut payload, &result.generation_root)
            .await
            .map_err(ApiError::from_domain)?;
    }
    Ok(Json(payload))
}

/// `/model/generate` 回执上逐根的生成会话（ADR-099 D7）：与 `roots` 逐项对应、等长；这一根此刻在投影里没有回执
/// （生成失败、或刚被别的请求清掉）、或写法解不出来的记 `None`。`lookup` 交回这批根各自的回执会话
/// （生产是 `ModelMemoryStore::receipt_sesnos`），取数走闭包是为了不依赖进程全局的投影也能测。
pub(crate) fn generation_root_sesnos(
    roots: &[String],
    lookup: impl FnOnce(&[e3d_io::refno::RefNo]) -> Vec<Option<u32>>,
) -> Vec<Option<u32>> {
    let parsed: Vec<Option<e3d_io::refno::RefNo>> = roots
        .iter()
        .map(|root| aios_database::fast_model::e3d_model_service::parse_refno(root).ok())
        .collect();
    let known: Vec<e3d_io::refno::RefNo> = parsed.iter().flatten().copied().collect();
    let mut sesnos = lookup(&known).into_iter();
    parsed
        .into_iter()
        .map(|root| root.and_then(|_| sesnos.next().flatten()))
        .collect()
}

/// `/model/generate` 回执上这根的发布状态（ADR-079：`gen_root` 退役，库里没有逐根的行可问）。
///
/// 来源两处、都在进程内：投影里有这根的落库 ACK 就是 `ready`，有回执没 ACK 是 `stale`（与退役前
/// `gen_root.publication_status` 同一口径）；投影里什么都没有时看进程内账本——失败 / 永久放弃的根
/// 带 `status` 与 `last_error`，账本也没有的按 `model_available` 说 `ready` / `empty`。
/// 逐根的 revision / target 那几格随 `gen_root` 一起退了，回执上不再出现。
pub(crate) fn publication_state_of(generation_root: &str, model_available: bool) -> serde_json::Value {
    use aios_database::fast_model::model_memory_store::{ModelMemoryStore, ProjectionScope};
    let mut summary = serde_json::json!({ "root_refno": generation_root });
    let parsed =
        aios_database::fast_model::e3d_model_service::parse_refno(generation_root.trim_start_matches('='))
            .ok();
    let store = ModelMemoryStore::global();
    let projection = parsed.and_then(|root| {
        let receipt = store.receipt(ProjectionScope::Current, root)?;
        let acked = store
            .publication_ack(ProjectionScope::Current, root)
            .is_some();
        Some((receipt, acked))
    });
    let ledger = parsed.and_then(|root| {
        aios_database::data_interface::model_root_ledger::entry(
            root.dbno(),
            aios_database::data_interface::generation_root::refno_from_e3d(root),
        )
    });
    let fallback = if model_available { "ready" } else { "empty" };
    let publication_status = match (&projection, &ledger) {
        (Some((_, true)), _) => "ready",
        (Some((_, false)), _) => "stale",
        (None, Some(entry)) if !entry.is_settled() => "stale",
        _ => fallback,
    };
    if let Some(object) = summary.as_object_mut() {
        object.insert(
            "publication_status".into(),
            serde_json::json!(publication_status),
        );
        if let Some((receipt, _)) = &projection {
            object.insert(
                "source_sesno".into(),
                serde_json::json!(receipt.source_sesno),
            );
            object.insert(
                "published_via".into(),
                serde_json::json!(receipt.published_via),
            );
            object.insert(
                "published_geometry_count".into(),
                serde_json::json!(receipt.geometry_count),
            );
            object.insert(
                "published_line_count".into(),
                serde_json::json!(receipt.published_line_count),
            );
        }
        if let Some(entry) = &ledger {
            object.insert("status".into(), serde_json::json!(entry.status_label()));
            if let Some(error) = entry.error() {
                object.insert("last_error".into(), serde_json::json!(error));
            }
        }
    }
    summary
}

pub(crate) async fn append_publication_state(
    payload: &mut serde_json::Value,
    generation_root: &str,
) -> anyhow::Result<()> {
    let object = payload
        .as_object_mut()
        .context("model generate response is not an object")?;
    let model_available = object
        .get("model_available")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let summary = publication_state_of(generation_root, model_available);
    if let Some(error) = summary.get("last_error").cloned() {
        object.insert("last_error".into(), error);
    }
    object.insert(
        "publication_status".into(),
        summary["publication_status"].clone(),
    );
    object.insert("root_summaries".into(), serde_json::json!([summary]));
    Ok(())
}

/// 请求的 refno 是不是分组（GPWL / GPSET）。判定是软的：目录或 TYPE 读不到就按「不是」走原路径，
/// 让原路径报它该报的错——分组识别本身不制造新的失败。
pub(crate) async fn requested_is_group(state: &AppState, refno: RefU64) -> bool {
    let Ok(tree) = state.direct_tree.get().await else {
        return false;
    };
    tokio::task::spawn_blocking(move || {
        tree.noun_of(refno)
            .is_ok_and(|noun| aios_database::data_interface::group_membership::is_group_noun(&noun))
    })
    .await
    .unwrap_or(false)
}

/// 分组（GPWL / GPSET）的 `/model/generate`（`force = false`）：分组不拥有模型，生成的是它管到的设计元素的
/// 生成根（`DirectTreeService::group_generation_scope`）。成员可以经 GPREF 跨库，所以按生成根所属的库分批，
/// 每批照单根请求的路由走：库没准备好的进「只写内存」作用域，撞上整库任务回 409。一批失败只把它的根记进
/// `failed_roots`，全部失败才按首错回。空组、成员全解析不出回空范围（`generation_roots: []`），不退回对分组
/// 本身生成——那条路对分组只会报 `container`。
pub(crate) async fn generate_group_scope(
    state: &AppState,
    refno: RefnoEnum,
) -> Result<serde_json::Value, ApiError> {
    use aios_database::data_interface::generation_root::GenerationRoot;
    use aios_database::data_interface::on_demand_model::{ScopeRootFailure, root_failure_is_retryable};

    let requested = refno.to_pdms_str();
    let tree = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let group = refno.refno();
    let (noun, scope, batches, unrouted) =
        tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let unit_types =
                aios_database::data_interface::generation_root::configured_delivery_unit_types();
            let noun = tree.noun_of(group)?;
            let scope = tree
                .group_generation_scope(group, &unit_types)?
                .context("请求的分组展开前已不再是分组")?;
            let mut batches: Vec<(u32, Vec<GenerationRoot>)> = Vec::new();
            let mut unrouted = Vec::new();
            for generation_root in &scope.roots {
                let Some(dbnum) = tree.dbnum_of(generation_root.root.refno()) else {
                    unrouted.push(generation_root.root.to_pdms_str());
                    continue;
                };
                match batches.iter_mut().find(|(batch, _)| *batch == dbnum) {
                    Some((_, roots)) => roots.push(generation_root.clone()),
                    None => batches.push((dbnum, vec![generation_root.clone()])),
                }
            }
            Ok((noun, scope, batches, unrouted))
        })
        .await
        .map_err(|error| {
            ApiError::from_domain(anyhow::anyhow!(
                "group generation-scope task failed: {error}"
            ))
        })?
        .map_err(ApiError::from_domain)?;
    let mut failed_roots: Vec<ScopeRootFailure> = unrouted
        .into_iter()
        .map(|generation_root| ScopeRootFailure {
            generation_root,
            error: "生成根所属的库不在当前 MDB 的库目录里".into(),
            retryable: false,
        })
        .collect();

    if !batches.is_empty() {
        require_room_resident_ready()?;
    }
    let mut routed = Vec::with_capacity(batches.len());
    for (dbnum, batch_roots) in batches {
        let route = aios_database::data_interface::model_read_route::route_for(dbnum)
            .await
            .map_err(ApiError::from_domain)?;
        if !route.is_database()
            && let Some(task) = aios_database::data_interface::task_registry::TaskRegistry::global()
                .active_dbnum_model_ensure(dbnum)
        {
            return Err(ApiError::conflict(format!(
                "dbnum={dbnum} 已有整库模型任务 {} 在运行；分组 generate 不与它并发写同一库",
                task.task_id
            )));
        }
        routed.push((route, batch_roots));
    }

    let outcomes = if routed.is_empty() {
        Vec::new()
    } else {
        let mgr = state.mgr.clone();
        let jobs = routed.clone();
        await_background_without_cancelling(Duration::from_secs(120), async move {
            let mut outcomes = Vec::with_capacity(jobs.len());
            for (route, batch_roots) in jobs {
                let mgr = mgr.clone();
                let generate = async move {
                    let result = mgr
                        .ensure_model_scope_generated_from_roots(refno, batch_roots, false)
                        .await?;
                    flush_newly_generated_roots(&result.generated_root_refnos).await;
                    Ok(result)
                };
                outcomes.push(if route.is_database() {
                    generate.await
                } else {
                    aios_database::data_interface::model_read_route::scope_memory_only(
                        route.dbnum,
                        generate,
                    )
                    .await
                });
            }
            outcomes
        })
        .await
        .map_err(|_| {
            ApiError::timeout(format!(
                "分组按需生成超时(120s)，后台继续执行，请稍后查询状态: {requested}"
            ))
        })?
        .map_err(|error| {
            ApiError::from_domain(anyhow::anyhow!("分组按需生成后台任务异常结束: {error}"))
        })?
    };

    let mut model_instance_count = 0;
    let mut generated_instance_count = 0;
    let mut cached_root_count = 0;
    let mut generated_root_count = 0;
    let mut succeeded = false;
    let mut first_error = None;
    let mut routes = Vec::with_capacity(routed.len());
    for ((route, batch_roots), outcome) in routed.iter().zip(outcomes) {
        match outcome {
            Ok(result) => {
                succeeded = true;
                model_instance_count += result.model_instance_count;
                generated_instance_count += result.generated_instance_count;
                cached_root_count += result.cached_root_count;
                generated_root_count += result.generated_root_count;
                failed_roots.extend(result.failed_roots);
            }
            Err(error) => {
                let summary = format!("{error:#}");
                log::error!(
                    "分组按需生成一批失败 group={requested} dbnum={}: {summary}",
                    route.dbnum
                );
                let retryable = root_failure_is_retryable(&error);
                failed_roots.extend(batch_roots.iter().map(|root| ScopeRootFailure {
                    generation_root: root.root.to_pdms_str(),
                    error: summary.clone(),
                    retryable,
                }));
                first_error.get_or_insert(error);
            }
        }
        routes.push(group_route_entry(route, batch_roots));
    }
    if !succeeded && !failed_roots.is_empty() {
        return Err(match first_error {
            Some(error) => ensure_error(error),
            None => ApiError::from_domain(anyhow::anyhow!(
                "分组 {requested} 的生成根都不在当前 MDB 的库目录里"
            )),
        });
    }

    let mut payload = group_generate_receipt(
        &requested,
        noun,
        &scope,
        GroupGenerateTally {
            model_instance_count,
            generated_instance_count,
            cached_root_count,
            generated_root_count,
            failed_roots,
        },
        &routed,
        routes,
    )?;
    if aios_database::options::data_face().is_read_through() {
        payload["snapshot_epoch"] = json!(
            aios_database::data_interface::mdb_memory_store::get(
                &state.identity.project,
                &state.identity.mdb,
            )
            .map(|snapshot| snapshot.epoch())
            .unwrap_or_default()
        );
    }
    Ok(payload)
}

/// 分组 generate 逐批累计出来的数，[`group_generate_receipt`] 的输入。
pub(crate) struct GroupGenerateTally {
    pub(crate) model_instance_count: usize,
    pub(crate) generated_instance_count: usize,
    pub(crate) cached_root_count: usize,
    pub(crate) generated_root_count: usize,
    pub(crate) failed_roots: Vec<aios_database::data_interface::on_demand_model::ScopeRootFailure>,
}

/// 分组 generate 回执 `routes` 里的一批：这批生成根所属的库、它的读写路由与来源。
pub(crate) fn group_route_entry(
    route: &aios_database::data_interface::model_read_route::ModelReadRoute,
    batch_roots: &[aios_database::data_interface::generation_root::GenerationRoot],
) -> Value {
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

/// 分组 generate 的回执（契约见分组计划 §2.3）。路由、生成与计数都在 [`generate_group_scope`] 里做完，
/// 这里只拼回执，分组契约的响应快照直接喂它。
pub(crate) fn group_generate_receipt(
    requested: &str,
    noun: String,
    scope: &aios_database::data_interface::direct_tree::GroupGenerationScope,
    tally: GroupGenerateTally,
    routed: &[(
        aios_database::data_interface::model_read_route::ModelReadRoute,
        Vec<aios_database::data_interface::generation_root::GenerationRoot>,
    )],
    routes: Vec<Value>,
) -> Result<serde_json::Value, ApiError> {
    use aios_database::data_interface::on_demand_model::{OnDemandModelResult, OnDemandModelStatus};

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
    let mut payload = serde_json::to_value(&result).map_err(|e| ApiError::from_domain(e.into()))?;
    let object = payload.as_object_mut().ok_or_else(|| {
        ApiError::from_domain(anyhow::anyhow!("model generate response is not an object"))
    })?;
    // 跨库时没有单一的库 / 路由，这几格记 null，逐库的看 `routes`。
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
    // 坏槽明细（`validation-contract.md` VAL-GEN-004）：`unresolved_count` 只是个数字，
    // 「分组真的空」（`group_empty`）与「规则一个也没命中」（`scosel_no_match`）在回执上
    // 逐字段完全相同，前端只能回一句含糊的「分组为空或成员不可解析」。原因码一路都在
    // `GroupScope.unresolved` 里（`group_membership.rs:410-417`），只在这一行被压成了 `.len()`。
    // 空表省略该键，与 `/tree/children?resolved=1` 同口径（`resolved_children_body` 的守卫）。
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

pub(crate) fn memory_dbnum_task_error(dbnum: u32, error: anyhow::Error) -> ApiError {
    if error
        .downcast_ref::<aios_database::data_interface::model_dbnum_ensure::RoomBootstrapInProgress>()
        .is_some()
    {
        return ApiError::service_unavailable(
            "room_bootstrap_in_progress",
            format!(
                "dbnum={dbnum} 的房间启动初始化尚未完成；查看 /health.initialization.room_bootstrap"
            ),
        );
    }
    if error
        .downcast_ref::<aios_database::data_interface::model_dbnum_ensure::DbnumModelEnsureRequiresMemory>()
        .is_some()
    {
        return ApiError::conflict(format!(
            "dbnum={dbnum} 在冻结根集合期间已切换为 database 模型源；本次未创建整库即时任务"
        ));
    }
    ApiError::from_domain(error)
}

/// POST /api/v1/dbnums/{dbnum}/model/rebuild — 强制把该库当前全部权威生成根投入
/// 现有模型协调器。端点不直调全量生成器，不删旧模型，也不触碰数据水位。
/// 「重新初始化房间模型」在做时不建任务，回 409 `updating`（Spec 036 FR-031，
/// [`require_no_room_reinit_in_progress`]）；范围判定（400）先于它。
pub async fn dbnum_model_rebuild(
    State(state): State<AppState>,
    Path(dbnum): Path<u32>,
    Json(identity): Json<ProjectReq>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let identity = resolve_identity(&state, &identity)?;
    let route = aios_database::data_interface::model_read_route::route_for(dbnum)
        .await
        .map_err(ApiError::from_domain)?;
    let body = if route.is_database() {
        if !aios_database::data_interface::watch_scope::admits(dbnum) {
            return Err(ApiError::bad_request(
                aios_database::data_interface::watch_scope::excluded_reason(dbnum),
            ));
        }
        require_no_room_reinit_in_progress()?;
        serde_json::to_value(
            aios_database::data_interface::model_rebuild::start(&state.mgr, dbnum)
                .await
                .map_err(ApiError::from_domain)?,
        )
    } else {
        require_no_room_reinit_in_progress()?;
        serde_json::to_value(
            aios_database::data_interface::model_dbnum_ensure::start_forced(
                state.mgr.clone(),
                &identity.project,
                dbnum,
            )
            .await
            .map_err(|error| memory_dbnum_task_error(dbnum, error))?,
        )
    }
    .map_err(|error| ApiError::from_domain(error.into()))?;
    Ok((StatusCode::ACCEPTED, Json(body)))
}

/// POST /api/v1/dbnums/{dbnum}/model/ensure — 对 memory-routed 库冻结一次源与根集合，
/// 创建进程内异步整库任务。与 durable 的 `model/rebuild` 是两条入口。
/// 「重新初始化房间模型」在做时同样不建任务，回 409 `updating`（Spec 036 FR-031）；「以 database 模型为准」的
/// 拒绝先于它。
pub async fn dbnum_model_ensure(
    State(state): State<AppState>,
    Path(dbnum): Path<u32>,
    Json(identity): Json<ProjectReq>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let identity = resolve_identity(&state, &identity)?;
    let route = aios_database::data_interface::model_read_route::route_for(dbnum)
        .await
        .map_err(ApiError::from_domain)?;
    if route.is_database() {
        return Err(ApiError::conflict(format!(
            "dbnum={dbnum} 当前以 database 模型为准；整库即时 ensure 只服务 memory-routed \
             投影，需要持久重建时请调用 POST /api/v1/dbnums/{dbnum}/model/rebuild"
        )));
    }
    require_no_room_reinit_in_progress()?;
    let receipt = aios_database::data_interface::model_dbnum_ensure::start(
        state.mgr.clone(),
        &identity.project,
        dbnum,
    )
    .await
    .map_err(|error| memory_dbnum_task_error(dbnum, error))?;
    let mut body =
        serde_json::to_value(receipt).map_err(|error| ApiError::from_domain(error.into()))?;
    let object = body.as_object_mut().ok_or_else(|| {
        ApiError::from_domain(anyhow::anyhow!(
            "dbnum model ensure receipt is not an object"
        ))
    })?;
    object.insert("model_source".into(), json!(route.source.as_str()));
    object.insert(
        "model_source_reason".into(),
        json!(route.reason.map(|reason| reason.as_str())),
    );
    object.insert("durable".into(), json!(false));
    Ok((StatusCode::ACCEPTED, Json(body)))
}

#[derive(Debug, Default, Deserialize)]
pub struct DbnumModelRootsQuery {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub ready: Option<String>,
}

pub(crate) fn query_flag(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// GET /api/v1/dbnums/{dbnum}/model/roots — 返回任务冻结根集合，或（未给 task_id 时）
/// 当前文件的诊断快照。`ready` 与任务进度共用 source_sesno 有下限的投影回执判据——它是**本进程**的投影，
/// 冷重启后一律 false（`ready_source = process_projection`）。诊断快照另给 `durable_ready` / `durable_ready_total`：
/// 库级凭证 ∨ 进程账本（`model_coverage::generation_roots_cache_current`，ADR-079）——「0 ready」到底是没生成过
/// 还是只是重启了，看这一格（GitHub #74）。
pub async fn dbnum_model_roots(
    State(state): State<AppState>,
    Path(dbnum): Path<u32>,
    Query(query): Query<DbnumModelRootsQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &query.identity)?;
    let view = match query.task_id.as_deref() {
        Some(task_id) => aios_database::data_interface::model_dbnum_ensure::task_roots(task_id, dbnum)
            .ok_or_else(|| {
                ApiError::not_found(format!(
                    "dbnum model task snapshot 不存在或不属于 dbnum={dbnum}: {task_id}"
                ))
            })?,
        None => aios_database::data_interface::model_dbnum_ensure::current_roots(dbnum)
            .await
            .map_err(ApiError::from_domain)?,
    };
    let only_ready = query_flag(query.ready.as_deref());
    // GitHub #74：诊断快照（没给 task_id）再按库级凭证 ∨ 进程账本判一次 durable 就绪；任务快照只说本任务的进度，不补。
    let durable_ready = if query.task_id.is_none() {
        let refnos = view
            .roots
            .iter()
            .map(|root| root.generation_root.clone())
            .collect::<Vec<_>>();
        Some(
            aios_database::data_interface::model_coverage::generation_roots_cache_current(&refnos)
                .await
                .map_err(ApiError::from_domain)?,
        )
    } else {
        None
    };
    let durable_ready_total = durable_ready.as_ref().map(|covered| covered.len());
    let roots = view
        .roots
        .into_iter()
        .map(|mut root| {
            if let Some(covered) = &durable_ready {
                root.durable_ready = Some(covered.contains(&root.generation_root));
            }
            root
        })
        .filter(|root| !only_ready || root.ready)
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "source": "direct",
        "task_id": view.task_id,
        "dbnum": view.dbnum,
        "source_sesno": view.source_sesno,
        "source_file": view.source_file,
        "total": view.total,
        "ready_total": view.ready_total,
        "ready_source": "process_projection",
        "durable_ready_total": durable_ready_total,
        "only_ready": only_ready,
        "roots": roots,
    })))
}

#[derive(Debug, Deserialize)]
pub struct StorageVersionUpgradeReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    /// 缺省 = 当前 MDB 声明的全部设计库 ∩ 监听范围。显式名单必须是这个范围的子集。
    #[serde(default)]
    pub dbnums: Option<Vec<u32>>,
}

/// POST /api/v1/storage-version/upgrade — 数据库架构版本一键升级。
///
/// 版本不匹配时本进程读不懂旧模型行，出路是清空旧数据、重新解析、重新生成模型。
/// 这里逐库排既有的 `intent=reinitialize` 批次（不另写清库 / 解析 / 生成路径），
/// 进度写在 `storage_upgrade:current`；全部请求库 `Succeeded` 且请求集等于全范围时
/// 才写 `storage_version:current`（判定在 worker 空闲轮与 `/health`，不在本 handler 里等）。
pub async fn storage_version_upgrade(
    State(state): State<AppState>,
    Json(request): Json<StorageVersionUpgradeReq>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let identity = resolve_identity(&state, &request.identity)?;
    if aios_database::options::data_face().is_read_through() {
        return Err(ApiError::conflict(
            "read-through data face has no ingested data to upgrade",
        ));
    }
    // 分母用 MDB 声明的全部设计库，不用 ``watch_dbnums`` 子集：限定进程只升级
    // 8000 时，请求集等于监听范围却远不等于整库，不能写整库版本记录。
    let declared = aios_database::data_interface::storage_upgrade::declared_dbnums()
        .await
        .map_err(ApiError::from_domain)?;
    let scope: Vec<u32> = declared
        .iter()
        .copied()
        .filter(|dbnum| aios_database::data_interface::watch_scope::admits(*dbnum))
        .collect();
    if scope.is_empty() {
        return Err(ApiError::bad_request(
            "当前 MDB 没有可升级的设计库（检查 mdb / watch_scope 配置）",
        ));
    }
    let (requested, _requested_covers_watch_scope) =
        aios_database::data_interface::storage_upgrade::resolve_requested(&scope, request.dbnums).map_err(
            |out_of_scope| {
                ApiError::bad_request(format!(
                    "dbnums 不在当前 MDB 的设计库范围里: {out_of_scope:?}；全范围是 {scope:?}"
                ))
            },
        )?;
    let full_scope =
        aios_database::data_interface::storage_upgrade::covers_whole_database(&requested, &declared);
    if requested.is_empty() {
        return Err(ApiError::bad_request(
            "dbnums 不能为空；不传 dbnums 表示升级全部设计库",
        ));
    }
    let (progress, receipt) = aios_database::data_interface::storage_upgrade::start(
        &state.mgr,
        &identity.project,
        Some(&identity.mdb),
        &requested,
        full_scope,
    )
    .await
    .map_err(|error| {
        let text = format!("{error:#}");
        if text.contains("已有存储架构升级在进行中") {
            ApiError::conflict(text)
        } else {
            ApiError::from_domain(error)
        }
    })?;
    // 与 `/update/execute`、逐库 reinitialize 同一条纪律：显式触发要放行本进程的持久积压。
    aios_database::data_interface::batch_scheduler::BatchScheduler::global().arm_auto_work();
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "target_version": progress.target_version,
            "requested": progress.requested,
            "full_scope": progress.full_scope,
            "shared_wipe": progress.shared_wipe,
            "upgrade": {
                "state": progress.state(),
                "started_at": progress.started_at,
            },
            "receipt": receipt,
        })),
    ))
}
