//! `GET /v1/config`：配置摘要（设计 4.5），只给白名单字段。有 `stack.toml` 就读它（`[backend.env]`、`[rs_server.env]` 一概不读不发，
//! `[backend.config_set]` 只读房间那两项）；没有（mock、还没配置）就从最新快照里凑。
//! 以及 `PUT /v1/config/project` 的校验（REVIEW C9：`dir` 只能是一段名字、`code` 是整数）。

use std::path::Path;

use deploy_dash_proto as proto;
use proto::{BackendConfigInfo, ConfigSummary, DatabaseConfigSummary, FsConfig, GuardConfig, InitConfig, ListenConfig, ProjectForm, ProjectInfo, RoomsConfig, ServiceConfig, SvcName};

use crate::backend::StackState;

pub fn summary(stack_toml: &Path, root: &Path, snap: Option<&StackState>, browse_roots: &[String], agent_version: &str) -> ConfigSummary {
    let mut out = match std::fs::read_to_string(stack_toml).ok().and_then(|t| t.trim_start_matches('\u{feff}').parse::<toml::Table>().ok()) {
        Some(t) => from_toml(&t, root),
        None => from_snapshot(snap),
    };
    out.schema = proto::SCHEMA;
    out.agent_version = agent_version.to_string();
    if let Some(s) = snap {
        out.backend_config.drift = s.drift.clone();
        if !out.backend_config.generated {
            out.backend_config.generated = s.backend_config_generated;
        }
    }
    out.fs = FsConfig { browse_roots: browse_roots.to_vec() };
    out
}

fn text(v: Option<&toml::Value>) -> String {
    match v {
        Some(toml::Value::String(s)) => s.clone(),
        Some(toml::Value::Integer(i)) => i.to_string(),
        Some(toml::Value::Float(f)) => f.to_string(),
        Some(toml::Value::Boolean(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn num(v: Option<&toml::Value>) -> f64 {
    match v {
        Some(toml::Value::Integer(i)) => *i as f64,
        Some(toml::Value::Float(f)) => *f,
        _ => 0.0,
    }
}

fn read_toml_file(path: &Path) -> Option<toml::Table> {
    std::fs::read_to_string(path).ok()?.trim_start_matches('\u{feff}').parse::<toml::Table>().ok()
}

fn resolve_cfg_path(root: &Path, raw: &str) -> std::path::PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() { p.to_path_buf() } else { root.join(p) }
}

/// 后端配置里管房间的两个键：本站点有没有房间、房间名称关键字。
const ROOM_ENABLED_KEY: &str = "room_enabled";
const ROOM_KEY_WORD_KEY: &str = "room_key_word";

/// 房间那两项此刻算什么：生成的后端配置里写了就是它（后端读的就是这份），没生成或没写看
/// `[backend.config_set]`（下次生成时带进去），再没有看模板；都没写就是有房间、关键字不知道。
fn rooms_from(backend: Option<&toml::Table>, work_dbopt: &Path, root: &Path) -> RoomsConfig {
    let config_set = backend.and_then(|b| b.get("config_set")).and_then(|v| v.as_table()).cloned();
    let template = backend
        .map(|b| text(b.get("config_template")))
        .filter(|s| !s.trim().is_empty())
        .map(|s| read_toml_file(&resolve_cfg_path(root, s.trim())));
    let sources: Vec<toml::Table> = [read_toml_file(work_dbopt), config_set, template.flatten()].into_iter().flatten().collect();
    let first = |key: &str| sources.iter().find_map(|t| t.get(key).cloned());
    RoomsConfig {
        enabled: first(ROOM_ENABLED_KEY).and_then(|v| v.as_bool()).unwrap_or(true),
        key_words: first(ROOM_KEY_WORD_KEY)
            .and_then(|v| v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()))
            .unwrap_or_default(),
    }
}

/// 四个服务的缺省端口，顺序同 `SvcName::ALL`（数据库、后端、rs-server、前端）。配置里没写端口时用它；
/// 多站点的占用表和「建议一组空闲端口」（`sites.rs`）也从这一组算起。
pub const DEFAULT_PORTS: [u16; 4] = [8009, 8022, 9098, 3100];

fn from_toml(t: &toml::Table, root: &Path) -> ConfigSummary {
    let section = |name: &str| t.get(name).and_then(|v| v.as_table());
    let project = section("project").map(|p| ProjectInfo {
        e3d_root: text(p.get("e3d_root")),
        name: text(p.get("name")),
        dir: text(p.get("dir")),
        code: text(p.get("code")),
        mdb: Some(text(p.get("mdb"))).filter(|m| !m.is_empty()).unwrap_or_else(|| "ALL".into()),
        e3d_version: text(p.get("e3d_version")),
    });
    // 缺省端口和开关同 dash2 的 parse_stack_toml：数据库、后端缺省开；rs-server、前端要有那一节且没写 enabled = false
    let services = SvcName::ALL
        .iter()
        .zip(DEFAULT_PORTS)
        .map(|(svc, port)| {
            let s = section(svc.as_str());
            let explicit_off = s.and_then(|s| s.get("enabled")).and_then(|v| v.as_bool()) == Some(false);
            let enabled = match svc {
                SvcName::Database | SvcName::Backend => !explicit_off,
                _ => s.is_some() && !explicit_off,
            };
            let port = s.and_then(|s| s.get("port")).and_then(|v| v.as_integer()).and_then(|p| u16::try_from(p).ok()).unwrap_or(port);
            ServiceConfig { name: *svc, enabled, port }
        })
        .collect();
    let db_sec = section("database");
    let db_host = db_sec.map(|s| text(s.get("host"))).unwrap_or_default().trim().to_string();
    let db_host = if db_host.is_empty() { "127.0.0.1".into() } else { db_host };
    let mut db_user = db_sec.map(|s| text(s.get("user"))).unwrap_or_default().trim().to_string();
    let mut db_pass_set = db_sec.and_then(|s| s.get("password")).and_then(|v| v.as_str()).is_some_and(|v| !v.is_empty());
    let be_work_dbopt = section("backend")
        .map(|b| text(b.get("work_dir")))
        .filter(|s| !s.trim().is_empty())
        .map(|s| resolve_cfg_path(root, s.trim()).join("DbOption.toml"))
        .unwrap_or_else(|| root.join("work/backend/DbOption.toml"));
    if db_user.is_empty() || !db_pass_set {
        let tmpl = section("backend")
            .map(|b| text(b.get("config_template")))
            .filter(|s| !s.is_empty())
            .map(|s| resolve_cfg_path(root, &s));
        for cand in [Some(be_work_dbopt.clone()), tmpl].into_iter().flatten() {
            if let Some(tbl) = read_toml_file(&cand) {
                if db_user.is_empty() {
                    let u = text(tbl.get("v_user")).trim().to_string();
                    if !u.is_empty() {
                        db_user = u;
                    }
                }
                if !db_pass_set && tbl.get("v_password").and_then(|v| v.as_str()).is_some_and(|v| !v.is_empty()) {
                    db_pass_set = true;
                }
            }
        }
    }
    let guard = section("guard");
    let g = |k: &str| num(guard.and_then(|g| g.get(k)));
    let ints = |v: Option<&toml::Value>| -> Vec<i64> { v.and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_integer()).collect()).unwrap_or_default() };
    let init = section("init");
    let min_disk = g("min_disk_free_gb");
    ConfigSummary {
        schema: proto::SCHEMA,
        agent_version: String::new(),
        project,
        project_defaults: None,
        services,
        listen: ListenConfig { loopback_only: section("listen").and_then(|l| l.get("loopback_only")).and_then(|v| v.as_bool()).unwrap_or(false) },
        database: DatabaseConfigSummary { host: db_host, user: db_user, password_set: db_pass_set },
        guard: GuardConfig {
            min_commit_free_gb: g("min_commit_free_gb"),
            abort_commit_free_gb: g("abort_commit_free_gb"),
            max_backend_gb: g("max_backend_gb"),
            min_disk_free_gb: if min_disk > 0.0 { min_disk } else { 2.0 },
            protect_ports: ints(guard.and_then(|g| g.get("protect_ports"))).into_iter().filter_map(|p| u16::try_from(p).ok()).collect(),
        },
        init: InitConfig {
            dbnums: ints(init.and_then(|i| i.get("dbnums"))).into_iter().filter_map(|d| u32::try_from(d).ok()).collect(),
            auto_new: init.and_then(|i| i.get("auto_new")).and_then(|v| v.as_bool()).unwrap_or(false),
        },
        backend_config: BackendConfigInfo { generated: be_work_dbopt.is_file(), drift: Vec::new() },
        fs: FsConfig::default(),
        rooms: rooms_from(section("backend"), &be_work_dbopt, root),
    }
}

