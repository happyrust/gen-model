//! 异地协同 CBA 归档文件下载路由（支持 24h 签名令牌与 HTTP Range 206/416/HEAD）。

use std::io::SeekFrom;

use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use super::collab::{CollabCtx, map_relay_error};
use crate::ApiError;

pub(crate) fn router() -> Router<CollabCtx> {
    Router::new()
        .route("/api/v1/collab/archives", get(archives_root))
        .route("/api/v1/collab/archives/", get(archives_root))
        .route("/api/v1/collab/archives/{name}", get(archives_file).head(archives_file))
}

async fn archives_root() -> Json<Value> {
    Json(json!({ "ok": true }))
}

fn archive_name_ok(name: &str) -> bool {
    !name.is_empty()
        && !name.contains("..")
        && !name.contains('/')
        && !name.contains('\\')
        && name.ends_with(".cba")
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

enum ByteRange {
    Entire,
    Partial { start: u64, end_inclusive: u64 },
    Unsatisfiable,
}

fn byte_range(header: Option<&str>, total: u64) -> ByteRange {
    let Some(header) = header.map(str::trim).filter(|value| !value.is_empty()) else {
        return ByteRange::Entire;
    };
    let Some(spec) = header.strip_prefix("bytes=") else {
        return ByteRange::Entire;
    };
    let spec = spec.trim();
    if spec.is_empty() {
        return ByteRange::Unsatisfiable;
    }
    if spec.contains(',') {
        return ByteRange::Entire;
    }
    if let Some(suffix) = spec.strip_prefix('-') {
        return suffix_range(suffix.trim(), total);
    }
    let Some((start_raw, end_raw)) = spec.split_once('-') else {
        return ByteRange::Unsatisfiable;
    };
    let start_raw = start_raw.trim();
    if start_raw.is_empty() {
        return ByteRange::Unsatisfiable;
    }
    let Ok(start) = start_raw.parse::<u64>() else {
        return ByteRange::Unsatisfiable;
    };
    if start >= total {
        return ByteRange::Unsatisfiable;
    }
    let end_raw = end_raw.trim();
    let end_inclusive = if end_raw.is_empty() {
        total - 1
    } else {
        let Ok(end) = end_raw.parse::<u64>() else {
            return ByteRange::Unsatisfiable;
        };
        if end < start {
            return ByteRange::Unsatisfiable;
        }
        end.min(total - 1)
    };
    ByteRange::Partial { start, end_inclusive }
}

fn suffix_range(suffix: &str, total: u64) -> ByteRange {
    let Ok(len) = suffix.parse::<u64>() else {
        return ByteRange::Unsatisfiable;
    };
    if len == 0 || total == 0 {
        return ByteRange::Unsatisfiable;
    }
    let len = len.min(total);
    ByteRange::Partial { start: total - len, end_inclusive: total - 1 }
}

fn apply_archive_headers(response: &mut Response, len: u64, content_range: Option<&str>) {
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(value) = HeaderValue::from_str(&len.to_string()) {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    if let Some(content_range) = content_range
        && let Ok(value) = HeaderValue::from_str(content_range)
    {
        headers.insert(header::CONTENT_RANGE, value);
    }
}

fn range_not_satisfiable(total: u64) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
    let headers = response.headers_mut();
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    if let Ok(value) = HeaderValue::from_str(&format!("bytes */{total}")) {
        headers.insert(header::CONTENT_RANGE, value);
    }
    response
}

fn file_body(file: tokio::fs::File, len: u64) -> Body {
    if len == 0 {
        return Body::empty();
    }
    let limited = file.take(len);
    let stream = futures_util::stream::unfold(limited, |mut file| async move {
        let mut buf = vec![0u8; 64 * 1024];
        match file.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(buf)), file))
            }
            Err(error) => Some((Err(error), file)),
        }
    });
    Body::from_stream(stream)
}

async fn archive_bytes(
    status: StatusCode,
    content_length: u64,
    content_range: Option<String>,
    head: bool,
    mut file: tokio::fs::File,
    start: u64,
    len: u64,
) -> Result<Response, ApiError> {
    if !head && start > 0 {
        file.seek(SeekFrom::Start(start)).await.map_err(|error| {
            ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal", format!("读取 CBA 失败：{error}"))
        })?;
    }
    let body = if head { Body::empty() } else { file_body(file, len) };
    let mut response = Response::new(body);
    *response.status_mut() = status;
    apply_archive_headers(&mut response, content_length, content_range.as_deref());
    Ok(response)
}

async fn archives_file(
    State(ctx): State<CollabCtx>,
    method: Method,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
    uri: axum::http::Uri,
) -> Result<Response, ApiError> {
    if !archive_name_ok(&name) {
        return Err(ApiError::coded(StatusCode::NOT_FOUND, "collab.archive_not_found", "没有这个 CBA"));
    }
    ctx.relay
        .verify_archive_download(&name, uri.query())
        .await
        .map_err(map_relay_error)?;
    let path = ctx.relay.paths().archives.join(&name);
    let file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(_) => {
            return Err(ApiError::coded(StatusCode::NOT_FOUND, "collab.archive_not_found", "没有这个 CBA"));
        }
    };
    let total = file
        .metadata()
        .await
        .map(|meta| meta.len())
        .map_err(|error| {
            ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal", format!("读取 CBA 失败：{error}"))
        })?;
    let head = method == Method::HEAD;
    let requested = headers.get(header::RANGE).and_then(|value| value.to_str().ok());
    match byte_range(requested, total) {
        ByteRange::Entire => archive_bytes(StatusCode::OK, total, None, head, file, 0, total).await,
        ByteRange::Partial { start, end_inclusive } => {
            let len = end_inclusive - start + 1;
            let content_range = format!("bytes {start}-{end_inclusive}/{total}");
            archive_bytes(StatusCode::PARTIAL_CONTENT, len, Some(content_range), head, file, start, len).await
        }
        ByteRange::Unsatisfiable => Ok(range_not_satisfiable(total)),
    }
}
