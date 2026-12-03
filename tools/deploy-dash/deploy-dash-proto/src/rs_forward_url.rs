//! 零外部依赖的 `rs-server` `/forward` 常量与纯 URL 构造器（`deploy-dash-proto` 与 `deploy-dash` 共用）。

/// 供面板选择的专业选项：`(传给 /forward 的专业码, 展示中文名)`。
pub const RS_FORWARD_MAJORS: &[(&str, &str)] = &[
    ("GY", "工艺"),
    ("DQ", "电气"),
    ("YK", "仪控"),
    ("TF", "通风"),
];

/// 供面板选择的角色选项：`(传给 /forward 的角色串, 展示中文名)`。
///
/// 注意 `rs-server` `login_from_puhua` 用 `role.to_uppercase().contains("VIEW") || role.contains("设计")`
/// 判定 `b_designer`：非设计人员必须传 `"查看"`，绝不能传 `"VIEW"`。
pub const RS_FORWARD_ROLES: &[(&str, &str)] = &[("设计", "设计"), ("查看", "查看")];

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(B64[(b0 >> 2) as usize] as char);
        out.push(B64[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn percent_encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
    }
    out
}

/// 将 `rs-server` 根地址（或带 `tab=room_tree` 等查询串的地址）改写为 `/forward?token=...`。
///
/// 未选人员或人员字段非法（含 `_` 或空串）时原样返回 `base_url`。
pub fn build_rs_forward_url_parts(
    base_url: &str,
    user_code_and_key: Option<(&str, &str)>,
    major: &str,
    role: &str,
) -> String {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let Some((raw_code, raw_key)) = user_code_and_key else {
        return trimmed.to_string();
    };
    let code = raw_code.trim();
    let key = raw_key.trim();
    if code.is_empty() || code.contains('_') || key.is_empty() || key.contains('_') {
        return trimmed.to_string();
    }
    let major = major.trim();
    let major = if major.is_empty() || major.contains('_') { "GY" } else { major };
    let role = role.trim();
    let role = if role.is_empty() || role.contains('_') { "设计" } else { role };

    let payload = format!("{code}_{major}_{role}_{key}");
    let encoded_token = encode_base64(payload.as_bytes());
    let query_token = percent_encode_query_component(&encoded_token);

    let (without_hash, hash) = match trimmed.find('#') {
        Some(idx) => (&trimmed[..idx], &trimmed[idx..]),
        None => (trimmed, ""),
    };
    let (before_query, existing_query) = match without_hash.find('?') {
        Some(idx) => (&without_hash[..idx], Some(&without_hash[idx + 1..])),
        None => (without_hash, None),
    };

    let base_origin = if let Some(scheme_idx) = before_query.find("://") {
        let after_scheme = scheme_idx + 3;
        match before_query[after_scheme..].find('/') {
            Some(rel_slash) => &before_query[..after_scheme + rel_slash],
            None => before_query,
        }
    } else {
        ""
    };

    let mut pairs: Vec<String> = existing_query
        .unwrap_or("")
        .split('&')
        .filter(|part| !part.is_empty())
        .filter(|part| {
            let key_part = part.split('=').next().unwrap_or("");
            key_part != "token"
        })
        .map(ToString::to_string)
        .collect();
    pairs.push(format!("token={query_token}"));

    format!("{base_origin}/forward?{}{hash}", pairs.join("&"))
}