fn from_snapshot(snap: Option<&StackState>) -> ConfigSummary {
    let Some(s) = snap else { return ConfigSummary::default() };
    let mut services: Vec<ServiceConfig> = s.services.iter().map(|x| ServiceConfig { name: x.svc, enabled: x.enabled, port: x.port }).collect();
    services.sort_by_key(|x| x.name.index().unwrap_or(usize::MAX));
    ConfigSummary {
        project: s.project.clone(),
        services,
        guard: GuardConfig {
            min_commit_free_gb: s.guard.min_commit_free_gb,
            abort_commit_free_gb: s.guard.abort_commit_free_gb,
            max_backend_gb: s.guard.max_backend_gb,
            min_disk_free_gb: s.guard.min_disk_free_gb,
            protect_ports: Vec::new(),
        },
        backend_config: BackendConfigInfo { generated: s.backend_config_generated, drift: Vec::new() },
        ..Default::default()
    }
}

/// `[project]` 的值合不合规矩：会被写进 stack.toml 的双引号字符串里，不许有引号、反斜杠以外的控制字符；
/// `dir` 只能是一段名字；`code` 是整数（可空）。
pub fn check_project(p: &ProjectForm) -> Result<(), String> {
    let fields = [("e3d_root", &p.e3d_root), ("name", &p.name), ("dir", &p.dir), ("code", &p.code), ("mdb", &p.mdb), ("e3d_version", &p.e3d_version)];
    for (k, v) in fields {
        if v.len() > 260 {
            return Err(format!("{k} 太长"));
        }
        if v.chars().any(|c| c.is_control() || c == '"') {
            return Err(format!("{k} 里不能有引号和控制字符"));
        }
    }
    if p.dir.contains(['\\', '/', ':']) || p.dir == ".." || p.dir == "." {
        return Err("dir 只能是一段文件夹名字（不带斜杠）".into());
    }
    if !p.code.trim().is_empty() && !p.code.trim().chars().all(|c| c.is_ascii_digit()) {
        return Err("code 要是整数".into());
    }
    for (k, v) in [("name", &p.name), ("mdb", &p.mdb), ("e3d_version", &p.e3d_version)] {
        if v.contains(['\\', '/']) {
            return Err(format!("{k} 里不能有斜杠"));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct ServicesPortUpdate {
    pub database: u16,
    pub backend: u16,
    pub rs_server: u16,
    pub frontend: u16,
    #[serde(default)]
    pub loopback_only: bool,
    #[serde(default)]
    pub stack_name: Option<String>,
    #[serde(default)]
    pub reset_work: bool,
    #[serde(default)]
    pub database_host: Option<String>,
    #[serde(default)]
    pub database_user: Option<String>,
    #[serde(default)]
    pub database_password: Option<String>,
    /// 本站点有没有房间；不传 = 不改。写进 `[backend.config_set]`，已生成的后端配置一并改。
    #[serde(default)]
    pub room_enabled: Option<bool>,
    /// 房间名称关键字（含任一个即可）；不传 = 不改。写法同 `room_enabled`。
    #[serde(default)]
    pub room_key_words: Option<Vec<String>>,
}

/// 房间名称关键字：去掉两头空白、丢掉空的、去重。至少留一个，最多 16 个，每个最多 32 个字符；
/// 不许有引号、反斜杠和控制字符（stack.ps1 的 TOML 读法只认一行写完的简单字符串）。
fn check_room_key_words(words: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for w in words.iter().map(|w| w.trim()).filter(|w| !w.is_empty()) {
        if w.chars().count() > 32 {
            return Err(format!("房间关键字「{w}」太长（最多 32 个字符）"));
        }
        if w.chars().any(|c| c.is_control() || c == '"' || c == '\\') {
            return Err(format!("房间关键字「{w}」里不能有引号、反斜杠或控制字符"));
        }
        if !out.iter().any(|x| x == w) {
            out.push(w.to_string());
        }
    }
    if out.is_empty() {
        return Err("房间关键字至少要有一个（如 -RM）".into());
    }
    if out.len() > 16 {
        return Err("房间关键字最多 16 个".into());
    }
    Ok(out)
}

fn toml_str_array(items: &[String]) -> String {
    format!("[{}]", items.iter().map(|s| toml_quote_str(s)).collect::<Vec<_>>().join(", "))
}

/// 一行里字符串和注释以外的方括号净开了几层：大于 0 就是数组没在这一行收口。
fn open_brackets(text: &str) -> i32 {
    let mut depth = 0;
    let mut quote: Option<char> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some('"') if c == '\\' => {
                chars.next();
            }
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '"' | '\'' => quote = Some(c),
                '#' => break,
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            },
        }
    }
    depth
}

