//! 手写的 HTTP/1.1 小服务端（设计第 7 节甲路）：请求行和头用 `httparse`，按 `Content-Length` 读体，
//! 每个连接只处理一个请求，应答写完就 `Connection: close`（面板的 `http.rs` 本来就是 close）。
//! 不支持请求体分块（`Transfer-Encoding`）——客户端都是自己人，体都很小。

use std::borrow::Cow;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// 请求头最多这么大。
pub const MAX_HEAD: usize = 16 * 1024;
/// 请求体最多这么大（除下面两条传内容的路由）。
pub const MAX_BODY: usize = 1024 * 1024;
/// 升级传内容那条路由的请求体上限（设计 4.5）。
pub const MAX_BLOB_BODY: usize = 8 * 1024 * 1024;
/// 网页面板老的推程序接口 `PUT /v1/services/upload` 的上限：网页按 2 MiB 一块传，留一倍余量。
pub const MAX_SERVICE_UPLOAD_BODY: usize = 4 * 1024 * 1024;
/// 元数据规则库 Excel 导入接口 `PUT /v1/meta-rules/sets/<id>/import-excel` 的请求体上限（16 MiB）。
pub const MAX_META_EXCEL_BODY: usize = 16 * 1024 * 1024;
/// 元数据规则库公称直径对照文本导入接口 `PUT /v1/meta-rules/sets/<id>/import-dn` 的请求体上限（2 MiB）。
pub const MAX_META_DN_BODY: usize = 2 * 1024 * 1024;
/// 元数据规则库规则包导入接口 `POST /v1/meta-rules/sets/import-bundle` 的请求体上限（8 MiB）。
pub const MAX_META_BUNDLE_BODY: usize = 8 * 1024 * 1024;
/// 元数据规则库电气大宗材料表导入接口 `PUT /v1/meta-rules/sets/<id>/import-dq-material` 的请求体上限（8 MiB）。
pub const MAX_META_DQ_EXCEL_BODY: usize = 8 * 1024 * 1024;
const MAX_HEADERS: usize = 48;

/// 按路径决定请求体上限。
///
/// 设计 4.5 只给 `PUT /v1/upgrade/sessions/<id>/blobs/<sha256>` 这一条路由放宽到 8 MiB；
/// `PUT /v1/services/upload` 在下线之前单给 4 MiB；元数据规则导入给 16 MiB / 8 MiB / 2 MiB；别的路由仍是 1 MiB（不然谁都能拿大请求体打过来）。
/// 判定必须在**读完头之后、读体之前**做，所以这里是独立函数而不是常量。
pub fn body_limit_for(path: &str) -> usize {
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        ["v1", "upgrade", "sessions", _, "blobs", _] => MAX_BLOB_BODY,
        ["v1", "services", "upload"] => MAX_SERVICE_UPLOAD_BODY,
        ["v1", "meta-rules", "sets", _, "import-excel"] | ["v1", "sites", _, "meta-rules", "sets", _, "import-excel"] => MAX_META_EXCEL_BODY,
        ["v1", "meta-rules", "sets", _, "import-dn"] | ["v1", "sites", _, "meta-rules", "sets", _, "import-dn"] => MAX_META_DN_BODY,
        ["v1", "meta-rules", "sets", _, "import-dq-material"] | ["v1", "sites", _, "meta-rules", "sets", _, "import-dq-material"] => MAX_META_DQ_EXCEL_BODY,
        ["v1", "meta-rules", "sets", "import-bundle"] | ["v1", "sites", _, "meta-rules", "sets", "import-bundle"] => MAX_META_BUNDLE_BODY,
        _ => MAX_BODY,
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    /// 不带查询串的路径（不解码）。带站点的写法 `/v1/sites/<名字>/<其余>` 在这里已经换成 `/v1/<其余>`
    /// （[`split_site_path`]）：请求体上限、要不要令牌、路由，看的都是这个，带不带站点结果一样。
    pub path: String,
    /// 请求行里原样的路径（不带查询串，不解码）。验签和审计用它：签的、记的是实际发来的写法。
    pub raw_path: String,
    /// 带站点的写法里 `<名字>` 那一段，原样没解码（用 [`decode_path_segment`] 解）；不带站点是 `None`。
    pub site: Option<String>,
    /// 查询串，已经按 `%XX` 和 `+` 解码。
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub peer: SocketAddr,
    pub local: SocketAddr,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn query(&self, key: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

#[derive(Clone, Debug)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Cow<'static, [u8]>,
}

pub trait IntoHtmlBody {
    fn into_html_bytes(self) -> Cow<'static, [u8]>;
}

impl IntoHtmlBody for &'static str {
    fn into_html_bytes(self) -> Cow<'static, [u8]> {
        Cow::Borrowed(self.as_bytes())
    }
}

