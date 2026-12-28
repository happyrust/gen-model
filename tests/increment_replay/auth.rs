//! Only attach fresh, externally issued tickets to guarded requests to the
//! loopback test service. No ticket material may enter test logs or DB traffic.
use reqwest::header::{AUTHORIZATION, HeaderValue};
use std::path::{Path, PathBuf};

const TICKET_FILE: &str = "AIOS_REPLAY_TICKET_FILE";

fn read_ticket(path: &Path) -> Result<HeaderValue, &'static str> {
    let canonical = path.canonicalize().map_err(|_| "无法解析回放票据路径")?;
    let repo = super::harness::repo()
        .canonicalize()
        .map_err(|_| "无法解析仓库路径")?;
    if !path.is_absolute() || canonical.starts_with(repo) || path.is_symlink() {
        return Err("请使用仓库外的绝对票据路径");
    }
    let file = std::fs::File::open(canonical).map_err(|_| "无法打开回放票据文件")?;
    let meta = file.metadata().map_err(|_| "无法检查回放票据文件")?;
    if !meta.is_file() || meta.len() > 16384 {
        return Err("回放票据文件类型或长度不正确");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err("仅允许当前用户读写票据文件");
        }
    }
    use std::io::Read;
    let mut text = String::new();
    file.take(16385)
        .read_to_string(&mut text)
        .map_err(|_| "无法读取回放票据")?;
    let ticket = text.trim();
    if ticket.is_empty() || text.len() > 16384 || ticket.bytes().any(|c| c.is_ascii_whitespace()) {
        return Err("请提供单个有效的模型票据");
    }
    let mut header =
        HeaderValue::from_str(&format!("Bearer {ticket}")).map_err(|_| "模型票据格式无效")?;
    header.set_sensitive(true);
    Ok(header)
}

pub(crate) fn ticket_file() -> Option<PathBuf> {
    std::env::var_os(TICKET_FILE).map(PathBuf::from)
}

pub(crate) fn attach(request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    attach_from(request, ticket_file().as_deref())
}

pub(crate) fn attach_from(
    request: reqwest::RequestBuilder,
    path: Option<&Path>,
) -> reqwest::RequestBuilder {
    let Some(path) = path else { return request };
    let value = read_ticket(path).unwrap_or_else(|msg| panic!("{TICKET_FILE}：{msg}"));
    request.header(AUTHORIZATION, value)
}

pub(crate) fn assert_authorized(status: u16, route: &str) {
    match status {
        401 => panic!(
            "受控接口 {route} 返回 401，模型票据缺失、无效或过期，请检查 {TICKET_FILE} 和续签状态"
        ),
        403 => panic!(
            "受控接口 {route} 返回 403，操作范围未获授权或归属不明，请核对 SITE、设计库和目标，{TICKET_FILE} 仅提供身份"
        ),
        _ => {}
    }
}

pub(crate) fn require_preflight(status: u16, reply: &serde_json::Value) {
    const ROUTE: &str = "site-access/check";
    assert_authorized(status, ROUTE);
    match status {
        200 if reply.get("allowed").and_then(serde_json::Value::as_bool) == Some(true) => {}
        409 | 422 => panic!("SITE 预检返回 {status}，请核对项目、MDB、命名空间和操作范围"),
        503 => panic!("SITE 预检返回 503，请检查模型服务验签配置和权限数据源"),
        _ => panic!("SITE 预检未明确允许操作，HTTP {status}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn reopens_rotated_ticket_and_marks_header_sensitive() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(read_ticket(file.path()).is_err());
        writeln!(file, "first").unwrap();
        let h = read_ticket(file.path()).unwrap();
        assert!(h.is_sensitive());
        std::fs::write(file.path(), "second\n").unwrap();
        assert_ne!(h, read_ticket(file.path()).unwrap());
        std::fs::write(file.path(), "a\nb").unwrap();
        assert!(read_ticket(file.path()).is_err());
        std::fs::write(file.path(), vec![b'x'; 16385]).unwrap();
        assert!(read_ticket(file.path()).is_err());
    }

    #[test]
    fn a_repository_file_is_never_a_ticket() {
        let path = super::super::harness::repo().join("Cargo.toml");
        assert_eq!(
            read_ticket(&path).unwrap_err(),
            "请使用仓库外的绝对票据路径"
        );
    }

    #[test]
    fn auth_errors_cannot_pass_as_expected_application_errors() {
        for code in [401, 403] {
            assert!(std::panic::catch_unwind(|| assert_authorized(code, "test")).is_err());
        }
        assert_authorized(503, "test");
    }

    #[test]
    fn preflight_requires_explicit_authorization_and_redacts_failures() {
        use serde_json::json;
        require_preflight(200, &json!({"allowed":true}));
        for status in [200, 204, 401, 403, 409, 422, 503] {
            let body = json!({"allowed":false,"detail":"private-data"});
            let failure =
                std::panic::catch_unwind(|| require_preflight(status, &body)).unwrap_err();
            let message = failure
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| failure.downcast_ref::<&str>().copied())
                .expect("预检拒绝时应提供文字诊断");
            assert!(message.contains(&status.to_string()));
            assert!(!message.contains("private-data"));
        }
        for body in [json!(null), json!({}), json!({"allowed":"true"})] {
            assert!(std::panic::catch_unwind(|| require_preflight(200, &body)).is_err());
        }
    }
}