/// 第 `key_idx` 行那个值写到哪一行为止（不含）：多行数组要连着下面几行一起换掉；配不上右方括号就只算这一行。
fn value_end(lines: &[String], key_idx: usize) -> usize {
    let mut depth = lines[key_idx].split_once('=').map_or(0, |(_, v)| open_brackets(v));
    let mut end = key_idx + 1;
    while depth > 0 && end < lines.len() {
        depth += open_brackets(&lines[end]);
        end += 1;
    }
    if depth == 0 { end } else { key_idx + 1 }
}

fn set_toml_top_level_kv(src: &str, key: &str, value_literal: &str) -> String {
    let eol = if src.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = src.lines().map(|l| l.to_string()).collect();
    let mut first_sec = lines.len();
    let mut key_idx: Option<usize> = None;
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && !trimmed.starts_with("[[") {
            first_sec = idx;
            break;
        }
        if !trimmed.starts_with('#') && !trimmed.is_empty() {
            if let Some((k, _)) = trimmed.split_once('=') {
                if k.trim() == key {
                    key_idx = Some(idx);
                    break;
                }
            }
        }
    }
    let new_line = format!("{key} = {value_literal}");
    if let Some(i) = key_idx {
        let end = value_end(&lines, i);
        lines[i] = new_line;
        lines.drain(i + 1..end);
    } else {
        lines.insert(first_sec, new_line);
    }
    let mut out = lines.join(eol);
    if src.ends_with('\n') && !out.ends_with('\n') {
        out.push_str(eol);
    }
    out
}

fn has_toml_section(src: &str, section: &str) -> bool {
    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && !trimmed.starts_with("[[")
            && let Some(end) = trimmed.find(']')
            && trimmed[1..end].trim() == section
        {
            return true;
        }
    }
    false
}

fn remove_toml_section_key(src: &str, section: &str, key: &str) -> String {
    let eol = if src.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = src.lines().map(|l| l.to_string()).collect();
    let mut in_sec = false;
    let mut remove_idx: Option<usize> = None;
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && !trimmed.starts_with("[[") {
            if let Some(end) = trimmed.find(']') {
                let name = trimmed[1..end].trim();
                if in_sec {
                    break;
                }
                if name == section {
                    in_sec = true;
                }
            }
        } else if in_sec && !trimmed.starts_with('#') && !trimmed.is_empty()
            && let Some((k, _)) = trimmed.split_once('=')
            && k.trim() == key
        {
            remove_idx = Some(idx);
            break;
        }
    }
    if let Some(i) = remove_idx {
        lines.remove(i);
    }
    let mut out = lines.join(eol);
    if src.ends_with('\n') && !out.ends_with('\n') {
        out.push_str(eol);
    }
    out
}

fn set_toml_section_kv(src: &str, section: &str, key: &str, value_literal: &str) -> String {
    let eol = if src.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = src.lines().map(|l| l.to_string()).collect();
    let mut in_sec = false;
    let mut sec_start: Option<usize> = None;
    let mut sec_end: usize = lines.len();
    let mut key_idx: Option<usize> = None;
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && !trimmed.starts_with("[[") {
            if let Some(end) = trimmed.find(']') {
                let name = trimmed[1..end].trim();
                if in_sec {
                    sec_end = idx;
                    break;
                }
                if name == section {
                    in_sec = true;
                    sec_start = Some(idx);
                }
            }
        } else if in_sec && !trimmed.starts_with('#') && !trimmed.is_empty() {
            if let Some((k, _)) = trimmed.split_once('=') {
                if k.trim() == key {
                    key_idx = Some(idx);
                    break;
                }
            }
        }
    }
    let new_line = format!("{key} = {value_literal}");
    if let Some(i) = key_idx {
        lines[i] = new_line;
    } else if sec_start.is_some() {
        lines.insert(sec_end, new_line);
    } else {
        if !lines.is_empty() && !lines.last().unwrap().trim().is_empty() {
            lines.push(String::new());
        }
        lines.push(format!("[{section}]"));
        lines.push(new_line);
    }
    let mut out = lines.join(eol);
    if src.ends_with('\n') && !out.ends_with('\n') {
        out.push_str(eol);
    }
    out
}

