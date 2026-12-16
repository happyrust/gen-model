use aios_surreal_compat::TakeSerde;
use log::warn;
use serde::Deserialize;

use crate::db::{await_review_query, fresh_review_db};

use super::types::ReviewAttachment;
use super::types::ReviewTask;

/// 校审附件允许的扩展名白名单（与前端 FileUploadSection acceptTypes 保持一致）
pub(crate) const REVIEW_ATTACHMENT_ALLOWED_EXTENSIONS: &[&str] = &[
    "pdf", "dwg", "dxf", "xls", "xlsx", "csv", "doc", "docx", "png", "jpg", "jpeg",
];

/// 单文件大小上限（50MB）
pub(crate) const REVIEW_ATTACHMENT_MAX_FILE_BYTES: usize = 50 * 1024 * 1024;

/// 请求体上限（50MB 文件 + multipart 报文开销余量）
pub(crate) const REVIEW_ATTACHMENT_BODY_LIMIT_BYTES: usize = 52 * 1024 * 1024;

pub(crate) fn mime_type_for_extension(ext: &str) -> Option<String> {
    let normalized = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    let mime = match normalized.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "pdf" => "application/pdf",
        "csv" => "text/csv",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "dwg" => "image/vnd.dwg",
        "dxf" => "image/vnd.dxf",
        _ => return None,
    };
    Some(mime.to_string())
}

/// 对可在线预览的格式做文件头（magic bytes）校验，防止伪装文件借在线预览执行。
pub(crate) fn attachment_content_matches_extension(ext: &str, data: &[u8]) -> bool {
    match ext {
        // ISO 32000 允许 %PDF- 出现在前 1024 字节内（与前端 validateAttachmentBytes 对齐）
        "pdf" => data
            .get(..data.len().min(1024))
            .is_some_and(|prefix| prefix.windows(5).any(|w| w == b"%PDF-")),
        "png" => data.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]),
        "jpg" | "jpeg" => data.starts_with(&[0xFF, 0xD8, 0xFF]),
        // Word（.docx / .doc）同样参与在线预览，校验 ZIP / OLE 签名（对齐前端 useReviewAttachmentPreview）
        "docx" => data.starts_with(&[0x50, 0x4B, 0x03, 0x04]),
        "doc" => data.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]),
        // 其余格式（Excel/CAD/CSV）不做内容校验，仅下载查看
        _ => true,
    }
}

pub(crate) async fn query_review_attachments_by_form_id(
    form_id: &str,
) -> anyhow::Result<Vec<ReviewAttachment>> {
    #[derive(Debug, Deserialize)]
    struct AttachmentRow {
        file_id: Option<String>,
        download_url: Option<String>,
        description: Option<String>,
        file_ext: Option<String>,
        file_name: Option<String>,
        file_size: Option<i64>,
        mime_type: Option<String>,
        created_at: Option<surrealdb::types::Datetime>,
    }

    let db = fresh_review_db().await?;
    let mut response = await_review_query(
        "review.attachments.by_form_id",
        db.query(
            r#"
            SELECT file_id, download_url, description, file_ext,
                   file_name, file_size, mime_type, created_at
            FROM review_attachment
            WHERE form_id = $form_id
            "#,
        )
        .bind(("form_id", form_id.to_string())),
    )
    .await?;

    let rows: Vec<AttachmentRow> = response.take_serde(0).unwrap_or_default();
    Ok(rows
        .into_iter()
        .map(|row| {
            let display_name = row
                .file_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    row.description
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("未命名附件")
                .to_string();
            let ext_mime = row.file_ext.as_deref().and_then(mime_type_for_extension);
            ReviewAttachment {
                id: row.file_id.unwrap_or_default(),
                name: display_name,
                url: row.download_url.unwrap_or_default(),
                size: row.file_size,
                mime_type: row
                    .mime_type
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .or(ext_mime),
                uploaded_at: row.created_at.as_ref().map(|dt| dt.timestamp_millis()),
            }
        })
        .filter(|attachment| !attachment.id.trim().is_empty() || !attachment.url.trim().is_empty())
        .collect())
}

pub(crate) async fn hydrate_task_attachments(mut task: ReviewTask) -> ReviewTask {
    let form_id = task.form_id.trim().to_string();
    if form_id.is_empty() {
        return task;
    }

    let workflow_attachments = match query_review_attachments_by_form_id(&form_id).await {
        Ok(items) => items,
        Err(error) => {
            warn!(
                "Failed to query review_attachment rows for task={} form_id={}: {}",
                task.id, form_id, error
            );
            Vec::new()
        }
    };

    if workflow_attachments.is_empty() {
        return task;
    }

    let mut merged = std::collections::BTreeMap::<String, ReviewAttachment>::new();

    for attachment in task.attachments.unwrap_or_default() {
        let key = if !attachment.id.trim().is_empty() {
            attachment.id.clone()
        } else {
            attachment.url.clone()
        };
        if !key.trim().is_empty() {
            merged.insert(key, attachment);
        }
    }

    for attachment in workflow_attachments {
        let key = if !attachment.id.trim().is_empty() {
            attachment.id.clone()
        } else {
            attachment.url.clone()
        };
        if !key.trim().is_empty() {
            merged.insert(key, attachment);
        }
    }

    task.attachments = Some(merged.into_values().collect());
    task
}
