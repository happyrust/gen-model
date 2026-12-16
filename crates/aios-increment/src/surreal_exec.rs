use std::time::{Duration, SystemTime, UNIX_EPOCH};

use surrealdb::{IndexedResults, Surreal, engine::any::Any, types::QueryError};

pub const TRANSPORT_FAILURE_MARKER: &str = "transport failed";

pub fn is_retryable_surreal_write_error(error: &str) -> bool {
    error.contains("read or write conflict") || error.contains("transaction can be retried")
}

fn is_transaction_conflict(error: &surrealdb::Error) -> bool {
    matches!(error.query_details(), Some(QueryError::TransactionConflict))
        || (error.is_internal() && is_retryable_surreal_write_error(&error.to_string()))
}

fn retryable_write(error: &anyhow::Error) -> bool {
    match error.downcast_ref::<surrealdb::Error>() {
        Some(source) => is_transaction_conflict(source),
        None => is_retryable_surreal_write_error(&format!("{error:#}")),
    }
}

/// 4.x 的事务可能先返回 NotExecuted，后面才是导致回滚的具体错误。
pub(crate) fn check_write_results(mut results: IndexedResults) -> anyhow::Result<IndexedResults> {
    let mut errors: Vec<_> = results.take_errors().into_iter().collect();
    if errors.is_empty() {
        return Ok(results);
    }
    errors.sort_by_key(|(index, _)| *index);
    let message = errors
        .iter()
        .map(|(index, error)| format!("statement {index}: {error}"))
        .collect::<Vec<_>>()
        .join("; ");
    let cause = errors
        .iter()
        .position(|(_, error)| is_transaction_conflict(error))
        .or_else(|| {
            errors.iter().position(|(_, error)| {
                !matches!(error.query_details(), Some(QueryError::NotExecuted))
            })
        })
        .unwrap_or(0);
    Err(anyhow::Error::from(errors.swap_remove(cause).1).context(message))
}

pub fn is_sul_db_transport_error(message: &str) -> bool {
    message.contains(TRANSPORT_FAILURE_MARKER)
}

pub fn is_retryable_sul_db_transport_error(message: &str) -> bool {
    is_sul_db_transport_error(message)
        || message.contains("receiving from an empty and closed channel")
}

pub fn conflict_retry_backoff(attempt: usize) -> Duration {
    const BASE_MS: u64 = 25;
    const MAX_SHIFT: usize = 6;
    let backoff_ms = BASE_MS << attempt.min(MAX_SHIFT);
    let jitter_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos() as u64)
        .unwrap_or_default()
        % backoff_ms;
    Duration::from_millis(backoff_ms + jitter_ms)
}

pub async fn retry_surreal_write_operation<T, E, F, Fut>(
    context: &str,
    mut operation: F,
) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
    E: Into<anyhow::Error>,
{
    const MAX_ATTEMPTS: usize = 16;
    for attempt in 1..=MAX_ATTEMPTS {
        match operation().await {
            Ok(value) => return Ok(value),
            Err(error) => {
                let error = error.into();
                if attempt == MAX_ATTEMPTS || !retryable_write(&error) {
                    let message = format!("{context}: {error}");
                    return Err(error.context(message));
                }
                tokio::time::sleep(conflict_retry_backoff(attempt)).await;
            }
        }
    }
    unreachable!("bounded retry loop always returns")
}

pub async fn execute_surreal_checked_on(
    db: &Surreal<Any>,
    sql: &str,
    context: &str,
) -> anyhow::Result<()> {
    execute_surreal_checked_returning_on(db, sql, context)
        .await
        .map(|_| ())
}

pub async fn execute_surreal_checked_returning_on(
    db: &Surreal<Any>,
    sql: &str,
    context: &str,
) -> anyhow::Result<surrealdb::IndexedResults> {
    execute_surreal_checked_with_hook_on(db, sql, context, |_| {}).await
}

pub async fn execute_surreal_checked_with_hook_on(
    db: &Surreal<Any>,
    sql: &str,
    context: &str,
    mut on_retry: impl FnMut(Duration),
) -> anyhow::Result<surrealdb::IndexedResults> {
    const MAX_ATTEMPTS: usize = 16;
    for attempt in 1..=MAX_ATTEMPTS {
        let result = async {
            let response = db.query(sql).await.map_err(|error| {
                let category = if error.is_connection() {
                    TRANSPORT_FAILURE_MARKER
                } else {
                    "query failed"
                };
                let message = format!("{context} {category}: {error}");
                anyhow::Error::from(error).context(message)
            })?;
            check_write_results(response).map_err(|error| {
                let message = format!("{context} statement failed: {error}");
                error.context(message)
            })
        }
        .await;
        match result {
            Ok(response) => return Ok(response),
            Err(error) if attempt < MAX_ATTEMPTS && retryable_write(&error) => {
                let backoff = conflict_retry_backoff(attempt);
                on_retry(backoff);
                tokio::time::sleep(backoff).await;
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("bounded retry loop always returns")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdk_conflicts_use_the_query_error_kind_and_never_retry_thrown_text() {
        let conflict = surrealdb::Error::query("busy".into(), QueryError::TransactionConflict);
        assert!(retryable_write(
            &anyhow::Error::from(conflict).context("write")
        ));
        let thrown = surrealdb::Error::thrown("transaction can be retried".into());
        assert!(!retryable_write(&anyhow::Error::from(thrown)));
    }

    #[test]
    fn surreal_write_conflicts_are_retryable_but_syntax_errors_are_not() {
        assert!(is_retryable_surreal_write_error(
            "Failed to commit transaction due to a read or write conflict. This transaction can be retried"
        ));
        assert!(!is_retryable_surreal_write_error(
            "Parse error: unexpected token"
        ));
    }
}
