use std::time::{Duration, SystemTime, UNIX_EPOCH};

use surrealdb::{Surreal, engine::any::Any};

pub const TRANSPORT_FAILURE_MARKER: &str = "transport failed";

pub fn is_retryable_surreal_write_error(error: &str) -> bool {
    error.contains("read or write conflict") || error.contains("transaction can be retried")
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
    E: std::fmt::Display,
{
    const MAX_ATTEMPTS: usize = 16;
    for attempt in 1..=MAX_ATTEMPTS {
        match operation().await {
            Ok(value) => return Ok(value),
            Err(error) => {
                let message = error.to_string();
                if attempt == MAX_ATTEMPTS || !is_retryable_surreal_write_error(&message) {
                    return Err(anyhow::anyhow!("{context}: {message}"));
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
) -> anyhow::Result<surrealdb::Response> {
    execute_surreal_checked_with_hook_on(db, sql, context, |_| {}).await
}

pub async fn execute_surreal_checked_with_hook_on(
    db: &Surreal<Any>,
    sql: &str,
    context: &str,
    mut on_retry: impl FnMut(Duration),
) -> anyhow::Result<surrealdb::Response> {
    const MAX_ATTEMPTS: usize = 16;
    for attempt in 1..=MAX_ATTEMPTS {
        let result = async {
            db.query(sql)
                .await
                .map_err(|error| anyhow::anyhow!("{context} {TRANSPORT_FAILURE_MARKER}: {error}"))?
                .check()
                .map_err(|error| anyhow::anyhow!("{context} statement failed: {error}"))
        }
        .await;
        match result {
            Ok(response) => return Ok(response),
            Err(error)
                if attempt < MAX_ATTEMPTS
                    && is_retryable_surreal_write_error(&error.to_string()) =>
            {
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
    fn surreal_write_conflicts_are_retryable_but_syntax_errors_are_not() {
        assert!(is_retryable_surreal_write_error(
            "Failed to commit transaction due to a read or write conflict. This transaction can be retried"
        ));
        assert!(!is_retryable_surreal_write_error(
            "Parse error: unexpected token"
        ));
    }
}
