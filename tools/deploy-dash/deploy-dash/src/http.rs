//! 本机 HTTP/1.1 小客户端（阻塞，放在后台线程上用）：问后端、数据库、rs-server、前端。
//! `request` / `request_with` 只连 127.0.0.1；`request_to` 连任意主机（远程的 stack 代理）。
//! `Connection: close`，支持 `Content-Length` 读满即返和严格校验 `Transfer-Encoding: chunked`（`0\r\n\r\n`）。
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};

use crate::json::Json;

const MAX_HEAD: usize = 64 * 1024;
const MAX_BODY: usize = 16 * 1024 * 1024;

#[derive(Debug)]
pub struct Resp {
    pub status: u16,
    pub body: String,
}

impl Resp {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn json(&self) -> Option<Json> {
        Json::parse(&self.body).ok()
    }
}

pub fn request(method: &str, port: u16, path: &str, body: Option<&str>, timeout: Duration) -> anyhow::Result<Resp> {
    request_with(method, port, path, body, &[], timeout)
}

/// 带额外请求头（头里可能有账号，调用方不要把它们写进日志）。只连 127.0.0.1。
pub fn request_with(method: &str, port: u16, path: &str, body: Option<&str>, headers: &[(&str, String)], timeout: Duration) -> anyhow::Result<Resp> {
    request_to(method, "127.0.0.1", port, path, body, headers, timeout)
}

/// 连任意主机（远程的 stack 代理）：`host` 是 IP 或计算机名，解析出几个地址就挨个试；`Host` 头照它写。其余同 `request_with`。
pub fn request_to(method: &str, host: &str, port: u16, path: &str, body: Option<&str>, headers: &[(&str, String)], timeout: Duration) -> anyhow::Result<Resp> {
    request_bytes_to(method, host, port, path, body.map(str::as_bytes), headers, timeout)
}

/// 同 [`request_to`]，但请求体是原始字节——升级传内容（最大 8 MiB 一块）走这条。
///
/// `Accept`、`Content-Type` 由调用方给（传内容时是 `application/octet-stream`，探前端首页时是 `text/html`）；没给就按 JSON。
pub fn request_bytes_to(method: &str, host: &str, port: u16, path: &str, body: Option<&[u8]>, headers: &[(&str, String)], timeout: Duration) -> anyhow::Result<Resp> {
    request_bytes_to_io(method, host, port, path, body, headers, timeout, timeout)
}

