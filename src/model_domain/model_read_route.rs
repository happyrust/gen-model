//! 模型取数源路由：宿主适配层（纯路由策略与判据已迁至 `aios_increment::read_route`）。

pub use aios_increment::read_route::{
    MemoryReason, ModelPublicationPolicy, ModelReadRoute, ModelReadSource, publication_policy_for,
    route, route_with_optional_model_watermark,
};

use crate::options::DataFace;

/// 当前任务的发布策略。`memory_only` 来自任务级路由作用域，不再被解释成“永不写数据库”。
pub fn publication_policy(memory_only: bool) -> ModelPublicationPolicy {
    publication_policy_for(
        memory_only,
        crate::options::data_face(),
        crate::options::store_mode(),
    )
}

/// 本进程对 `dbnum` 的现行路由。`applied_sesno` 走点查而不是 `dbnum_consistency` 的 20 s 普查缓存。
pub async fn route_for(dbnum: u32) -> anyhow::Result<ModelReadRoute> {
    let face = crate::options::data_face();
    if face.is_read_through() {
        return Ok(route(dbnum, face, 0, 0, false));
    }
    let (applied, model) = crate::store_ops::dbnum_state::read(dbnum)
        .await?
        .map(|state| (state.applied_sesno, state.model_sesno))
        .unwrap_or_default();
    let in_flight = crate::store_ops::task_registry::TaskRegistry::global().has_running_data_batch_for(dbnum);
    Ok(route(dbnum, face, applied, model, in_flight))
}

tokio::task_local! {
    static MEMORY_ONLY_DBNUM: u32;
}

/// 在这个作用域里，对 `dbnum` 的按需生成按内存路由走。
pub async fn scope_memory_only<T>(dbnum: u32, future: impl std::future::Future<Output = T>) -> T {
    MEMORY_ONLY_DBNUM.scope(dbnum, future).await
}

pub fn memory_only_for(dbnum: u32) -> bool {
    MEMORY_ONLY_DBNUM
        .try_with(|scoped| *scoped == dbnum)
        .unwrap_or(false)
}

pub fn memory_only_scope() -> Option<u32> {
    MEMORY_ONLY_DBNUM.try_with(|scoped| *scoped).ok()
}

pub fn announce_source_changed(dbnum: u32, source: ModelReadSource) {
    println!(
        "[model-read-route] dbnum={dbnum} 模型取数源 → {}（{}）",
        source.as_str(),
        match source {
            ModelReadSource::Database => "该库的任务已跑完，rocksdb 为准",
            ModelReadSource::Memory => "库已清空待重建，按需请求改由进程内投影供数",
        }
    );
    crate::events::publish(
        crate::events::Topic::Tasks,
        "model_source_changed",
        None,
        serde_json::json!({ "dbnum": dbnum, "model_source": source.as_str() }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn memory_only_scope_is_task_local_and_dbnum_bound() {
        assert!(!memory_only_for(8000));
        assert_eq!(memory_only_scope(), None);
        scope_memory_only(8000, async {
            assert!(memory_only_for(8000));
            assert!(!memory_only_for(7997));
            assert_eq!(memory_only_scope(), Some(8000));
        })
        .await;
        assert!(!memory_only_for(8000));
    }
}

pub async fn route_for_with(dbnum: u32, in_flight: bool) -> anyhow::Result<ModelReadRoute> {
    let face = crate::options::data_face();
    if face.is_read_through() { return Ok(route(dbnum, face, 0, 0, false)); }
    let (applied, model) = crate::store_ops::dbnum_state::read(dbnum).await?.map(|s| (s.applied_sesno, s.model_sesno)).unwrap_or_default();
    Ok(route(dbnum, face, applied, model, in_flight))
}