impl IntoHtmlBody for &'static [u8] {
    fn into_html_bytes(self) -> Cow<'static, [u8]> {
        Cow::Borrowed(self)
    }
}

impl IntoHtmlBody for Cow<'static, [u8]> {
    fn into_html_bytes(self) -> Cow<'static, [u8]> {
        self
    }
}

impl IntoHtmlBody for Vec<u8> {
    fn into_html_bytes(self) -> Cow<'static, [u8]> {
        Cow::Owned(self)
    }
}

impl IntoHtmlBody for String {
    fn into_html_bytes(self) -> Cow<'static, [u8]> {
        Cow::Owned(self.into_bytes())
    }
}

impl Response {
    pub fn json(status: u16, body: String) -> Self {
        Self { status, headers: vec![("Content-Type".into(), "application/json; charset=utf-8".into())], body: Cow::Owned(body.into_bytes()) }
    }

    pub fn html(status: u16, body: impl IntoHtmlBody) -> Self {
        Self { status, headers: vec![("Content-Type".into(), "text/html; charset=utf-8".into())], body: body.into_html_bytes() }
    }

    pub fn empty(status: u16) -> Self {
        Self { status, headers: Vec::new(), body: Cow::Borrowed(&[]) }
    }

    pub fn with_header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }
}

/// 读请求出错时该回什么。
#[derive(Debug)]
pub enum ReadError {
    /// 对方没发完就断了、超时了：什么都不回，直接关。
    Gone,
    /// 回这个状态码。
    Status(u16, &'static str),
}

/// 已读完请求头、尚未读完请求体的中间态（供服务端先鉴权再读大请求体，防未授权内存放大）。
pub struct PendingBody {
    pub len: usize,
    pub limit: usize,
    pub head_deadline: tokio::time::Instant,
    pub pre_read: Vec<u8>,
}

pub async fn read_request(stream: &mut TcpStream, peer: SocketAddr, local: SocketAddr, timeout: Duration) -> Result<Request, ReadError> {
    let (mut req, pending) = read_head(stream, peer, local, timeout).await?;
    read_body(stream, &mut req, pending, timeout).await?;
    Ok(req)
}

pub async fn read_head(
    stream: &mut TcpStream,
    peer: SocketAddr,
    local: SocketAddr,
    timeout: Duration,
) -> Result<(Request, PendingBody), ReadError> {
    let mut buf: Vec<u8> = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];
    let head_deadline = tokio::time::Instant::now() + timeout;
    let (head_len, req) = loop {
        let n = match tokio::time::timeout_at(head_deadline, stream.read(&mut chunk)).await {
            Ok(Ok(n)) => n,
            _ => return Err(ReadError::Gone),
        };
        if n == 0 {
            return Err(ReadError::Gone);
        }
        buf.extend_from_slice(&chunk[..n]);
        let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
        let mut parsed = httparse::Request::new(&mut headers);
        match parsed.parse(&buf) {
            Ok(httparse::Status::Complete(len)) => {
                if len > MAX_HEAD {
                    return Err(ReadError::Status(431, "请求头太大"));
                }
                let method = parsed.method.unwrap_or("").to_string();
                let target = parsed.path.unwrap_or("/").to_string();
                let headers: Vec<(String, String)> =
                    parsed.headers.iter().map(|h| (h.name.to_string(), String::from_utf8_lossy(h.value).trim().to_string())).collect();
                let (raw_path, query) = split_target(&target);
                let (site, path) = match split_site_path(&raw_path) {
                    Some((site, path)) => (Some(site), path),
                    None => (None, raw_path.clone()),
                };
                break (len, Request { method, path, raw_path, site, query, headers, body: Vec::new(), peer, local });
            }
            Ok(httparse::Status::Partial) => {
                if buf.len() > MAX_HEAD {
                    return Err(ReadError::Status(431, "请求头太大"));
                }
            }
            Err(httparse::Error::TooManyHeaders) => return Err(ReadError::Status(431, "请求头太多")),
            Err(_) => return Err(ReadError::Status(400, "认不出的 HTTP 请求")),
        }
    };
    if req.header("transfer-encoding").is_some() {
        return Err(ReadError::Status(411, "请求体不支持分块，请带 Content-Length"));
    }
    let mut cl_iter = req.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("content-length"));
    let len: usize = match (cl_iter.next(), cl_iter.next()) {
        (None, _) => 0,
        (Some(_), Some(_)) => return Err(ReadError::Status(400, "重复的 Content-Length 头")),
        (Some((_, v)), None) => v.parse().map_err(|_| ReadError::Status(400, "Content-Length 不是数字"))?,
    };
    let limit = body_limit_for(&req.path);
    if len > limit {
        return Err(ReadError::Status(413, "请求体太大"));
    }
    let pre_read = buf.split_off(head_len);
    Ok((req, PendingBody { len, limit, head_deadline, pre_read }))
}