/// 同 [`request_bytes_to`]，可分别指定连接+写超时与读应答超时（长耗时上传端点调大）。
pub fn request_bytes_to_io(
    method: &str,
    host: &str,
    port: u16,
    path: &str,
    body: Option<&[u8]>,
    headers: &[(&str, String)],
    write_timeout: Duration,
    read_timeout: Duration,
) -> anyhow::Result<Resp> {
    let write_deadline = Instant::now() + write_timeout;
    let host_port = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
    let addrs: Vec<SocketAddr> = (host, port).to_socket_addrs().with_context(|| format!("认不出主机 {host}"))?.collect();
    let mut last = None;
    let mut stream = None;
    for addr in &addrs {
        let left = write_deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(addr, left.min(Duration::from_secs(3))) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last = Some(e),
        }
    }
    let Some(mut s) = stream else {
        let e = last
            .map(anyhow::Error::from)
            .unwrap_or_else(|| anyhow::anyhow!("{} 秒内没有可用地址或连接超时", write_timeout.as_secs()));
        return Err(e.context(format!("连不上 {host_port}")));
    };
    let write_left = write_deadline.saturating_duration_since(Instant::now());
    if write_left.is_zero() {
        return Err(anyhow::anyhow!("连接超时")).context(format!("连不上 {host_port}"));
    }
    s.set_write_timeout(Some(write_left))?;
    let payload = body.unwrap_or(&[]);
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\nUser-Agent: deploy-dash\r\n");
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept")) {
        head += "Accept: application/json\r\n";
    }
    for (k, v) in headers {
        head += &format!("{k}: {v}\r\n");
    }
    if body.is_some() {
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
            head += "Content-Type: application/json\r\n";
        }
        head += &format!("Content-Length: {}\r\n", payload.len());
    }
    head += "\r\n";
    s.write_all(head.as_bytes())?;
    if !payload.is_empty() {
        s.write_all(payload)?;
    }

    let read_deadline = Instant::now() + read_timeout;
    let mut raw = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    let mut head_split: Option<usize> = None;
    let mut status_code: u16 = 0;
    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;
    let mut eof = false;

    loop {
        if let Some(split) = head_split {
            let body_bytes = &raw[split + 4..];
            let no_body = status_code == 204 || status_code == 304 || (100..200).contains(&status_code) || method.eq_ignore_ascii_case("HEAD");
            if no_body {
                return Ok(Resp { status: status_code, body: String::new() });
            }
            if is_chunked {
                match dechunk_strict(body_bytes) {
                    Ok(Some(decoded)) => {
                        return Ok(Resp { status: status_code, body: String::from_utf8_lossy(&decoded).into_owned() });
                    }
                    Ok(None) => {
                        if eof {
                            bail!("分块应答不完整：缺少结束标记 0\\r\\n\\r\\n");
                        }
                    }
                    Err(msg) => bail!("分块应答格式不对：{msg}"),
                }
            } else if let Some(len) = content_length {
                if body_bytes.len() >= len {
                    return Ok(Resp { status: status_code, body: String::from_utf8_lossy(&body_bytes[..len]).into_owned() });
                }
                if eof {
                    bail!("应答不完整：Content-Length 为 {len}，只收到 {} 字节", body_bytes.len());
                }
            } else if eof {
                return Ok(Resp { status: status_code, body: String::from_utf8_lossy(body_bytes).into_owned() });
            }
        } else if eof {
            bail!("应答没有头部结束标记");
        }

        let left = read_deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            bail!("{} 秒内没有读完应答", read_timeout.as_secs());
        }
        s.set_read_timeout(Some(left))?;
        match s.read(&mut buf) {
            Ok(0) => eof = true,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if head_split.is_none() {
                    if let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        if split > MAX_HEAD {
                            bail!("应答头超过 {} KB", MAX_HEAD / 1024);
                        }
                        let header = String::from_utf8_lossy(&raw[..split]);
                        let status_line = header.lines().next().unwrap_or_default();
                        status_code = status_line.split_whitespace().nth(1).and_then(|v| v.parse().ok()).context("认不出状态行")?;
                        for line in header.lines().skip(1) {
                            if let Some((k, v)) = line.split_once(':') {
                                let k = k.trim();
                                let v = v.trim();
                                if k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked") {
                                    is_chunked = true;
                                } else if k.eq_ignore_ascii_case("content-length") {
                                    let len: usize = v.parse().context("Content-Length 不是非负整数")?;
                                    if len > MAX_BODY {
                                        bail!("应答超过 {} MB", MAX_BODY / 1024 / 1024);
                                    }
                                    content_length = Some(len);
                                }
                            }
                        }
                        head_split = Some(split);
                    } else if raw.len() > MAX_HEAD {
                        bail!("应答头超过 {} KB", MAX_HEAD / 1024);
                    }
                }
                if let Some(split) = head_split {
                    let limit = MAX_BODY + if is_chunked { 512 * 1024 } else { 0 };
                    if raw.len().saturating_sub(split + 4) > limit {
                        bail!("应答超过 {} MB", MAX_BODY / 1024 / 1024);
                    }
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::Interrupted) => continue,
            Err(e) => return Err(e).context("读应答"),
        }
    }
}

