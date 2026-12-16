//! SurrealDB 写事务的冲突重试。
//! SurrealDB 用乐观事务：两个并发事务碰到同一批 key 时，后提交的那个会收到
//! 「Failed to commit transaction due to a read or write conflict」。这类失败是

use aios_core::SUL_DB;
pub use aios_increment::surreal_exec::{
    TRANSPORT_FAILURE_MARKER, conflict_retry_backoff, is_retryable_sul_db_transport_error,
    is_retryable_surreal_write_error, is_sul_db_transport_error, retry_surreal_write_operation,
};

/// SUL_DB 传输层故障账本（`/health` 的「刚才断过一次」）。
/// 记录点有两类：写路径的 [`execute_surreal_checked`]（生产写入几乎都经它），
static SUL_DB_DISCONNECTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SUL_DB_LAST_DISCONNECT: std::sync::Mutex<Option<(String, String)>> =
    std::sync::Mutex::new(None);

/// 记一笔传输层失败：计数 +1，覆盖「最近一次」的时刻与错误文本。
pub fn record_sul_db_disconnect(error: &str) {
    SUL_DB_DISCONNECTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut last = SUL_DB_LAST_DISCONNECT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *last = Some((chrono::Local::now().to_rfc3339(), error.to_string()));
}

/// 断连账本快照：(累计次数, 最近一次时刻 RFC3339, 最近一次错误文本)。
pub fn sul_db_disconnect_snapshot() -> (u64, Option<String>, Option<String>) {
    let total = SUL_DB_DISCONNECTS.load(std::sync::atomic::Ordering::Relaxed);
    let last = SUL_DB_LAST_DISCONNECT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match last.as_ref() {
        Some((at, error)) => (total, Some(at.clone()), Some(error.clone())),
        None => (total, None, None),
    }
}

/// 在 SDK 自动重连边界上短促重试一个 `SUL_DB` 操作。
/// 这里只处理明确的传输错误；语法、约束和反序列化错误原样立即返回。次数有界，
pub async fn retry_sul_db_transport<T, F, Fut>(context: &str, mut operation: F) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<T>>,
{
    retry_sul_db_transport_inner(context, &mut operation, true).await
}

async fn retry_sul_db_transport_inner<T, F, Fut>(
    context: &str,
    mut operation: F,
    record_disconnect: bool,
) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<T>>,
{
    const MAX_ATTEMPTS: usize = 3;
    const BASE_DELAY_MS: u64 = 50;

    for attempt in 1..=MAX_ATTEMPTS {
        match operation().await {
            Ok(value) => return Ok(value),
            Err(error) => {
                let message = format!("{error:#}");
                if !is_retryable_sul_db_transport_error(&message) {
                    return Err(anyhow::anyhow!("{context}: {message}"));
                }

                if record_disconnect {
                    record_sul_db_disconnect(&format!("{context}: {message}"));
                }
                if attempt == MAX_ATTEMPTS {
                    return Err(anyhow::anyhow!(
                        "{context}: transport recovery exhausted after {MAX_ATTEMPTS} attempts: {message}"
                    ));
                }

                tokio::time::sleep(std::time::Duration::from_millis(
                    BASE_DELAY_MS * attempt as u64,
                ))
                .await;
            }
        }
    }
    unreachable!("bounded transport retry loop always returns")
}

/// 执行一段 SQL 并逐条检查结果，遇到写冲突按指数退避重试。
pub async fn execute_surreal_checked(sql: &str, context: &str) -> anyhow::Result<()> {
    let result = execute_surreal_checked_on(&SUL_DB, sql, context).await;
    // 断连账本只认 SUL_DB：`_on` 变体还服务测试实例与写回重放，不在这里挂钩的话
    // 一次性 mem 实例的失败也会被记成「持久层断连」。
    if let Err(error) = &result {
        let message = format!("{error:#}");
        if is_sul_db_transport_error(&message) {
            record_sul_db_disconnect(&message);
        }
    }
    result
}