pub async fn read_body(
    stream: &mut TcpStream,
    req: &mut Request,
    pending: PendingBody,
    timeout: Duration,
) -> Result<(), ReadError> {
    let PendingBody { len, limit, head_deadline, mut pre_read } = pending;
    if len == 0 {
        req.body = Vec::new();
        return Ok(());
    }
    let is_upload = limit > MAX_BODY;
    let body_max_deadline = if is_upload {
        tokio::time::Instant::now() + (timeout * 10).max(Duration::from_secs(300))
    } else {
        head_deadline
    };
    let mut chunk = [0u8; 8192];
    if pre_read.len() < len {
        pre_read.reserve(len - pre_read.len());
    }
    while pre_read.len() < len {
        let now = tokio::time::Instant::now();
        if now >= body_max_deadline {
            return Err(ReadError::Gone);
        }
        let step_deadline = if is_upload {
            (now + timeout).min(body_max_deadline)
        } else {
            body_max_deadline
        };
        let n = match tokio::time::timeout_at(step_deadline, stream.read(&mut chunk)).await {
            Ok(Ok(n)) => n,
            _ => return Err(ReadError::Gone),
        };
        if n == 0 {
            return Err(ReadError::Gone);
        }
        pre_read.extend_from_slice(&chunk[..n]);
    }
    pre_read.truncate(len);
    req.body = pre_read;
    Ok(())
}

pub async fn write_response(stream: &mut TcpStream, resp: &Response) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", resp.status, reason(resp.status));
    for (k, v) in &resp.headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    if resp.status != 304 {
        head.push_str(&format!("Content-Length: {}\r\n", resp.body.len()));
    }
    head.push_str("Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await?;
    if resp.status != 304 && !resp.body.is_empty() {
        stream.write_all(&resp.body).await?;
    }
    stream.flush().await?;
    let _ = stream.shutdown().await;
    Ok(())
}

/// 出错应答写完后，把对方还在发的东西读掉（最多 2 秒 / 单次静默 250ms / 16 MiB）再关：
/// 直接关一个还有没读的数据的连接，Windows 会发 RST，对方可能连应答都收不到。
pub async fn linger(stream: &mut TcpStream) {
    let mut sink = [0u8; 8192];
    let mut total = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while total < 16 * 1024 * 1024 {
        let idle = (tokio::time::Instant::now() + Duration::from_millis(250)).min(deadline);
        match tokio::time::timeout_at(idle, stream.read(&mut sink)).await {
            Ok(Ok(n)) if n > 0 => total += n,
            _ => break,
        }
    }
}

pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Payload Too Large",
        428 => "Precondition Required",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Status",
    }
}

/// `/v1/status?since=3&summary=1` → (`/v1/status`, [("since","3"),("summary","1")])。
pub fn split_target(target: &str) -> (String, Vec<(String, String)>) {
    let (path, q) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };
    let query = q
        .split('&')
        .filter(|kv| !kv.is_empty())
        .map(|kv| match kv.split_once('=') {
            Some((k, v)) => (percent_decode(k), percent_decode(v)),
            None => (percent_decode(kv), String::new()),
        })
        .collect();
    (path.to_string(), query)
}

/// 带站点的写法 `/v1/sites/<名字>/<其余>` → (`<名字>` 那一段, `/v1/<其余>`)；不是这种写法是 `None`。
///
/// - 按路由的切法分段（空段不算）。`<其余>` 不能是空的：`/v1/sites`、`/v1/sites/<一段>` 是代理自己的接口。
/// - 只切一次：`<其余>` 里再出现 `sites/…` 不再认。
/// - 名字那一段原样给出、不解码：先切分再解码（[`decode_path_segment`]），编码过的斜杠才不会被当成分隔。
/// - 结尾有没有斜杠照原样留着，路由自己会去掉。
pub fn split_site_path(path: &str) -> Option<(String, String)> {
    let mut parts = path.split('/').filter(|s| !s.is_empty());
    if parts.next() != Some("v1") || parts.next() != Some("sites") {
        return None;
    }
    let site = parts.next()?;
    let rest: Vec<&str> = parts.collect();
    if rest.is_empty() {
        return None;
    }
    let tail = if path.ends_with('/') { "/" } else { "" };
    Some((site.to_string(), format!("/v1/{}{tail}", rest.join("/"))))
}