/// 严格解析 chunked 应答体：
/// - `Ok(Some(bytes))`：见到完整 `0\r\n...\r\n` 结束块；
/// - `Ok(None)`：数据尚未收齐，需继续读；
/// - `Err(msg)`：块长度非法、或块数据后缺失 CRLF（拒绝静默截断）。
fn dechunk_strict(data: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut out = Vec::with_capacity(data.len().min(MAX_BODY));
    let mut i = 0usize;
    loop {
        let Some(line_end) = data[i..].windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let size_text = std::str::from_utf8(&data[i..i + line_end]).map_err(|_| "块长度行不是合法字符".to_string())?;
        let hex_part = size_text.split(';').next().unwrap_or("").trim();
        if hex_part.is_empty() || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("非法的块长：{hex_part:?}"));
        }
        let size = usize::from_str_radix(hex_part, 16).map_err(|_| format!("块长溢出：{hex_part:?}"))?;
        i += line_end + 2;
        if size == 0 {
            // 必须看到 0 块后的空行 `\r\n`（允许中间有 trailer 头行）
            loop {
                let Some(trailer_end) = data[i..].windows(2).position(|w| w == b"\r\n") else {
                    return Ok(None);
                };
                i += trailer_end + 2;
                if trailer_end == 0 {
                    return Ok(Some(out));
                }
            }
        }
        if out.len().saturating_add(size) > MAX_BODY {
            return Err(format!("分块体超过 {} MB", MAX_BODY / 1024 / 1024));
        }
        let Some(end) = i.checked_add(size) else {
            return Err("块长度溢出".into());
        };
        if end.saturating_add(2) > data.len() {
            return Ok(None);
        }
        if &data[end..end + 2] != b"\r\n" {
            return Err("块数据后面缺少 CRLF".into());
        }
        out.extend_from_slice(&data[i..end]);
        i = end + 2;
    }
}

pub fn get(port: u16, path: &str, timeout: Duration) -> anyhow::Result<Resp> {
    request("GET", port, path, None, timeout)
}

pub fn post(port: u16, path: &str, body: &str, timeout: Duration) -> anyhow::Result<Resp> {
    request("POST", port, path, Some(body), timeout)
}

pub fn put(port: u16, path: &str, body: &str, timeout: Duration) -> anyhow::Result<Resp> {
    request("PUT", port, path, Some(body), timeout)
}

