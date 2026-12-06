//! 错误摘要按 Unicode 码点截断（原先 `monitor::api::truncate_summary`）。
//! 下载地址进日志、台账和接口前，先剥掉 query 与 fragment。

pub const SUMMARY_MAX_CHARS: usize = 200;

pub fn truncate_summary(summary: &str) -> String {
    match summary.char_indices().nth(SUMMARY_MAX_CHARS) {
        Some((cut, _)) => summary[..cut].to_string(),
        None => summary.to_string(),
    }
}

pub fn truncate_detail(text: String) -> String {
    const MAX: usize = 400;
    if text.chars().count() <= MAX {
        text
    } else {
        let mut cut: String = text.chars().take(MAX).collect();
        cut.push('…');
        cut
    }
}

/// 截断 URL 的 `?` query 与 `#` fragment。签名令牌只留在真正发出的下载请求里。
pub fn strip_url_query(url: &str) -> String {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    url[..end].to_string()
}

/// 文本里内嵌的 `http://` / `https://`，剥掉 query 与 fragment。
/// anyhow 错误链和历史 `last_error` 会把带 `?e=&t=` 的地址夹在句子中间。
pub fn redact_url_queries(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = find_http_url(rest) {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let len = url_token_len(tail);
        out.push_str(&strip_url_query(&tail[..len]));
        rest = &tail[len..];
    }
    out.push_str(rest);
    out
}

fn find_http_url(text: &str) -> Option<usize> {
    let lower = text.to_ascii_lowercase();
    let http = lower.find("http://");
    let https = lower.find("https://");
    match (http, https) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn url_token_len(text: &str) -> usize {
    text.find(|ch: char| ch.is_whitespace() || matches!(ch, ')' | '"' | '\'' | '>' | ']' | '<'))
        .unwrap_or(text.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_and_redact_drop_query_and_fragment() {
        assert_eq!(
            strip_url_query("http://h/a.cba?e=9999999999&t=SENTINEL_TOKEN"),
            "http://h/a.cba"
        );
        assert_eq!(strip_url_query("http://h/a.cba#frag"), "http://h/a.cba");
        let text = "clone_failed: error sending request for url (http://127.0.0.1:1/a.cba?e=9999999999&t=SENTINEL_TOKEN): refused (url=https://h/b.cba?e=1&t=SENTINEL_TOKEN#x)";
        let cleaned = redact_url_queries(text);
        assert!(!cleaned.contains("SENTINEL_TOKEN"), "{cleaned}");
        assert!(!cleaned.contains("t="), "{cleaned}");
        assert!(cleaned.contains("http://127.0.0.1:1/a.cba"), "{cleaned}");
        assert!(cleaned.contains("https://h/b.cba"), "{cleaned}");
        assert_eq!(truncate_detail("x".repeat(10)), "x".repeat(10));
        assert_eq!(truncate_detail("x".repeat(500)).chars().count(), 401);
    }
}
