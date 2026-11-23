//! 错误摘要按 Unicode 码点截断（原先 `monitor::api::truncate_summary`）。

pub const SUMMARY_MAX_CHARS: usize = 200;

pub fn truncate_summary(summary: &str) -> String {
    match summary.char_indices().nth(SUMMARY_MAX_CHARS) {
        Some((cut, _)) => summary[..cut].to_string(),
        None => summary.to_string(),
    }
}