// macOS 默认只给 lo0 配置一个 IPv4 回环地址。用主机名测试 Host 透传，无需修改网卡。
#[cfg(test)]
pub(crate) const TEST_BIND: std::net::Ipv4Addr = if cfg!(target_os = "macos") { std::net::Ipv4Addr::LOCALHOST } else { std::net::Ipv4Addr::new(127, 0, 0, 2) };
#[cfg(test)]
pub(crate) const TEST_HOST: &str = if cfg!(target_os = "macos") { "localhost" } else { "127.0.0.2" };

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn dechunks_strictly() {
        let body = b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        assert_eq!(super::dechunk_strict(body), Ok(Some(b"Wikipedia".to_vec())));
        // 带 trailer 的结束块
        let with_trailer = b"4\r\nWiki\r\n0\r\nX-Checksum: ok\r\n\r\n";
        assert_eq!(super::dechunk_strict(with_trailer), Ok(Some(b"Wiki".to_vec())));
        // 缺少结束空行 0\r\n\r\n
        assert_eq!(super::dechunk_strict(b"4\r\nWiki\r\n0\r\n"), Ok(None));
        // 非法块长必须报错而不是静默截断
        assert!(super::dechunk_strict(b"xyz\r\nWiki\r\n0\r\n\r\n").is_err());
        assert!(super::dechunk_strict(b"4\r\nWikiXX0\r\n\r\n").is_err());
    }

    #[test]
    fn content_length_returns_without_waiting_for_keep_alive_close() {
        let listener = TcpListener::bind((TEST_BIND, 0)).expect("绑空闲端口");
        let port = listener.local_addr().unwrap().port();
        let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let body = r#"{"ok":true}"#;
            write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}", body.len()).unwrap();
            s.flush().unwrap();
            // 故意保持连接不关，验证客户端读满 Content-Length 就立刻返回
            let _ = hold_rx.recv_timeout(Duration::from_secs(5));
        });
        let t0 = Instant::now();
        let r = request_to("GET", TEST_HOST, port, "/v1/ping", None, &[], Duration::from_secs(4)).unwrap();
        let elapsed = t0.elapsed();
        let _ = hold_tx.send(());
        server.join().unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body, r#"{"ok":true}"#);
        assert!(elapsed < Duration::from_millis(1000), "读满 Content-Length 应立刻返回：{elapsed:?}");
    }

    #[test]
    fn incomplete_chunked_response_is_rejected() {
        let listener = TcpListener::bind((TEST_BIND, 0)).expect("绑空闲端口");
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            write!(s, "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n4\r\nWiki\r\n").unwrap();
        });
        let err = request_to("GET", TEST_HOST, port, "/x", None, &[], Duration::from_secs(3)).unwrap_err();
        server.join().unwrap();
        assert!(format!("{err:#}").contains("结束标记"), "{err:#}");
    }

    /// 二进制体（升级传内容用）：一个 1 MiB 的随机字节，服务端按 Content-Length 收齐、原样回长度。
    #[test]
    fn binary_body_round_trips() {
        let listener = TcpListener::bind((TEST_BIND, 0)).expect("绑回环地址上的空闲端口");
        let port = listener.local_addr().unwrap().port();
        let payload: Vec<u8> = (0..1024 * 1024).map(|i| (i % 256) as u8).collect();
        let expect = payload.clone();
        let server = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(s.try_clone().unwrap());
            let mut len = 0usize;
            let mut ctype = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-type:") {
                    ctype = v.trim().to_string();
                }
            }
            let mut body = vec![0u8; len];
            std::io::Read::read_exact(&mut reader, &mut body).unwrap();
            assert_eq!(body, expect, "字节一个不差");
            let mut s = s;
            let out = format!(r#"{{"got":{len},"type":"{ctype}"}}"#);
            write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}", out.len()).unwrap();
        });
        let headers = [("Content-Type", "application/octet-stream".to_string())];
        let r = request_bytes_to("PUT", TEST_HOST, port, "/v1/upgrade/sessions/s/blobs/abc?offset=0", Some(&payload), &headers, Duration::from_secs(20)).unwrap();
        server.join().unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.json().unwrap().get("got").u64(), Some(payload.len() as u64));
        assert_eq!(r.json().unwrap().get("type").str(), Some("application/octet-stream"));
    }

    /// 请求走指定主机，Host 头保留调用方传入的主机名。
    #[test]
    fn request_to_reaches_another_host() {
        let listener = TcpListener::bind((TEST_BIND, 0)).expect("绑回环地址上的空闲端口");
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(s.try_clone().unwrap());
            let mut host = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(v) = line.strip_prefix("Host:") {
                    host = v.trim().to_string();
                }
            }
            let mut s = s;
            let body = format!("{{\"host\":\"{host}\"}}");
            write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let r = request_to("GET", TEST_HOST, port, "/v1/ping", None, &[], Duration::from_secs(5)).unwrap();
        server.join().unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.json().unwrap().get("host").str(), Some(format!("{TEST_HOST}:{port}").as_str()));
        let Err(e) = request_to("GET", TEST_HOST, port, "/", None, &[], Duration::from_secs(5)) else { panic!("监听已关，应当连不上") };
        assert!(format!("{e:#}").starts_with(&format!("连不上 {TEST_HOST}:{port}")), "{e:#}");
    }

    /// 调用方给了 Accept 就只发它那一个；没给才按 JSON。
    #[test]
    fn caller_accept_replaces_the_json_default() {
        let listener = TcpListener::bind((TEST_BIND, 0)).expect("绑回环地址上的空闲端口");
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (s, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(s.try_clone().unwrap());
                let mut accepts = Vec::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("accept:") {
                        accepts.push(v.trim().to_string());
                    }
                }
                let mut s = s;
                let body = accepts.join("|");
                write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let html = [("Accept", "text/html".to_string())];
        let r = request_to("GET", TEST_HOST, port, "/", None, &html, Duration::from_secs(5)).unwrap();
        assert_eq!(r.body, "text/html");
        let r = request_to("GET", TEST_HOST, port, "/v1/ping", None, &[], Duration::from_secs(5)).unwrap();
        assert_eq!(r.body, "application/json");
        server.join().unwrap();
    }
}