fn toml_quote_str(val: &str) -> String {
    let mut out = String::with_capacity(val.len() + 2);
    out.push('"');
    for c in val.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn check_toml_escapable_str(field: &str, val: &str) -> Result<(), String> {
    if val.len() > 260 {
        return Err(format!("{field} 太长（超过 260 个字符）"));
    }
    if val.chars().any(|c| c.is_control()) {
        return Err(format!("{field} 不能包含控制字符"));
    }
    Ok(())
}

fn check_toml_safe_str(field: &str, val: &str) -> Result<(), String> {
    if val.len() > 260 {
        return Err(format!("{field} 太长（超过 260 个字符）"));
    }
    if val.chars().any(|c| c.is_control() || c == '"' || c == '\\') {
        return Err(format!("{field} 不能包含引号、反斜杠或控制字符"));
    }
    Ok(())
}

fn check_toml_host(field: &str, val: &str) -> Result<(), String> {
    check_toml_safe_str(field, val)?;
    if val.len() > 253 {
        return Err(format!("{field} 不能超过 253 个字符"));
    }
    if val.chars().any(|c| c.is_whitespace() || c == '/') {
        return Err(format!("{field} 不能包含空白或斜杠"));
    }
    if val.matches(':').count() == 1 {
        return Err(format!("{field} 请只填 IP 或主机名，不要带端口"));
    }
    Ok(())
}

pub fn update_services_toml(stack_toml: &Path, u: &ServicesPortUpdate) -> Result<(), String> {
    update_services_toml_with_agent_port(stack_toml, u, None)
}

pub fn update_services_toml_with_agent_port(stack_toml: &Path, u: &ServicesPortUpdate, agent_port: Option<u16>) -> Result<(), String> {
    let ports = [("database", u.database), ("backend", u.backend), ("rs_server", u.rs_server), ("frontend", u.frontend)];
    for (name, p) in ports {
        if p == 0 {
            return Err(format!("{name} 端口不能为 0"));
        }
        if agent_port == Some(p) {
            return Err(format!("{name} 端口 {p} 与代理监听端口冲突，不能占用"));
        }
    }
    for i in 0..ports.len() {
        for j in (i + 1)..ports.len() {
            if ports[i].1 == ports[j].1 {
                return Err(format!("{} 和 {} 的端口不能重复（{}）", ports[i].0, ports[j].0, ports[i].1));
            }
        }
    }
    let db_host = match u.database_host.as_deref().map(str::trim) {
        Some("") => Some("127.0.0.1".to_string()),
        Some(h) => {
            check_toml_host("database.host", h)?;
            Some(h.to_string())
        }
        None => None,
    };
    let db_user = match u.database_user.as_deref().map(str::trim) {
        None => None,
        Some("") => Some(String::new()),
        Some(user) => {
            check_toml_escapable_str("database.user", user)?;
            Some(user.to_string())
        }
    };
    let db_pass = match u.database_password.as_deref() {
        Some("") | None => None,
        Some(pass) => {
            check_toml_escapable_str("database.password", pass)?;
            Some(pass.to_string())
        }
    };
    let room_words = u.room_key_words.as_deref().map(check_room_key_words).transpose()?;
    let def_path = stack_toml.with_file_name("stack.default.toml");
    let src = if stack_toml.is_file() {
        std::fs::read_to_string(stack_toml).map_err(|e| format!("读取 stack.toml 失败: {e}"))?
    } else if def_path.is_file() {
        std::fs::read_to_string(&def_path).map_err(|e| format!("读取 stack.default.toml 失败: {e}"))?
    } else {
        return Err("找不到 stack.toml 或 stack.default.toml".into());
    };
    let mut protect = crate::config::stack_protect_ports(stack_toml);
    if def_path.is_file() {
        for p in crate::config::stack_protect_ports(&def_path) {
            if !protect.contains(&p) {
                protect.push(p);
            }
        }
    }
    for (name, p) in ports {
        if protect.contains(&p) {
            return Err(format!("{name} 端口 {p} 在保护名单 protect_ports 里，不能占用"));
        }
    }
    let mut next = src.trim_start_matches('\u{feff}').to_string();
    for (sec, p) in ports {
        let was_present = has_toml_section(&next, sec);
        if !was_present && matches!(sec, "rs_server" | "frontend") {
            next = set_toml_section_kv(&next, sec, "enabled", "false");
        }
        next = set_toml_section_kv(&next, sec, "port", &p.to_string());
    }
    if let Some(h) = db_host.as_deref() {
        next = set_toml_section_kv(&next, "database", "host", &format!("\"{h}\""));
    }
    if let Some(user) = db_user.as_deref() {
        if user.is_empty() {
            next = remove_toml_section_key(&next, "database", "user");
        } else {
            next = set_toml_section_kv(&next, "database", "user", &toml_quote_str(user));
        }
    }
    if let Some(pass) = db_pass.as_deref() {
        next = set_toml_section_kv(&next, "database", "password", &toml_quote_str(pass));
    }
    next = set_toml_section_kv(&next, "listen", "loopback_only", if u.loopback_only { "true" } else { "false" });
    if let Some(raw) = u.stack_name.as_deref() {
        let name = raw.trim();
        if !name.is_empty() {
            check_toml_safe_str("stack_name", name)?;
            next = set_toml_section_kv(&next, "stack", "name", &format!("\"{name}\""));
        }
    }
    if let Some(on) = u.room_enabled {
        next = set_toml_section_kv(&next, "backend.config_set", ROOM_ENABLED_KEY, if on { "true" } else { "false" });
    }
    if let Some(words) = room_words.as_deref() {
        next = set_toml_section_kv(&next, "backend.config_set", ROOM_KEY_WORD_KEY, &toml_str_array(words));
    }
    if u.room_enabled.is_some() || room_words.is_some() {
        next.parse::<toml::Table>().map_err(|e| format!("加上房间设置后 stack.toml 读不回来（{e}），没有写入"))?;
    }
    std::fs::write(stack_toml, next.as_bytes()).map_err(|e| format!("写入 stack.toml 失败: {e}"))?;
    if let Some(root) = stack_toml.parent() {
        if u.reset_work {
            let parsed = next.parse::<toml::Table>().ok();
            let work_dbopt = |sec_name: &str, def_rel: &str| -> std::path::PathBuf {
                parsed
                    .as_ref()
                    .and_then(|t| t.get(sec_name))
                    .and_then(|v| v.as_table())
                    .map(|s| text(s.get("work_dir")))
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| resolve_cfg_path(root, s.trim()).join("DbOption.toml"))
                    .unwrap_or_else(|| root.join(def_rel))
            };
            for p in [work_dbopt("backend", "work/backend/DbOption.toml"), work_dbopt("rs_server", "work/rs-server/DbOption.toml")] {
                if p.is_file() {
                    let _ = std::fs::remove_file(&p);
                }
            }
        } else {
            sync_work_dboptions(root, stack_toml)?;
        }
    }
    Ok(())
}