/// 解路径里的一段（`%XX`）。和查询串不同：`+` 就是加号，不是空格；
/// `%` 后面不是两位十六进制、或者解出来不是 UTF-8，都算写错了（`None`），不去猜。
pub fn decode_path_segment(seg: &str) -> Option<String> {
    let bytes = seg.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = |c: u8| (c as char).to_digit(16);
            let (h, l) = (hex(*bytes.get(i + 1)?)?, hex(*bytes.get(i + 2)?)?);
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// 解 `%XX` 和 `+`（查询串里 `+` 是空格）。坏的 `%` 原样留着；解出来不是 UTF-8 的字节换成 U+FFFD。
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = |c: u8| (c as char).to_digit(16);
                match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 3;
                    }
                    _ => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 把文字编成查询串里的值（客户端、单测用）。
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_and_decodes_query() {
        let (p, q) = split_target("/v1/fs/probe?path=D%3A%5CAVEVA%5C%E5%B7%A5%E7%A8%8B&x=a+b&flag");
        assert_eq!(p, "/v1/fs/probe");
        assert_eq!(q[0], ("path".to_string(), "D:\\AVEVA\\工程".to_string()));
        assert_eq!(q[1], ("x".to_string(), "a b".to_string()));
        assert_eq!(q[2], ("flag".to_string(), String::new()));
    }

    #[test]
    fn bad_percent_is_kept() {
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz1"), "%zz1");
        assert_eq!(percent_decode("%4"), "%4");
        assert_eq!(percent_decode("%41"), "A");
    }

    #[test]
    fn encode_round_trips() {
        let s = "D:\\AVEVA\\Projects\\工程 1";
        assert_eq!(percent_decode(&percent_encode(s)), s);
    }

    #[test]
    fn only_the_two_upload_routes_get_a_larger_body_limit() {
        let sha = "a".repeat(64);
        let blob = format!("/v1/upgrade/sessions/u20261113-031200-a1b2/blobs/{sha}");
        assert_eq!(body_limit_for(&blob), MAX_BLOB_BODY);
        assert_eq!(body_limit_for("/v1/upgrade/inventory"), MAX_BODY);
        assert_eq!(body_limit_for("/v1/upgrade/sessions"), MAX_BODY);
        assert_eq!(body_limit_for("/v1/upgrade/sessions/x"), MAX_BODY);
        assert_eq!(body_limit_for("/v1/upgrade/sessions/x/manifest"), MAX_BODY);
        assert_eq!(body_limit_for("/v1/jobs"), MAX_BODY, "别的路由一律 1 MiB");
        assert_eq!(body_limit_for(&format!("/v1/upgrade/sessions/x/blobs/{sha}/extra")), MAX_BODY, "多一段就不是那条路由");
        assert_eq!(body_limit_for("/v1/upgrade/sessions//blobs/x"), MAX_BODY, "空段不算");
        assert_eq!(MAX_BLOB_BODY, 8 * 1024 * 1024);

        assert_eq!(body_limit_for("/v1/services/upload"), MAX_SERVICE_UPLOAD_BODY);
        assert_eq!(body_limit_for("/v1/services/upload/"), MAX_SERVICE_UPLOAD_BODY, "末尾斜杠一样");
        assert_eq!(body_limit_for("/v1/services/upgrade"), MAX_BODY);
        assert_eq!(body_limit_for("/v1/services/upload/x"), MAX_BODY);
        assert_eq!(MAX_SERVICE_UPLOAD_BODY, 4 * 1024 * 1024, "网页一块 2 MiB，留一倍余量");

        assert_eq!(body_limit_for("/v1/meta-rules/sets/s1/import-excel"), MAX_META_EXCEL_BODY);
        assert_eq!(body_limit_for("/v1/sites/alpha/meta-rules/sets/s1/import-excel"), MAX_META_EXCEL_BODY);
        assert_eq!(body_limit_for("/v1/meta-rules/sets/s1/import-dn"), MAX_META_DN_BODY);
        assert_eq!(body_limit_for("/v1/sites/alpha/meta-rules/sets/s1/import-dn"), MAX_META_DN_BODY);
        assert_eq!(body_limit_for("/v1/meta-rules/sets/import-bundle"), MAX_META_BUNDLE_BODY);
        assert_eq!(body_limit_for("/v1/sites/alpha/meta-rules/sets/import-bundle"), MAX_META_BUNDLE_BODY);
        assert_eq!(body_limit_for("/v1/meta-rules/state"), MAX_BODY);
        assert_eq!(body_limit_for("/v1/meta-rules/sets/s1/classes"), MAX_BODY);
    }

    #[test]
    fn site_paths_split_once_and_only_with_something_after_the_name() {
        let split = |p: &str| split_site_path(p).map(|(site, rest)| format!("{site} | {rest}"));
        assert_eq!(split("/v1/sites/A/status").as_deref(), Some("A | /v1/status"));
        assert_eq!(split("/v1/sites/A/jobs/12/output").as_deref(), Some("A | /v1/jobs/12/output"));
        // 名字那一段原样给出，不解码；编码过的斜杠不当分隔
        assert_eq!(split("/v1/sites/%E7%A4%BA%E4%BE%8B%20A%2FB/status").as_deref(), Some("%E7%A4%BA%E4%BE%8B%20A%2FB | /v1/status"));
        // 空段不算（和路由一样）；结尾的斜杠留着
        assert_eq!(split("//v1//sites//A//fs//probe/").as_deref(), Some("A | /v1/fs/probe/"));
        // 只切一次
        assert_eq!(split("/v1/sites/A/sites/B/status").as_deref(), Some("A | /v1/sites/B/status"));
        // 名字后面没东西：是代理自己的接口，不是带站点的写法
        for p in ["/v1/sites", "/v1/sites/", "/v1/sites/A", "/v1/sites/A/", "/v1/sites/new-defaults", "/v1/status", "/", "", "/v2/sites/A/status", "/sites/A/status", "/v1/site/A/status"] {
            assert_eq!(split_site_path(p), None, "{p}");
        }
    }

    #[test]
    fn path_segments_decode_strictly() {
        assert_eq!(decode_path_segment("AvevaMarineSample").as_deref(), Some("AvevaMarineSample"));
        assert_eq!(decode_path_segment("%E7%A4%BA%E4%BE%8B%20%E4%BA%8C%E6%9C%9F").as_deref(), Some("示例 二期"));
        assert_eq!(decode_path_segment("A+B").as_deref(), Some("A+B"), "路径里的加号就是加号");
        assert_eq!(decode_path_segment("A%2bB%2Fc").as_deref(), Some("A+B/c"), "十六进制不分大小写");
        assert_eq!(decode_path_segment("").as_deref(), Some(""));
        let name = "示例 A+B/二期:扩建";
        assert_eq!(decode_path_segment(&percent_encode(name)).as_deref(), Some(name));
        for bad in ["%", "%4", "A%", "%zz", "%4g", "100%", "%FF", "%E7%A4"] {
            assert_eq!(decode_path_segment(bad), None, "{bad}");
        }
    }

    #[test]
    fn html_response_borrows_static_without_copying() {
        let r = Response::html(200, "<h1>ok</h1>");
        assert!(matches!(r.body, Cow::Borrowed(_)));
        assert_eq!(r.body.as_ref(), b"<h1>ok</h1>");
    }

    #[tokio::test]
    async fn duplicate_content_length_is_rejected_with_400() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (mut s, peer) = listener.accept().await.unwrap();
            let local = s.local_addr().unwrap();
            read_request(&mut s, peer, local, Duration::from_secs(2)).await
        });
        let mut cli = TcpStream::connect(addr).await.unwrap();
        cli.write_all(b"POST /v1/jobs HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\nContent-Length: 4\r\n\r\n{}").await.unwrap();
        let res = srv.await.unwrap();
        assert!(matches!(res, Err(ReadError::Status(400, _))));
    }

    /// 只发请求头，看读完头时认成了什么。
    async fn head_of(request_line: &str, content_length: usize) -> Result<(Request, PendingBody), ReadError> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (mut s, peer) = listener.accept().await.unwrap();
            let local = s.local_addr().unwrap();
            read_head(&mut s, peer, local, Duration::from_secs(2)).await
        });
        let mut cli = TcpStream::connect(addr).await.unwrap();
        cli.write_all(format!("{request_line} HTTP/1.1\r\nHost: x\r\nContent-Length: {content_length}\r\n\r\n").as_bytes()).await.unwrap();
        srv.await.unwrap()
    }

    /// 带站点的写法在读完请求头时就切开：请求体上限按去掉站点之后的路径算；原样的路径和站点那一段另外记着。
    #[tokio::test]
    async fn site_paths_are_split_when_the_head_is_read() {
        let two_mib = 2 * 1024 * 1024;
        let Ok((req, pending)) = head_of("PUT /v1/sites/%E7%A4%BA%E4%BE%8B/services/upload?service=backend", two_mib).await else {
            panic!("带站点的上传要认得出，上限和不带站点一样是 4 MiB");
        };
        assert_eq!((req.path.as_str(), req.raw_path.as_str()), ("/v1/services/upload", "/v1/sites/%E7%A4%BA%E4%BE%8B/services/upload"));
        assert_eq!(req.site.as_deref(), Some("%E7%A4%BA%E4%BE%8B"));
        assert_eq!((pending.len, pending.limit), (two_mib, MAX_SERVICE_UPLOAD_BODY));
        assert_eq!(req.query("service"), Some("backend"), "查询串不动");

        // 不带站点：两个路径一样，没有站点
        let Ok((req, pending)) = head_of("PUT /v1/services/upload", two_mib).await else {
            panic!("不带站点的上传照旧");
        };
        assert_eq!((req.path.as_str(), req.raw_path.as_str(), req.site.as_deref()), ("/v1/services/upload", "/v1/services/upload", None));
        assert_eq!(pending.limit, MAX_SERVICE_UPLOAD_BODY);

        // 带站点不会放宽别的路由：1 MiB 的上限照旧
        assert!(matches!(head_of("POST /v1/sites/A/jobs", two_mib).await, Err(ReadError::Status(413, _))));
        assert!(matches!(head_of("POST /v1/jobs", two_mib).await, Err(ReadError::Status(413, _))));
    }
}