/// 模型生成的数据面写入口：持久层直写 + 冲突重试。控制面不得调用此函数。
/// kv-mem 暂存窗口退役（ADR-056 P1）后这里不再按 `active_staging_writes()` 分流：
/// 稳态增量只有直写一条路，模型发布事务本来就一直直写 `SUL_DB`（09-02 审核 S1）。
pub async fn execute_model_write(sql: &str, context: &str) -> anyhow::Result<()> {
    execute_surreal_checked(sql, context).await
}

/// 生成工作集预载入口；与 [`execute_model_write`] 同路（见其说明）。
pub async fn execute_generation_preload(sql: &str, context: &str) -> anyhow::Result<()> {
    execute_surreal_checked(sql, context).await
}

/// 已审计的模型级联删除事务；与 [`execute_model_write`] 同路（见其说明）。
pub async fn execute_model_scoped_delete(sql: &str, context: &str) -> anyhow::Result<()> {
    execute_surreal_checked(sql, context).await
}

pub async fn execute_surreal_checked_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    sql: &str,
    context: &str,
) -> anyhow::Result<()> {
    execute_surreal_checked_returning_on(db, sql, context)
        .await
        .map(|_| ())
}

/// 本机 SurrealDB 内存背压下每笔写入前的等待毫秒数，由 `memory_accounting::database` 按采样设置，0 表示不等待。
/// store_ops、e3d_direct 等低层模块都调用本模块；节流原语若放在 memory_accounting，
/// 它们会经由该模块触及模型层（scripts/check_repo_invariants.py 层级规则 2）。
static WRITE_PACE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PACED_WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn set_write_pace_ms(ms: u64) {
    WRITE_PACE_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn paced_writes() -> u64 {
    PACED_WRITES.load(std::sync::atomic::Ordering::Relaxed)
}

/// 背压期间在写入前等待一次；未绑定数据库或读数失效时延迟为 0，直接返回。
pub(crate) async fn pace_write() {
    let ms = WRITE_PACE_MS.load(std::sync::atomic::Ordering::Relaxed);
    if ms > 0 {
        PACED_WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }
}

pub async fn execute_surreal_checked_returning_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    sql: &str,
    context: &str,
) -> anyhow::Result<surrealdb::IndexedResults> {
    pace_write().await;
    aios_increment::surreal_exec::execute_surreal_checked_with_hook_on(
        db,
        sql,
        context,
        |backoff| crate::bench_probe::add("db.conflict_retry", backoff.as_micros()),
    )
    .await
}