pub fn sync_work_dboptions(root: &Path, stack_toml: &Path) -> Result<(), String> {
    if !stack_toml.is_file() {
        return Ok(());
    }
    let raw = std::fs::read_to_string(stack_toml).map_err(|e| format!("读取 stack.toml 失败: {e}"))?;
    let t = raw.trim_start_matches('\u{feff}').parse::<toml::Table>().map_err(|e| format!("解析 stack.toml 失败: {e}"))?;
    let sec = |name: &str| t.get(name).and_then(|v| v.as_table());
    let loopback = sec("listen").and_then(|l| l.get("loopback_only")).and_then(|v| v.as_bool()).unwrap_or(false);
    let bind_host = if loopback { "127.0.0.1" } else { "0.0.0.0" };
    let port_of = |name: &str, default: i64| -> Result<u16, String> {
        let p = sec(name).and_then(|s| s.get("port")).and_then(|v| v.as_integer()).unwrap_or(default);
        u16::try_from(p).ok().filter(|&v| v > 0).ok_or_else(|| format!("{name}.port 非法（{p}）"))
    };
    let db_port = port_of("database", 8009)?;
    let be_port = port_of("backend", 8022)?;
    let rs_port = port_of("rs_server", 9098)?;

    let db_sec = sec("database");
    let db_host = db_sec.map(|d| text(d.get("host"))).unwrap_or_default().trim().to_string();
    let db_host = if db_host.is_empty() { "127.0.0.1".into() } else { db_host };
    check_toml_host("database.host", &db_host)?;
    let db_user = db_sec.map(|d| text(d.get("user"))).unwrap_or_default().trim().to_string();
    if !db_user.is_empty() {
        check_toml_escapable_str("database.user", &db_user)?;
    }
    let db_pass = db_sec.and_then(|d| d.get("password")).and_then(|v| v.as_str()).unwrap_or("").to_string();
    if !db_pass.is_empty() {
        check_toml_escapable_str("database.password", &db_pass)?;
    }

    let config_set = sec("backend").and_then(|b| b.get("config_set")).and_then(|v| v.as_table());
    let room_enabled = match config_set.and_then(|s| s.get(ROOM_ENABLED_KEY)) {
        None => None,
        Some(v) => Some(v.as_bool().ok_or("[backend.config_set] 的 room_enabled 要写 true 或 false")?),
    };
    let room_words = match config_set.and_then(|s| s.get(ROOM_KEY_WORD_KEY)) {
        None => None,
        Some(v) => {
            let words: Vec<String> = v
                .as_array()
                .and_then(|a| a.iter().map(|x| x.as_str().map(str::to_string)).collect())
                .ok_or("[backend.config_set] 的 room_key_word 要写成字符串数组，如 [\"-RM\"]")?;
            Some(check_room_key_words(&words)?)
        }
    };

    let proj = sec("project");
    let e3d_root = proj.map(|p| text(p.get("e3d_root")).replace('\\', "/")).unwrap_or_default();
    let proj_name = proj.map(|p| text(p.get("name"))).unwrap_or_default();
    let proj_dir = proj.map(|p| text(p.get("dir"))).unwrap_or_default();
    let proj_folder = if !proj_dir.trim().is_empty() { proj_dir.trim().to_string() } else { proj_name.clone() };
    let proj_code = proj.map(|p| text(p.get("code"))).unwrap_or_default();
    let proj_mdb = proj.map(|p| text(p.get("mdb"))).filter(|s| !s.is_empty()).unwrap_or_else(|| "ALL".into());
    let e3d_ver = proj.map(|p| text(p.get("e3d_version"))).unwrap_or_default();

    if !e3d_root.is_empty() {
        check_toml_safe_str("project.e3d_root", &e3d_root)?;
    }
    if !proj_name.is_empty() {
        check_toml_safe_str("project.name", &proj_name)?;
    }
    if !proj_dir.trim().is_empty() {
        let d = proj_dir.trim();
        check_toml_safe_str("project.dir", d)?;
        if d.contains(['/', ':']) || d == "." || d == ".." {
            return Err("project.dir 只能是一段文件夹名字".into());
        }
    }
    if !proj_code.is_empty() && !proj_code.trim().chars().all(|c| c.is_ascii_digit()) {
        return Err("project.code 必须为整数".into());
    }
    check_toml_safe_str("project.mdb", &proj_mdb)?;
    if !e3d_ver.is_empty() {
        check_toml_safe_str("project.e3d_version", &e3d_ver)?;
    }

    let be_path = sec("backend")
        .map(|b| text(b.get("work_dir")))
        .filter(|s| !s.trim().is_empty())
        .map(|s| resolve_cfg_path(root, s.trim()).join("DbOption.toml"))
        .unwrap_or_else(|| root.join("work/backend/DbOption.toml"));
    if be_path.is_file() {
        let mut s = std::fs::read_to_string(&be_path).map_err(|e| format!("读取 backend DbOption.toml 失败: {e}"))?;
        if !e3d_root.is_empty() { s = set_toml_top_level_kv(&s, "project_path", &format!("\"{e3d_root}\"")); }
        if !proj_folder.is_empty() { s = set_toml_top_level_kv(&s, "project_name", &format!("\"{proj_folder}\"")); }
        if !proj_code.is_empty() {
            let code_trimmed = proj_code.trim();
            s = set_toml_top_level_kv(&s, "project_code", code_trimmed);
            s = set_toml_top_level_kv(&s, "surreal_ns", &format!("\"{code_trimmed}\""));
        }
        s = set_toml_top_level_kv(&s, "mdb_name", &format!("\"{proj_mdb}\""));
        if !e3d_ver.is_empty() { s = set_toml_top_level_kv(&s, "e3d_version", &format!("\"{e3d_ver}\"")); }
        s = set_toml_top_level_kv(&s, "v_ip", &format!("\"{db_host}\""));
        s = set_toml_top_level_kv(&s, "v_port", &db_port.to_string());
        if !db_user.is_empty() { s = set_toml_top_level_kv(&s, "v_user", &toml_quote_str(&db_user)); }
        if !db_pass.is_empty() { s = set_toml_top_level_kv(&s, "v_password", &toml_quote_str(&db_pass)); }
        s = set_toml_top_level_kv(&s, "http_api_addr", &format!("\"{bind_host}:{be_port}\""));
        s = set_toml_top_level_kv(&s, "server_release_ip", &format!("\"{bind_host}:{be_port}\""));
        if let Some(on) = room_enabled { s = set_toml_top_level_kv(&s, ROOM_ENABLED_KEY, if on { "true" } else { "false" }); }
        if let Some(words) = room_words.as_deref() { s = set_toml_top_level_kv(&s, ROOM_KEY_WORD_KEY, &toml_str_array(words)); }
        std::fs::write(&be_path, s.as_bytes()).map_err(|e| format!("写入 backend DbOption.toml 失败: {e}"))?;
    }

    let rs_path = sec("rs_server")
        .map(|b| text(b.get("work_dir")))
        .filter(|s| !s.trim().is_empty())
        .map(|s| resolve_cfg_path(root, s.trim()).join("DbOption.toml"))
        .unwrap_or_else(|| root.join("work/rs-server/DbOption.toml"));
    if rs_path.is_file() {
        let mut s = std::fs::read_to_string(&rs_path).map_err(|e| format!("读取 rs-server DbOption.toml 失败: {e}"))?;
        if !e3d_root.is_empty() { s = set_toml_top_level_kv(&s, "project_path", &format!("\"{e3d_root}\"")); }
        if !proj_folder.is_empty() { s = set_toml_top_level_kv(&s, "project_name", &format!("\"{proj_folder}\"")); }
        if !proj_code.is_empty() {
            let code_trimmed = proj_code.trim();
            s = set_toml_top_level_kv(&s, "project_code", code_trimmed);
            s = set_toml_top_level_kv(&s, "surreal_ns", &format!("\"{code_trimmed}\""));
        }
        s = set_toml_top_level_kv(&s, "mdb_name", &format!("\"{proj_mdb}\""));
        if !e3d_ver.is_empty() { s = set_toml_top_level_kv(&s, "e3d_version", &format!("\"{e3d_ver}\"")); }
        s = set_toml_top_level_kv(&s, "v_ip", &format!("\"{db_host}\""));
        s = set_toml_top_level_kv(&s, "v_port", &db_port.to_string());
        if !db_user.is_empty() { s = set_toml_top_level_kv(&s, "v_user", &toml_quote_str(&db_user)); }
        if !db_pass.is_empty() { s = set_toml_top_level_kv(&s, "v_password", &toml_quote_str(&db_pass)); }
        s = set_toml_top_level_kv(&s, "http_api_addr", &format!("\"{bind_host}:{be_port}\""));
        s = set_toml_top_level_kv(&s, "server_release_ip", &format!("\"{bind_host}:{rs_port}\""));
        s = set_toml_top_level_kv(&s, "aios_database_url", &format!("\"http://127.0.0.1:{be_port}\""));
        std::fs::write(&rs_path, s.as_bytes()).map_err(|e| format!("写入 rs-server DbOption.toml 失败: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_whitelisted_fields_only() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-stackcfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("stack.toml");
        std::fs::write(
            &p,
            "[project]\ne3d_root = \"D:/AVEVA/Projects/E3D3.1\"\nname = \"AvevaPlantSample\"\ncode = 9001\n\n[database]\nport = 18709\n[backend]\nport = 18722\n[backend.env]\nSECRET_THING = \"不该外发\"\n[rs_server]\nport = 18798\n[frontend]\nport = 18700\nenabled = false\n[listen]\nloopback_only = true\n[guard]\nmin_commit_free_gb = 6\nprotect_ports = [8023, 8029]\n[init]\ndbnums = [7997, 8000]\n",
        )
        .unwrap();
        let s = summary(&p, &dir, None, &["D:/AVEVA/Projects".into()], "0.1.0");
        let proj = s.project.clone().unwrap();
        assert_eq!((proj.name.as_str(), proj.code.as_str(), proj.mdb.as_str()), ("AvevaPlantSample", "9001", "ALL"));
        assert_eq!(s.services.iter().map(|x| (x.port, x.enabled)).collect::<Vec<_>>(), vec![(18709, true), (18722, true), (18798, true), (18700, false)]);
        assert!(s.listen.loopback_only);
        assert_eq!(s.guard.protect_ports, vec![8023, 8029]);
        assert_eq!(s.guard.min_disk_free_gb, 2.0);
        assert_eq!(s.init.dbnums, vec![7997, 8000]);
        assert_eq!(s.fs.browse_roots, vec!["D:/AVEVA/Projects".to_string()]);
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("SECRET_THING") && !json.contains("不该外发"), "env 一节不外发");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_checks() {
        let ok = ProjectForm { e3d_root: "D:\\AVEVA\\Projects".into(), name: "AvevaMarineSample".into(), code: "1516".into(), ..Default::default() };
        assert!(check_project(&ok).is_ok());
        assert!(check_project(&ProjectForm { dir: "a\\b".into(), ..ok.clone() }).is_err());
        assert!(check_project(&ProjectForm { dir: "..".into(), ..ok.clone() }).is_err());
        assert!(check_project(&ProjectForm { code: "15a".into(), ..ok.clone() }).is_err());
        assert!(check_project(&ProjectForm { name: "x\"y".into(), ..ok.clone() }).is_err());
        assert!(check_project(&ProjectForm { e3d_root: "D:\\a\nb".into(), ..ok }).is_err());
    }

    #[test]
    fn update_services_toml_rejects_backslash_injection_default_protect_and_agent_port() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-stackcfg-upd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let def = dir.join("stack.default.toml");
        let toml_p = dir.join("stack.toml");
        std::fs::write(&def, "[guard]\nprotect_ports = [9999]\n[database]\nport = 8009\n[backend]\nport = 8022\n[rs_server]\nport = 9098\n[frontend]\nport = 3100\n").unwrap();

        let base = ServicesPortUpdate {
            database: 18009,
            backend: 18022,
            rs_server: 19098,
            frontend: 13100,
            loopback_only: true,
            stack_name: Some("s1".into()),
            reset_work: false,
            database_host: Some("127.0.0.1".into()),
            database_user: Some("dbadmin".into()),
            database_password: Some("supersecret99".into()),
            room_enabled: None,
            room_key_words: None,
        };
        // stack_name 含反斜杠或引号：不能静默跳过，直接回 Err
        let inj = ServicesPortUpdate { stack_name: Some("bad\\".into()), ..base.clone() };
        assert!(update_services_toml_with_agent_port(&toml_p, &inj, Some(8600)).unwrap_err().contains("反斜杠"));
        let quote_inj = ServicesPortUpdate { stack_name: Some("a\"b".into()), ..base.clone() };
        assert!(update_services_toml_with_agent_port(&toml_p, &quote_inj, Some(8600)).is_err());
        let host_inj = ServicesPortUpdate { database_host: Some("127.0.0.1:8009".into()), ..base.clone() };
        assert!(update_services_toml_with_agent_port(&toml_p, &host_inj, Some(8600)).is_err());

        // stack.default.toml 的 protect_ports 也要拦截
        let prot_hit = ServicesPortUpdate { database: 9999, ..base.clone() };
        assert!(update_services_toml_with_agent_port(&toml_p, &prot_hit, Some(8600)).unwrap_err().contains("protect_ports"));

        // 代理监听端口冲突拦截
        let agent_hit = ServicesPortUpdate { frontend: 8600, ..base.clone() };
        assert!(update_services_toml_with_agent_port(&toml_p, &agent_hit, Some(8600)).unwrap_err().contains("冲突"));

        // 正常写入并同步 work/backend/DbOption.toml
        std::fs::create_dir_all(dir.join("work/backend")).unwrap();
        std::fs::write(dir.join("work/backend/DbOption.toml"), "v_port = 8009\n").unwrap();
        update_services_toml_with_agent_port(&toml_p, &base, Some(8600)).unwrap();
        let toml_saved = std::fs::read_to_string(&toml_p).unwrap();
        assert!(toml_saved.contains("name = \"s1\""));
        assert!(toml_saved.contains("host = \"127.0.0.1\""));
        assert!(toml_saved.contains("user = \"dbadmin\""));
        let dbopt_saved = std::fs::read_to_string(dir.join("work/backend/DbOption.toml")).unwrap();
        assert!(dbopt_saved.contains("v_port = 18009"));
        assert!(dbopt_saved.contains("v_ip = \"127.0.0.1\""));
        assert!(dbopt_saved.contains("v_user = \"dbadmin\""));
        assert!(dbopt_saved.contains("v_password = \"supersecret99\""));

        // GET /v1/config 摘要不得回传明文密码
        let cfg_sum = summary(&toml_p, &dir, None, &[], "0.1.0");
        assert_eq!(cfg_sum.database.host, "127.0.0.1");
        assert_eq!(cfg_sum.database.user, "dbadmin");
        assert!(cfg_sum.database.password_set);
        let cfg_json = serde_json::to_string(&cfg_sum).unwrap();
        assert!(!cfg_json.contains("supersecret99"), "摘要绝不能泄漏数据库密码");

        // 留空密码再保存一次：保留原密码不被清空
        let keep_pass = ServicesPortUpdate { database_password: None, database_host: Some("10.0.0.8".into()), ..base.clone() };
        update_services_toml_with_agent_port(&toml_p, &keep_pass, Some(8600)).unwrap();
        assert!(std::fs::read_to_string(dir.join("work/backend/DbOption.toml")).unwrap().contains("v_password = \"supersecret99\""));
        assert!(std::fs::read_to_string(dir.join("work/backend/DbOption.toml")).unwrap().contains("v_ip = \"10.0.0.8\""));

        // sync_work_dboptions 拦截非法 project 字段
        std::fs::write(&toml_p, "[project]\nname = \"evil\\\\\"\ncode = \"abc\"\n").unwrap();
        assert!(sync_work_dboptions(&dir, &toml_p).is_err());

        // 原配置未包含 [rs_server] / [frontend] 时，保存端口必须写入 enabled = false，不能把未启用的服务静默开启
        std::fs::write(&toml_p, "[project]\ne3d_root = \"D:/AVEVA\"\nname = \"AMS\"\ndir = \"AMS_REAL\"\ncode = 1516\ne3d_version = \"e3d31\"\n[database]\nport = 8009\n[backend]\nport = 8022\nwork_dir = \"custom_work/be\"\n").unwrap();
        std::fs::create_dir_all(dir.join("custom_work/be")).unwrap();
        std::fs::write(dir.join("custom_work/be/DbOption.toml"), "project_name = \"OLD\"\n").unwrap();
        let no_fe_upd = ServicesPortUpdate { database_user: Some(String::new()), ..base.clone() };
        update_services_toml_with_agent_port(&toml_p, &no_fe_upd, Some(8600)).unwrap();
        let sum2 = summary(&toml_p, &dir, None, &[], "0.1.0");
        assert_eq!(sum2.services.iter().map(|s| (s.name, s.enabled, s.port)).collect::<Vec<_>>(), vec![
            (SvcName::Database, true, 18009),
            (SvcName::Backend, true, 18022),
            (SvcName::RsServer, false, 19098),
            (SvcName::Frontend, false, 13100),
        ], "原本未配 rs_server / frontend 节时，保存端口后仍须保持未启用");
        assert!(std::fs::read_to_string(dir.join("custom_work/be/DbOption.toml")).unwrap().contains("project_name = \"AMS_REAL\""), "自定义 work_dir 与 project.dir 同步生效");

        // 含反斜杠与双引号的复杂密码安全转义写入并能被 TOML 正确还原
        let special_pass = "P@ss\\word\"2026!";
        let special_upd = ServicesPortUpdate { database_password: Some(special_pass.into()), database_user: Some("dom\\svc".into()), ..base.clone() };
        update_services_toml_with_agent_port(&toml_p, &special_upd, Some(8600)).unwrap();
        let parsed_toml: toml::Table = std::fs::read_to_string(&toml_p).unwrap().parse().unwrap();
        assert_eq!(parsed_toml["database"]["password"].as_str(), Some(special_pass));
        assert_eq!(parsed_toml["database"]["user"].as_str(), Some("dom\\svc"));
        let parsed_dbopt: toml::Table = std::fs::read_to_string(dir.join("custom_work/be/DbOption.toml")).unwrap().parse().unwrap();
        assert_eq!(parsed_dbopt["v_password"].as_str(), Some(special_pass));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_room_switch_lands_in_config_set_and_the_generated_backend_config() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-stackcfg-rooms-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("work/backend")).unwrap();
        std::fs::create_dir_all(dir.join("templates")).unwrap();
        let toml_p = dir.join("stack.toml");
        let dbopt_p = dir.join("work/backend/DbOption.toml");
        std::fs::write(&toml_p, "[database]\nport = 8009\n[backend]\nport = 8022\nconfig_template = \"templates/DbOption.toml\"\n[rs_server]\nport = 9098\n[frontend]\nport = 3100\n").unwrap();
        std::fs::write(dir.join("templates/DbOption.toml"), "room_key_word = [\"-TPL\"]\n").unwrap();

        // 没生成后端配置、也没写 config_set：按模板，模板没写开关就是开
        let rooms = summary(&toml_p, &dir, None, &[], "0.1.0").rooms;
        assert_eq!((rooms.enabled, rooms.key_words), (true, vec!["-TPL".to_string()]));

        // 生成的后端配置优先（后端读的是它）；多行数组也整段换掉
        std::fs::write(&dbopt_p, "room_key_word = [\n  \"-RM\",\n]\nv_port = 8009\n\n[rvm_check]\nenabled = true\n").unwrap();
        assert_eq!(summary(&toml_p, &dir, None, &[], "0.1.0").rooms.key_words, vec!["-RM".to_string()]);

        let base = ServicesPortUpdate { database: 8009, backend: 8022, rs_server: 9098, frontend: 3100, ..Default::default() };
        let off = ServicesPortUpdate { room_enabled: Some(false), room_key_words: Some(vec![" -RM ".into(), String::new(), "-RM".into(), "房间".into()]), ..base.clone() };
        update_services_toml_with_agent_port(&toml_p, &off, Some(8600)).unwrap();
        let stack: toml::Table = std::fs::read_to_string(&toml_p).unwrap().parse().unwrap();
        let set = stack["backend"]["config_set"].as_table().unwrap();
        assert_eq!(set["room_enabled"].as_bool(), Some(false));
        assert_eq!(set["room_key_word"], toml::Value::Array(vec!["-RM".into(), "房间".into()]));
        assert_eq!(stack["backend"]["port"].as_integer(), Some(8022), "[backend] 那一节原样留着");
        let dbopt: toml::Table = std::fs::read_to_string(&dbopt_p).unwrap().parse().unwrap();
        assert_eq!(dbopt["room_enabled"].as_bool(), Some(false));
        assert_eq!(dbopt["room_key_word"], toml::Value::Array(vec!["-RM".into(), "房间".into()]));
        assert_eq!((dbopt["v_port"].as_integer(), dbopt["rvm_check"]["enabled"].as_bool()), (Some(8009), Some(true)));
        let rooms = summary(&toml_p, &dir, None, &[], "0.1.0").rooms;
        assert_eq!((rooms.enabled, rooms.key_words), (false, vec!["-RM".to_string(), "房间".to_string()]));

        // 只改开关：关键字不动；再保存一次 config_set 里不会多出重复的键
        let on = ServicesPortUpdate { room_enabled: Some(true), ..base.clone() };
        update_services_toml_with_agent_port(&toml_p, &on, Some(8600)).unwrap();
        update_services_toml_with_agent_port(&toml_p, &on, Some(8600)).unwrap();
        let saved = std::fs::read_to_string(&toml_p).unwrap();
        assert_eq!(saved.matches("room_enabled").count(), 1);
        let rooms = summary(&toml_p, &dir, None, &[], "0.1.0").rooms;
        assert_eq!((rooms.enabled, rooms.key_words.len()), (true, 2));

        // 关键字不合规矩：一个不写、整份不动
        let before = std::fs::read_to_string(&toml_p).unwrap();
        for bad in [vec![], vec!["  ".to_string()], vec!["a\"b".to_string()], vec!["a\\b".to_string()], vec!["x".repeat(33)]] {
            let upd = ServicesPortUpdate { room_key_words: Some(bad.clone()), ..base.clone() };
            assert!(update_services_toml_with_agent_port(&toml_p, &upd, Some(8600)).is_err(), "{bad:?}");
        }
        assert_eq!(std::fs::read_to_string(&toml_p).unwrap(), before);

        // 重建工作目录：生成的后端配置删掉，开关记在 config_set 里等下次生成
        let reset = ServicesPortUpdate { room_enabled: Some(false), reset_work: true, ..base.clone() };
        update_services_toml_with_agent_port(&toml_p, &reset, Some(8600)).unwrap();
        assert!(!dbopt_p.exists());
        assert!(!summary(&toml_p, &dir, None, &[], "0.1.0").rooms.enabled);

        // 请求体里没有这两项（老面板）：照旧只改端口
        let old_panel: ServicesPortUpdate = serde_json::from_str(r#"{"database":8009,"backend":8022,"rs_server":9098,"frontend":3100}"#).unwrap();
        assert_eq!((old_panel.room_enabled, old_panel.room_key_words), (None, None));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