#[tokio::test]
async fn opaque_control_operation_recovers_from_one_write_conflict() {
    let attempts = std::sync::atomic::AtomicUsize::new(0);
    let value = retry_surreal_write_operation("define test index", || async {
        if attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            anyhow::bail!(
                "Failed to commit transaction due to a read or write conflict. This transaction can be retried"
            );
        }
        Ok::<_, anyhow::Error>(42)
    })
    .await
    .expect("transient conflict must retry");
    assert_eq!(value, 42);
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn opaque_control_operation_does_not_retry_a_non_conflict() {
    let attempts = std::sync::atomic::AtomicUsize::new(0);
    let error = retry_surreal_write_operation("define test index", || async {
        attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err::<(), _>(anyhow::anyhow!("parse error"))
    })
    .await
    .expect_err("syntax failure must be returned");
    assert!(error.to_string().contains("parse error"));
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// 断连分类只认传输层失败；语句错误（语法、约束）不是断连。
#[test]
fn only_transport_failures_match_the_disconnect_classifier() {
    let rendered = format!("save pe {TRANSPORT_FAILURE_MARKER}: connection reset (os error 10054)");
    assert!(is_sul_db_transport_error(&rendered));
    assert!(!is_sul_db_transport_error(
        "save pe statement failed: Parse error: unexpected token"
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn closed_response_channel_is_retried_and_recorded() {
    // The health ledger is process-wide: unrelated parallel tests legitimately
    const ISOLATED: &str = "AIOS_TEST_RETRY_LEDGER_ISOLATED";
    if std::env::var_os(ISOLATED).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "surreal_retry::closed_response_channel_is_retried_and_recorded",
                "--nocapture",
            ])
            .env(ISOLATED, "1")
            .output()
            .expect("launch isolated retry ledger test");
        assert!(
            output.status.success(),
            "isolated retry ledger test failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let attempts = Arc::new(AtomicUsize::new(0));
    let before = sul_db_disconnect_snapshot().0;
    let result = retry_sul_db_transport("spatial pending SELECT", {
        let attempts = Arc::clone(&attempts);
        move || {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
            async move {
                if attempt == 1 {
                    anyhow::bail!(
                        "Internal error: receiving from an empty and closed channel: \
                         Internal error: receiving from an empty and closed channel"
                    );
                }
                Ok(7usize)
            }
        }
    })
    .await
    .expect("second attempt should cross the reconnect boundary");

    assert_eq!(result, 7);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    let (after, at, error) = sul_db_disconnect_snapshot();
    assert_eq!(after, before + 1);
    assert!(at.is_some(), "最近一次断连必须带时刻");
    assert!(
        error.is_some_and(|text| text.contains("empty and closed channel")),
        "最近一次断连必须带原始传输错误"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn persistent_transport_failure_is_bounded() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let attempts = Arc::new(AtomicUsize::new(0));
    let error = retry_sul_db_transport_inner(
        "spatial pending SELECT",
        {
            let attempts = Arc::clone(&attempts);
            move || {
                attempts.fetch_add(1, Ordering::SeqCst);
                async {
                    Err::<(), _>(anyhow::anyhow!(
                        "Internal error: receiving from an empty and closed channel"
                    ))
                }
            }
        },
        false,
    )
    .await
    .expect_err("persistent outage must return to the worker backoff");

    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert!(error.to_string().contains("recovery exhausted"));
}

#[tokio::test(flavor = "multi_thread")]
async fn statement_error_is_not_retried_as_transport() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let attempts = Arc::new(AtomicUsize::new(0));
    let error = retry_sul_db_transport_inner(
        "spatial pending SELECT",
        {
            let attempts = Arc::clone(&attempts);
            move || {
                attempts.fetch_add(1, Ordering::SeqCst);
                async {
                    Err::<(), _>(anyhow::anyhow!(
                        "statement failed: Parse error: unexpected token"
                    ))
                }
            }
        },
        false,
    )
    .await
    .expect_err("statement errors must surface immediately");

    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(error.to_string().contains("Parse error"));
}

#[test]
fn conflict_retry_backoff_grows_exponentially_and_caps() {
    for attempt in [1usize, 2, 3, 6, 12] {
        let base_ms = 25u64 << attempt.min(6);
        let waited = conflict_retry_backoff(attempt).as_millis() as u64;
        assert!(
            (base_ms..base_ms * 2).contains(&waited),
            "第 {attempt} 次重试等待 {waited}ms，期望落在 [{base_ms}, {})",
            base_ms * 2
        );
    }
    // 线性退避会让并发写入器同步重试、一起再撞上，必须是指数增长。
    assert!(conflict_retry_backoff(4).as_millis() >= conflict_retry_backoff(1).as_millis() * 2);
}

/// ADR-056 P1（spec 035 T122）：模型面的三个写入口不再按暂存上下文分流——前身
/// `active_staging_writes` / `ExecMode` 路由重新接回来，这里就红。
#[test]
fn model_write_entry_points_never_route_through_staging() {
    let source = include_str!("surreal_retry.rs");
    let production = source
        .split_once("fn model_write_entry_points_never_route_through_staging()")
        .expect("this test must exist")
        .0;
    for entry in [
        "pub async fn execute_model_write(",
        "pub async fn execute_generation_preload(",
        "pub async fn execute_model_scoped_delete(",
    ] {
        let body = production
            .split_once(entry)
            .unwrap_or_else(|| panic!("{entry} must exist"))
            .1
            .split_once("\n}")
            .expect("entry body must close")
            .0;
        assert!(
            body.contains("execute_surreal_checked(sql, context).await")
                && !body.contains("active_staging_writes")
                && !body.contains("ExecMode"),
            "{entry} 必须直写持久层：{body}"
        );
    }
}
