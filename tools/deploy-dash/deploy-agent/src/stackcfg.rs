//! 配置摘要只返回白名单字段。资源参数只按固定键读写，不返回任意环境变量。
//! 以及 `PUT /v1/config/project` 的校验（REVIEW C9：`dir` 只能是一段名字、`code` 是整数）。

use std::path::Path;

use deploy_dash_proto as proto;
use proto::{
    BackendConfigInfo, ConfigSummary, DatabaseConfigSummary, FsConfig, GuardConfig, InitConfig, ListenConfig, ProjectForm, ProjectInfo, RoomsConfig, RsServerConfigSummary, ServiceConfig, SvcName,
};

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

pub(crate) fn text(v: Option<&toml::Value>) -> String {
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

pub(crate) fn read_toml_file(path: &Path) -> Option<toml::Table> {
    std::fs::read_to_string(path).ok()?.trim_start_matches('\u{feff}').parse::<toml::Table>().ok()
}

pub(crate) fn resolve_cfg_path(root: &Path, raw: &str) -> std::path::PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() { p.to_path_buf() } else { root.join(p) }
}

/// 后端配置里管房间的键：开关、名称关键字、节点类型、面板层数、房间号命名正则。
const ROOM_ENABLED_KEY: &str = "room_enabled";
const ROOM_KEY_WORD_KEY: &str = "room_key_word";
const ROOM_NOUN_KEY: &str = "room_noun";
const ROOM_PANEL_DEPTH_KEY: &str = "room_panel_depth";
const ROOM_EXTRACT_RULE_KEY: &str = "room_extract_rule";
const ROOM_NAME_RULE_KEY: &str = "room_name_rule";

/// 房间配置此刻算什么：生成的后端配置里写了就是它（后端读的就是这份），没生成或没写看
/// `[backend.config_set]`（下次生成时带进去），再没有看模板；都没写就是有房间、其余按后端默认。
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
        room_noun: first(ROOM_NOUN_KEY)
            .and_then(|v| v.as_str().map(|s| s.trim().to_ascii_uppercase()))
            .filter(|s| !s.is_empty()),
        panel_depth: first(ROOM_PANEL_DEPTH_KEY)
            .and_then(|v| v.as_integer())
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&d| (1..=8).contains(&d)),
        extract_rule: first(ROOM_EXTRACT_RULE_KEY).and_then(|v| v.as_str().map(|s| s.trim().to_string())),
        name_rule: first(ROOM_NAME_RULE_KEY).and_then(|v| v.as_str().map(|s| s.trim().to_string())),
    }
}

const RESOURCE_KEYS: [&str; 3] = ["model_root_inflight_max", "geometry_workers", "data_batch_workers"];

/// 新站只读出厂模板。切换数据库主机时按待提交的地址判断是否由本站托管。
pub(crate) fn site_resources(root: &Path, new: bool, host: Option<&str>) -> (proto::ResourceSettings, crate::resources::Policy) {
    let path = root.join("stack.toml");
    let t = if !new && path.is_file() { read_toml_file(&path) }
        else { read_toml_file(&root.join("stack.default.toml")) }.unwrap_or_default();
    let (settings, mut policy) = resource_settings(&t, root, new);
    if let Some(host) = host {
        policy.managed = t.get("database").and_then(|d| d.get("enabled")).and_then(|v| v.as_bool()) != Some(false)
            && crate::resources::local_host(host);
    }
    (settings, policy)
}

/// 只读取启动脚本和模型后端消费的键。几何默认值由后端探测，缺省时保持未设置。
pub(crate) fn resource_settings(t: &toml::Table, root: &Path, new: bool) -> (proto::ResourceSettings, crate::resources::Policy) {
    let db = t.get("database");
    let backend = t.get("backend");
    let env = backend.and_then(|b| b.get("env"));
    let db_env = db.and_then(|d| d.get("env"));
    let work = if new { None } else { read_toml_file(&backend_dbopt_path(t, root)) };
    let template = backend.and_then(|b| b.get("config_template")).and_then(|v| v.as_str())
        .and_then(|p| read_toml_file(&resolve_cfg_path(root, p)));
    let config_set = backend.and_then(|b| b.get("config_set"));
    let field = |key: &str| work.as_ref().and_then(|w| w.get(key))
        .or_else(|| config_set.and_then(|c| c.get(key))).or_else(|| template.as_ref().and_then(|c| c.get(key)));
    let number = |val: Option<&toml::Value>| text(val).trim().parse::<u32>().ok();
    let managed = db.and_then(|d| d.get("enabled")).and_then(|v| v.as_bool()) != Some(false)
        && crate::resources::local_host(&text(db.and_then(|d| d.get("host"))));
    let cache_overrides = ["SURREAL_ROCKSDB_BLOCK_CACHE_SIZE", "SURREAL_ROCKSDB_WRITE_BUFFER_SIZE", "SURREAL_ROCKSDB_MAX_WRITE_BUFFER_NUMBER"]
        .iter().any(|key| db_env.is_some_and(|e| e.get(*key).is_some()));
    let legacy_model = text(field("model_concurrency_mode")).trim().eq_ignore_ascii_case("legacy");
    let settings = proto::ResourceSettings {
        database_memory_limit_mb: managed.then(|| number(db.and_then(|d| d.get("memory_limit_mb"))).unwrap_or(2048)),
        backend_memory_budget_mb: Some(number(env.and_then(|e| e.get("AIOS_MEMORY_BUDGET_MB"))).unwrap_or(4096)),
        memory_enforce: Some(text(env.and_then(|e| e.get("AIOS_MEMORY_ENFORCE"))) == "1"),
        model_root_inflight_max: Some(if legacy_model { 1 } else { number(field(RESOURCE_KEYS[0])).unwrap_or(2).clamp(1, 8) }),
        geometry_workers: number(field(RESOURCE_KEYS[1])),
        data_batch_workers: Some(number(field(RESOURCE_KEYS[2])).unwrap_or(1).clamp(1, 8)),
        model_read_connections: Some(number(env.and_then(|e| e.get("AIOS_MODEL_READ_CONNECTIONS"))).unwrap_or(4).min(16)),
    };
    (settings, crate::resources::Policy { managed, cache_overrides, legacy_model })
}

pub(crate) fn check_policy(values: &proto::ResourceSettings, policy: crate::resources::Policy) -> Result<(), String> {
    if !policy.managed && values.database_memory_limit_mb.is_some() {
        return Err("只允许为本机托管数据库设置内存上限".into());
    }
    if policy.legacy_model && values.model_root_inflight_max.is_some_and(|n| n != 1) {
        return Err("旧版串行模型模式只支持并发 1".into());
    }
    Ok(())
}

fn write_resources(mut src: String, r: &proto::ResourceSettings) -> String {
    if let Some(limit) = r.database_memory_limit_mb {
        src = set_toml_section_value(&src, "database", "memory_limit_mb", &limit.to_string());
    }
    for (key, value) in [
        ("AIOS_MEMORY_BUDGET_MB", r.backend_memory_budget_mb),
        ("AIOS_MEMORY_ENFORCE", r.memory_enforce.map(u32::from)),
        ("AIOS_MODEL_READ_CONNECTIONS", r.model_read_connections),
    ] {
        if let Some(n) = value {
            src = set_toml_section_value(&src, "backend.env", key, &toml_quote_str(&n.to_string()));
        }
    }
    for (key, value) in RESOURCE_KEYS.into_iter().zip([r.model_root_inflight_max, r.geometry_workers, r.data_batch_workers]) {
        if let Some(n) = value {
            src = set_toml_section_value(&src, "backend.config_set", key, &n.to_string());
        }
    }
    src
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
    let db_host = if db_host.is_empty() { "127.0.0.1".to_string() } else { db_host };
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
    let rs_sec = section("rs_server");
    let rs_work_dbopt = rs_sec
        .map(|b| text(b.get("work_dir")))
        .filter(|s| !s.trim().is_empty())
        .map(|s| resolve_cfg_path(root, s.trim()).join("DbOption.toml"))
        .unwrap_or_else(|| root.join("work/rs-server/DbOption.toml"));
    let rs_work_tbl = read_toml_file(&rs_work_dbopt);
    let mut rs_plat_url = rs_sec.map(|s| text(s.get("plat_url"))).unwrap_or_default().trim().trim_end_matches('/').to_string();
    let mut rs_plat_ukey_set = rs_sec.and_then(|s| s.get("plat_ukey")).and_then(|v| v.as_str()).is_some_and(|v| !v.is_empty());
    let mut rs_puhua_ip = rs_sec.map(|s| text(s.get("puhua_database_ip"))).unwrap_or_default().trim().to_string();
    let mut rs_puhua_port = rs_sec.map(|s| text(s.get("puhua_database_port"))).unwrap_or_default().trim().to_string();
    let mut rs_puhua_user = rs_sec.map(|s| text(s.get("puhua_database_user"))).unwrap_or_default().trim().to_string();
    let mut rs_puhua_pass_set = rs_sec.and_then(|s| s.get("puhua_database_password")).and_then(|v| v.as_str()).is_some_and(|v| !v.is_empty());
    let mut rs_mysql_ip = rs_sec.map(|s| text(s.get("mysql_ip"))).unwrap_or_default().trim().to_string();
    let mut rs_mysql_port = rs_sec.map(|s| text(s.get("mysql_port"))).unwrap_or_default().trim().to_string();
    let mut rs_mysql_user = rs_sec.map(|s| text(s.get("mysql_user"))).unwrap_or_default().trim().to_string();
    let mut rs_mysql_pass_set = rs_sec.and_then(|s| s.get("mysql_password")).and_then(|v| v.as_str()).is_some_and(|v| !v.is_empty());
    if let Some(ref tbl) = rs_work_tbl {
        if rs_plat_url.is_empty() {
            rs_plat_url = text(tbl.get("plat_url")).trim().trim_end_matches('/').to_string();
        }
        if !rs_plat_ukey_set && tbl.get("plat_ukey").and_then(|v| v.as_str()).is_some_and(|v| !v.is_empty()) {
            rs_plat_ukey_set = true;
        }
        if rs_puhua_ip.is_empty() {
            rs_puhua_ip = text(tbl.get("puhua_database_ip")).trim().to_string();
        }
        if rs_puhua_user.is_empty() {
            rs_puhua_user = text(tbl.get("puhua_database_user")).trim().to_string();
        }
        if !rs_puhua_pass_set && tbl.get("puhua_database_password").and_then(|v| v.as_str()).is_some_and(|v| !v.is_empty()) {
            rs_puhua_pass_set = true;
        }
        if rs_mysql_ip.is_empty() {
            rs_mysql_ip = text(tbl.get("ip")).trim().to_string();
        }
        if rs_mysql_port.is_empty() && !rs_mysql_ip.is_empty() {
            rs_mysql_port = text(tbl.get("port")).trim().to_string();
        }
        if rs_mysql_user.is_empty() {
            rs_mysql_user = text(tbl.get("user")).trim().to_string();
        }
        if !rs_mysql_pass_set && tbl.get("password").and_then(|v| v.as_str()).is_some_and(|v| !v.is_empty()) {
            rs_mysql_pass_set = true;
        }
    }
    // 旧站点把端口写在地址里（`10.0.0.10:3306`）：回显前拆成两栏，页面上就能按统一格式改。
    if rs_puhua_port.is_empty() {
        let (host, port) = split_puhua_host_port(&rs_puhua_ip);
        if let Some(port) = port {
            rs_puhua_ip = host;
            rs_puhua_port = port;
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
        rs_server: RsServerConfigSummary {
            plat_url: rs_plat_url,
            plat_ukey_set: rs_plat_ukey_set,
            puhua_database_ip: rs_puhua_ip,
            puhua_database_port: rs_puhua_port,
            puhua_database_user: rs_puhua_user,
            puhua_database_password_set: rs_puhua_pass_set,
            mysql_ip: rs_mysql_ip,
            mysql_port: rs_mysql_port,
            mysql_user: rs_mysql_user,
            mysql_password_set: rs_mysql_pass_set,
        },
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
        history_archive_enabled: Some(archive_env(t, ARCHIVE_DIR).is_some()),
        resources: None,
        resource_advice: None,
        // 锁没锁要对照登记表和代理管不管多个站点，由接口那一层填（`server.rs` 的 `h_config`）
        project_name_locked: false,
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
    #[serde(default)]
    pub resources: Option<proto::ResourceSettings>,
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
    /// 房间节点类型（如 `FRMW`、`SBFR`）；不传 = 不改。
    #[serde(default)]
    pub room_noun: Option<String>,
    /// 面板搜索层数（1..=8）；不传 = 不改。
    #[serde(default)]
    pub room_panel_depth: Option<u32>,
    /// 房间号提取正则（空串 `""` = 默认按 `-` 分割取最后一段）；不传 = 不改。
    #[serde(default)]
    pub room_extract_rule: Option<String>,
    /// 房间号命名正则（空串 `""` = 显式不校验）；不传 = 不改。
    #[serde(default)]
    pub room_name_rule: Option<String>,
    /// 布置平台数据中心推送地址（空串 `""` = 清空）；不传 = 不改。
    #[serde(default)]
    pub rs_plat_url: Option<String>,
    /// 布置平台数据中心推送令牌（空串 `""` 或 None = 保留原令牌）；不传 = 不改。
    #[serde(default)]
    pub rs_plat_ukey: Option<String>,
    /// 布置平台材料库 MySQL 地址（只填主机名或 IP；旧客户端仍可传 `host:port`，会被拆开）。
    #[serde(default)]
    pub rs_puhua_database_ip: Option<String>,
    /// 布置平台材料库 MySQL 端口（1..=65535；空串 `""` = 清空）。
    #[serde(default)]
    pub rs_puhua_database_port: Option<String>,
    /// 布置平台材料库 MySQL 用户名（空串 `""` = 清空）。
    #[serde(default)]
    pub rs_puhua_database_user: Option<String>,
    /// 布置平台材料库 MySQL 密码（空串 `""` 或 None = 保留原密码）。
    #[serde(default)]
    pub rs_puhua_database_password: Option<String>,
    /// MySQL 业务库地址（不带端口；空串 `""` = 清空）。
    #[serde(default)]
    pub rs_mysql_ip: Option<String>,
    /// MySQL 业务库端口（1..=65535；空串 `""` = 清空）。
    #[serde(default)]
    pub rs_mysql_port: Option<String>,
    /// MySQL 业务库用户名（空串 `""` = 清空）。
    #[serde(default)]
    pub rs_mysql_user: Option<String>,
    /// MySQL 业务库密码（空串 `""` 或 None = 保留原密码）。
    #[serde(default)]
    pub rs_mysql_password: Option<String>,
}

/// 单独修改房间规则（`PUT /v1/config/rooms`，无需停服或重新部署）。
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct RoomsRuleUpdate {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub key_words: Option<Vec<String>>,
    #[serde(default)]
    pub room_noun: Option<String>,
    #[serde(default)]
    pub panel_depth: Option<u32>,
    /// 不传 = 不改；空串 `""` = 默认按 `-` 分割取最后一段；非空 = 正则提取房间号。
    #[serde(default)]
    pub extract_rule: Option<String>,
    /// 不传 = 不改；空串 `""` = 不校验房间号；非空 = 校验房间号的正则。
    #[serde(default)]
    pub name_rule: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CheckedRoomsRule {
    pub enabled: Option<bool>,
    pub key_words: Option<Vec<String>>,
    pub room_noun: Option<String>,
    pub panel_depth: Option<u32>,
    pub extract_rule: Option<String>,
    pub name_rule: Option<String>,
}

fn check_room_noun(raw: &str) -> Result<String, String> {
    let noun = raw.trim().to_ascii_uppercase();
    if noun.is_empty() || noun.len() > 16 || !noun.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("房间节点类型须为 1~16 位字母或数字（如 FRMW、SBFR）".into());
    }
    Ok(noun)
}

fn check_room_panel_depth(depth: u32) -> Result<u32, String> {
    if !(1..=8).contains(&depth) {
        return Err("面板搜索层数须在 1 到 8 之间".into());
    }
    Ok(depth)
}

fn check_room_name_rule(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.chars().count() > 256 {
        return Err("房间号命名正则太长（最多 256 个字符）".into());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("房间号命名正则里不能有控制字符".into());
    }
    Ok(trimmed.to_string())
}

pub fn check_rooms_rule_update(u: &RoomsRuleUpdate) -> Result<CheckedRoomsRule, String> {
    let key_words = match u.key_words.as_deref() {
        None => None,
        Some(words) if u.enabled == Some(false) && words.iter().all(|w| w.trim().is_empty()) => None,
        Some(words) => Some(check_room_key_words(words)?),
    };
    let room_noun = u.room_noun.as_deref().map(check_room_noun).transpose()?;
    let panel_depth = u.panel_depth.map(check_room_panel_depth).transpose()?;
    let extract_rule = u.extract_rule.as_deref().map(check_room_name_rule).transpose()?;
    let name_rule = u.name_rule.as_deref().map(check_room_name_rule).transpose()?;
    Ok(CheckedRoomsRule { enabled: u.enabled, key_words, room_noun, panel_depth, extract_rule, name_rule })
}

/// 仅写入房间配置到 `stack.toml` 的 `[backend.config_set]`，并同步到已生成的 `work/backend/DbOption.toml`。
/// 不碰端口、不要求服务停止，供 `PUT /v1/config/rooms` 热更新使用。
pub fn update_rooms_toml(stack_toml: &Path, u: &CheckedRoomsRule) -> Result<(), String> {
    let def_path = stack_toml.with_file_name("stack.default.toml");
    let src = if stack_toml.is_file() {
        std::fs::read_to_string(stack_toml).map_err(|e| format!("读取 stack.toml 失败: {e}"))?
    } else if def_path.is_file() {
        std::fs::read_to_string(&def_path).map_err(|e| format!("读取 stack.default.toml 失败: {e}"))?
    } else {
        return Err("找不到 stack.toml 或 stack.default.toml".into());
    };
    let mut next = src.trim_start_matches('\u{feff}').to_string();
    if let Some(on) = u.enabled {
        next = set_toml_section_kv(&next, "backend.config_set", ROOM_ENABLED_KEY, if on { "true" } else { "false" });
    }
    if let Some(words) = u.key_words.as_deref() {
        next = set_toml_section_kv(&next, "backend.config_set", ROOM_KEY_WORD_KEY, &toml_str_array(words));
    }
    if let Some(noun) = u.room_noun.as_deref() {
        next = set_toml_section_kv(&next, "backend.config_set", ROOM_NOUN_KEY, &toml_quote_str(noun));
    }
    if let Some(depth) = u.panel_depth {
        next = set_toml_section_kv(&next, "backend.config_set", ROOM_PANEL_DEPTH_KEY, &depth.to_string());
    }
    if let Some(extract) = u.extract_rule.as_deref() {
        next = set_toml_section_kv(&next, "backend.config_set", ROOM_EXTRACT_RULE_KEY, &toml_quote_str(extract));
    }
    if let Some(rule) = u.name_rule.as_deref() {
        next = set_toml_section_kv(&next, "backend.config_set", ROOM_NAME_RULE_KEY, &toml_quote_str(rule));
    }
    let parsed: toml::Table = next.parse().map_err(|e| format!("加上房间规则后 stack.toml 读不回来（{e}），没有写入"))?;
    std::fs::write(stack_toml, next.as_bytes()).map_err(|e| format!("写入 stack.toml 失败: {e}"))?;
    if let Some(root) = stack_toml.parent() {
        let be_path = backend_dbopt_path(&parsed, root);
        if be_path.is_file() {
            let mut s = std::fs::read_to_string(&be_path).map_err(|e| format!("读取 backend DbOption.toml 失败: {e}"))?;
            let room_anchors = [ROOM_KEY_WORD_KEY, ROOM_ENABLED_KEY];
            if let Some(on) = u.enabled {
                s = set_toml_top_level_kv_after(&s, ROOM_ENABLED_KEY, if on { "true" } else { "false" }, &[ROOM_KEY_WORD_KEY]);
            }
            if let Some(words) = u.key_words.as_deref() {
                s = set_toml_top_level_kv_after(&s, ROOM_KEY_WORD_KEY, &toml_str_array(words), &[ROOM_ENABLED_KEY]);
            }
            if let Some(noun) = u.room_noun.as_deref() {
                s = set_toml_top_level_kv_after(&s, ROOM_NOUN_KEY, &toml_quote_str(noun), &room_anchors);
            }
            if let Some(depth) = u.panel_depth {
                s = set_toml_top_level_kv_after(&s, ROOM_PANEL_DEPTH_KEY, &depth.to_string(), &room_anchors);
            }
            if let Some(extract) = u.extract_rule.as_deref() {
                s = set_toml_top_level_kv_after(&s, ROOM_EXTRACT_RULE_KEY, &toml_quote_str(extract), &room_anchors);
            }
            if let Some(rule) = u.name_rule.as_deref() {
                s = set_toml_top_level_kv_after(&s, ROOM_NAME_RULE_KEY, &toml_quote_str(rule), &room_anchors);
            }
            std::fs::write(&be_path, s.as_bytes()).map_err(|e| format!("写入 backend DbOption.toml 失败: {e}"))?;
        }
    }
    Ok(())
}

/// 已生成的后端配置在哪：`[backend] work_dir` 下的 `DbOption.toml`，没写 `work_dir` 是 `work/backend/DbOption.toml`。
fn backend_dbopt_path(parsed: &toml::Table, root: &Path) -> std::path::PathBuf {
    parsed
        .get("backend")
        .and_then(|v| v.as_table())
        .map(|b| text(b.get("work_dir")))
        .filter(|s| !s.trim().is_empty())
        .map(|s| resolve_cfg_path(root, s.trim()).join("DbOption.toml"))
        .unwrap_or_else(|| root.join("work/backend/DbOption.toml"))
}

pub(crate) const ARCHIVE_DIR: &str = "AIOS_HISTORY_ARCHIVE_DIR";
// Older stack.ps1 rejects unknown backend keys. A dormant env key is accepted but never opens a writer.
const SAVED_ARCHIVE_DIR: &str = "AIOS_HISTORY_SAVED_DIR";

pub(crate) fn archive_env<'a>(t: &'a toml::Table, key: &str) -> Option<&'a str> {
    let env = t.get("backend")?.get("env")?.as_table()?;
    env.iter().find(|(k, _)| k.eq_ignore_ascii_case(key))?.1.as_str().filter(|s| !s.is_empty())
}

fn archive_target(root: &Path, t: &toml::Table) -> std::path::PathBuf {
    archive_env(t, ARCHIVE_DIR)
        .or_else(|| archive_env(t, SAVED_ARCHIVE_DIR))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            let raw = root.to_string_lossy();
            Path::new(raw.strip_prefix(r"\\?\").unwrap_or(&raw)).join("data/history-archive")
        })
}

fn checked_archive_dir(dir: &Path) -> Result<std::path::PathBuf, String> {
    use std::path::Component;
    if !dir.is_absolute() || dir.parent().is_none() || dir.components().any(|c| c == Component::ParentDir) {
        return Err("历史归档需要独立的绝对目录".into());
    }
    let mut existing = dir;
    for item in dir.ancestors() {
        match std::fs::symlink_metadata(item) {
            Ok(md) => {
                #[cfg(windows)]
                let link = std::os::windows::fs::MetadataExt::file_attributes(&md) & 0x400 != 0;
                #[cfg(not(windows))]
                let link = md.is_symlink();
                if link || !md.is_dir() {
                    return Err("归档目录不能是文件或目录联接".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                existing = item.parent().ok_or("找不到归档目录所在卷")?;
            }
            Err(_) => return Err("无法检查站点归档目录权限".into()),
        }
    }
    Ok(existing.to_path_buf())
}

pub(crate) fn check_archive_enable(root: &Path, install: &Path) -> Result<(), String> {
    use crate::{sites, upgrade_store};
    let config = read_toml_file(&root.join("stack.toml")).ok_or("请先配置本站点")?;
    let dir = archive_target(root, &config);
    let existing = checked_archive_dir(&dir)?;
    let normal = |p: &Path| {
        let name = p.to_string_lossy();
        let name = name.strip_prefix(r"\\?\").unwrap_or(&name);
        std::path::PathBuf::from(if cfg!(windows) { name.to_lowercase() } else { name.to_owned() })
    };
    let target = normal(&dir);
    let overlap = |p: &Path| target.starts_with(normal(p)) || normal(p).starts_with(&target);
    let backend = config.get("backend").ok_or("请先配置模型服务")?;
    let work = resolve_cfg_path(root, backend.get("work_dir").and_then(|s| s.as_str()).unwrap_or("work/backend"));
    let assets = resolve_cfg_path(&work, archive_env(&config, "PLANT_ASSET_ROOT").unwrap_or("assets"));
    let db = config.get("database").and_then(|d| d.get("data_dir")).and_then(|s| s.as_str()).unwrap_or("data/surreal");
    if normal(root).starts_with(&target) || overlap(&assets) || overlap(&resolve_cfg_path(root, db))
        || overlap(&work.join("direct-index")) || normal(&work).starts_with(&target)
        || ["bin", "web", "www", "logs", "tmp", "run", "sites"].iter().any(|d| overlap(&root.join(d))) {
        return Err("历史归档目录不能与站点程序、数据库或资产目录重叠".into());
    }
    let reg = sites::load_registry(install).map_err(|_| "无法核对其他站点的历史归档目录")?;
    let roots = std::iter::once(install.to_path_buf()).chain(reg.sites.iter().map(|e| sites::site_root(install, &e.dir)));
    for other in roots {
        if normal(&other) == normal(root) { continue; }
        let file = other.join("stack.toml");
        if file.try_exists().map_err(|_| "无法核对其他站点的归档目录")? {
            let t = read_toml_file(&file).ok_or("无法读取其他站点配置")?;
            if overlap(&archive_target(&other, &t)) {
                return Err("另一个站点已使用此归档目录，请为本站点选择独立目录".into());
            }
        }
    }
    if backend.get("enabled").and_then(|v| v.as_bool()) == Some(false)
        || archive_env(&config, "AIOS_STORE_MODE").is_some_and(|s| !s.eq_ignore_ascii_case("rocksdb")) {
        return Err("仅持久 RocksDB 模型服务可开启历史归档".into());
    }
    let minimum = archive_env(&config, "AIOS_HISTORY_MIN_FREE_MIB").unwrap_or("4096").parse::<u64>().map_err(|_| "归档保留容量配置无效")?.max(512);
    if upgrade_store::disk_free_bytes(&existing) <= minimum.saturating_mul(1024 * 1024) {
        return Err("归档目录所在卷空间不足或不可访问".into());
    }
    let exe = resolve_cfg_path(root, backend.get("exe").and_then(|s| s.as_str()).unwrap_or("bin/aios-database.exe"));
    let runtime = match archive_env(&config, "AIOS_DUCKDB_DIR") {
        Some(d) => std::path::PathBuf::from(d),
        None => exe.parent().ok_or("模型服务目录无效")?.join("duckdb"),
    };
    checked_archive_dir(&runtime)?;
    let manifest = upgrade_store::installed_manifest(root).ok_or("未找到完整的历史归档运行库清单，请升级整站")?;
    for name in ["duckdb.dll", "ducklake.duckdb_extension"] {
        let path = runtime.join(name);
        let rel = format!("bin/duckdb/{name}");
        let entry = manifest.files.iter().find(|f| f.path == rel).ok_or("本站点未交付历史归档运行库，请升级整站")?;
        upgrade_store::check_no_reparse(&runtime, name).map_err(|_| "归档运行库不能使用链接")?;
        if !path.is_file() || entry.bytes == 0 || path.metadata().map(|m| m.len()).ok() != Some(entry.bytes)
            || upgrade_store::file_sha256(&path).ok().as_ref() != Some(&entry.sha256) {
            return Err("历史归档运行库缺失或与安装清单不一致".into());
        }
    }
    Ok(())
}

pub(crate) fn update_archive_toml(root: &Path, path: &Path, on: bool) -> Result<(), String> {
    let source = std::fs::read_to_string(path).map_err(|_| "读取站点归档配置失败")?;
    let source = source.trim_start_matches('\u{feff}');
    let t: toml::Table = source.parse().map_err(|_| "站点配置无效")?;
    if on == archive_env(&t, ARCHIVE_DIR).is_some() { return Ok(()); }
    let target = archive_target(root, &t);
    let raw = target.to_str().ok_or("历史归档目录编码无效")?;
    let key = t.get("backend").and_then(|b| b.get("env")).and_then(|v| v.as_table())
        .and_then(|env| env.keys().find(|k| k.eq_ignore_ascii_case(ARCHIVE_DIR)))
        .map(String::as_str).unwrap_or(ARCHIVE_DIR);
    let next = if on {
        let existing = checked_archive_dir(&target)?;
        let probe = existing.join(format!(".archive-write-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()));
        std::fs::File::create_new(&probe).map_err(|_| "历史归档目录不可写")?;
        std::fs::remove_file(probe).map_err(|_| "历史归档目录不允许清理临时文件")?;
        let next = remove_toml_section_key(source, "backend.env", SAVED_ARCHIVE_DIR);
        set_toml_section_value(&next, "backend.env", key, &toml_quote_str(raw))
    } else {
        let next = remove_toml_section_key(source, "backend.env", key);
        set_toml_section_value(&next, "backend.env", SAVED_ARCHIVE_DIR, &toml_quote_str(raw))
    };
    let parsed: toml::Table = next.parse().map_err(|_| "写入前校验历史归档设置失败")?;
    if archive_env(&parsed, ARCHIVE_DIR).is_some() != on || archive_target(root, &parsed) != target {
        return Err("历史归档设置冲突，未写入".into());
    }
    std::fs::write(path, next).map_err(|_| "保存历史归档设置失败".into())
}

const ROOM_AUDIT_KEY: &str = "room_audit";

/// 房间计算复核开关此刻配成什么（下次启动后端时生效的值）：已生成的后端配置优先，再看
/// `[backend.config_set]`；都没写是关（后端默认关）。读不到 `stack.toml` 也当关。
pub fn room_audit_configured(stack_toml: &Path) -> bool {
    let Some(parsed) = std::fs::read_to_string(stack_toml).ok().and_then(|s| s.trim_start_matches('\u{feff}').parse::<toml::Table>().ok()) else {
        return false;
    };
    let root = stack_toml.parent().unwrap_or(Path::new(""));
    let work = read_toml_file(&backend_dbopt_path(&parsed, root));
    let config_set = parsed.get("backend").and_then(|b| b.get("config_set")).and_then(|v| v.as_table()).cloned();
    [work, config_set].into_iter().flatten().find_map(|t| t.get(ROOM_AUDIT_KEY).and_then(|v| v.as_bool())).unwrap_or(false)
}

/// 写房间计算复核开关：`stack.toml` 的 `[backend.config_set]`，已生成的后端配置一并改。后端重启后生效。
pub fn update_room_audit_toml(stack_toml: &Path, on: bool) -> Result<(), String> {
    let src = std::fs::read_to_string(stack_toml).map_err(|e| format!("读取 stack.toml 失败: {e}"))?;
    let value = if on { "true" } else { "false" };
    let next = set_toml_section_kv(src.trim_start_matches('\u{feff}'), "backend.config_set", ROOM_AUDIT_KEY, value);
    let parsed: toml::Table = next.parse().map_err(|e| format!("加上复核开关后 stack.toml 读不回来（{e}），没有写入"))?;
    std::fs::write(stack_toml, next.as_bytes()).map_err(|e| format!("写入 stack.toml 失败: {e}"))?;
    let be_path = backend_dbopt_path(&parsed, stack_toml.parent().unwrap_or(Path::new("")));
    if be_path.is_file() {
        let s = std::fs::read_to_string(&be_path).map_err(|e| format!("读取 backend DbOption.toml 失败: {e}"))?;
        std::fs::write(&be_path, set_toml_top_level_kv_after(&s, ROOM_AUDIT_KEY, value, &[ROOM_KEY_WORD_KEY, ROOM_ENABLED_KEY]).as_bytes())
            .map_err(|e| format!("写入 backend DbOption.toml 失败: {e}"))?;
    }
    Ok(())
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

/// 提取单行 TOML 值后面的行尾注释（连同前导空白）；跳过引号字符串内部的 `#`。
fn inline_comment_tail(rhs: &str) -> &str {
    let bytes = rhs.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut esc = false;
    while i < bytes.len() {
        let b = bytes[i];
        if esc {
            esc = false;
            i += 1;
            continue;
        }
        match quote {
            Some(b'"') if b == b'\\' => esc = true,
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'#' => {
                    let mut start = i;
                    while start > 0 && matches!(bytes[start - 1], b' ' | b'\t') {
                        start -= 1;
                    }
                    return &rhs[start..];
                }
                _ => {}
            },
        }
        i += 1;
    }
    ""
}

fn set_toml_top_level_kv(src: &str, key: &str, value_literal: &str) -> String {
    set_toml_top_level_kv_after(src, key, value_literal, &[])
}

fn set_toml_top_level_kv_after(src: &str, key: &str, value_literal: &str, after_keys: &[&str]) -> String {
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
    if let Some(i) = key_idx {
        let end = value_end(&lines, i);
        let tail = if end == i + 1 {
            lines[i].split_once('=').map_or("", |(_, rhs)| inline_comment_tail(rhs)).to_string()
        } else {
            String::new()
        };
        lines[i] = format!("{key} = {value_literal}{tail}");
        lines.drain(i + 1..end);
    } else {
        let mut insert_at = first_sec;
        'outer: for anchor in after_keys {
            for idx in 0..first_sec {
                let trimmed = lines[idx].trim();
                if !trimmed.starts_with('#') && !trimmed.is_empty() {
                    if let Some((k, _)) = trimmed.split_once('=') {
                        if k.trim() == *anchor {
                            insert_at = value_end(&lines, idx);
                            break 'outer;
                        }
                    }
                }
            }
        }
        lines.insert(insert_at, format!("{key} = {value_literal}"));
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

/// stack.toml 的布置平台地址只放主机名；端口单列一栏。IPv6 字面量写成 `[::1]`。
fn check_puhua_host(field: &str, val: &str) -> Result<(), String> {
    check_toml_safe_str(field, val)?;
    if val.len() > 253 {
        return Err(format!("{field} 不能超过 253 个字符"));
    }
    if val.chars().any(|c| c.is_whitespace() || c == '/') {
        return Err(format!("{field} 不能包含空白或斜杠"));
    }
    let bracketed = val.starts_with('[') && val.ends_with(']');
    if !bracketed && val.contains(':') {
        return Err(format!("{field} 请只填 IP 或主机名，端口请在「布置平台材料库端口」里填"));
    }
    Ok(())
}

/// 把旧格式的 `host:port` 拆成两栏。端口不是 1..=65535 的数字时整串仍按主机名看待。
fn split_puhua_host_port(raw: &str) -> (String, Option<String>) {
    let value = raw.trim();
    if value.is_empty() {
        return (String::new(), None);
    }
    let (host, tail) = if let Some(rest) = value.strip_prefix('[') {
        match rest.find(']') {
            Some(end) => (&value[..end + 2], rest[end + 1..].trim_start_matches(':')),
            None => (value, ""),
        }
    } else {
        match value.rsplit_once(':') {
            Some((host, port)) => (host, port),
            None => (value, ""),
        }
    };
    let port = tail.trim();
    let valid = !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p > 0);
    if !valid {
        return (value.to_string(), None);
    }
    (host.trim().to_string(), Some(port.to_string()))
}

/// rs-server 只认 `puhua_database_ip = host[:port]` 这一个键；stack.toml 里是地址、端口两栏，写库时合成。
fn join_puhua_host_port(host: &str, port: &str) -> String {
    let host = host.trim();
    let port = port.trim();
    if host.is_empty() {
        return String::new();
    }
    if port.is_empty() || split_puhua_host_port(host).1.is_some() {
        return host.to_string();
    }
    format!("{host}:{port}")
}

fn check_plat_url(field: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    check_toml_safe_str(field, trimmed)?;
    if trimmed.chars().any(char::is_whitespace) {
        return Err(format!("{field} 不能包含空白"));
    }
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("布置平台地址（plat_url）须以 http:// 或 https:// 开头".into());
    }
    Ok(trimmed.to_string())
}

fn check_plat_ukey(field: &str, raw: &str) -> Result<(), String> {
    if raw.len() > 1024 {
        return Err(format!("{field} 太长（超过 1024 个字符）"));
    }
    if raw.chars().any(|c| c.is_control()) {
        return Err(format!("{field} 不能包含控制字符"));
    }
    Ok(())
}

fn check_mysql_port(field: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let port: u16 = trimmed.parse().map_err(|_| format!("{field} 必须是 1 到 65535 之间的整数"))?;
    if port == 0 {
        return Err(format!("{field} 必须是 1 到 65535 之间的整数"));
    }
    Ok(port.to_string())
}

pub fn update_services_toml(stack_toml: &Path, u: &ServicesPortUpdate) -> Result<(), String> {
    update_services_toml_with_agent_port(stack_toml, u, None)
}

/// 服务设置里要写进 TOML 的几项，查过、收拾好了的样子。
struct CheckedServices {
    db_host: Option<String>,
    db_user: Option<String>,
    db_pass: Option<String>,
    rs_plat_url: Option<String>,
    rs_plat_ukey: Option<String>,
    rs_puhua_ip: Option<String>,
    rs_puhua_port: Option<String>,
    rs_puhua_user: Option<String>,
    rs_puhua_pass: Option<String>,
    rs_mysql_ip: Option<String>,
    rs_mysql_port: Option<String>,
    rs_mysql_user: Option<String>,
    rs_mysql_pass: Option<String>,
    room_words: Option<Vec<String>>,
    room_noun: Option<String>,
    room_panel_depth: Option<u32>,
    room_extract_rule: Option<String>,
    room_name_rule: Option<String>,
    stack_name: Option<String>,
}

/// 写服务设置之前、不用读文件就能查的都在这里：端口（不能是 0、不能是代理的端口、四个不能重复），
/// 以及会写进 TOML 字符串里的几项。
fn checked_services(u: &ServicesPortUpdate, agent_port: Option<u16>) -> Result<CheckedServices, String> {
    if let Some(values) = &u.resources {
        crate::resources::check(values)?;
        if values.database_memory_limit_mb.is_some() && u.database_host.as_deref().is_some_and(|h| !crate::resources::local_host(h)) {
            return Err("外部数据库不能在本机设置内存上限".into());
        }
    }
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
    let rs_plat_url = u.rs_plat_url.as_deref().map(|v| check_plat_url("rs_server.plat_url", v)).transpose()?;
    let rs_plat_ukey = match u.rs_plat_ukey.as_deref() {
        Some("") | None => None,
        Some(ukey) => {
            check_plat_ukey("rs_server.plat_ukey", ukey)?;
            Some(ukey.to_string())
        }
    };
    // 旧客户端会把端口塞在地址里（`10.0.0.10:3306`）：这里拆开，显式端口优先。
    let mut rs_puhua_embedded_port = None;
    let rs_puhua_ip = match u.rs_puhua_database_ip.as_deref().map(str::trim) {
        None => None,
        Some("") => Some(String::new()),
        Some(raw) => {
            let (host, port) = split_puhua_host_port(raw);
            rs_puhua_embedded_port = port;
            check_puhua_host("rs_server.puhua_database_ip", &host)?;
            Some(host)
        }
    };
    let rs_puhua_port = match u.rs_puhua_database_port.as_deref().map(str::trim) {
        None => rs_puhua_embedded_port,
        Some("") => Some(String::new()),
        Some(port) => Some(check_mysql_port("rs_server.puhua_database_port", port)?),
    };
    // 地址清空时端口没有意义：一并清掉，免得留下一个指向空的端口。
    let rs_puhua_port = if rs_puhua_ip.as_deref() == Some("") { Some(String::new()) } else { rs_puhua_port };
    let rs_puhua_user = match u.rs_puhua_database_user.as_deref().map(str::trim) {
        None => None,
        Some("") => Some(String::new()),
        Some(user) => {
            check_toml_escapable_str("rs_server.puhua_database_user", user)?;
            Some(user.to_string())
        }
    };
    let rs_puhua_pass = match u.rs_puhua_database_password.as_deref() {
        Some("") | None => None,
        Some(pass) => {
            check_toml_escapable_str("rs_server.puhua_database_password", pass)?;
            Some(pass.to_string())
        }
    };
    let rs_mysql_ip = match u.rs_mysql_ip.as_deref().map(str::trim) {
        None => None,
        Some("") => Some(String::new()),
        Some(ip) => {
            check_toml_host("rs_server.mysql_ip", ip)?;
            Some(ip.to_string())
        }
    };
    let rs_mysql_port = u.rs_mysql_port.as_deref().map(|v| check_mysql_port("rs_server.mysql_port", v)).transpose()?;
    let rs_mysql_user = match u.rs_mysql_user.as_deref().map(str::trim) {
        None => None,
        Some("") => Some(String::new()),
        Some(user) => {
            check_toml_escapable_str("rs_server.mysql_user", user)?;
            Some(user.to_string())
        }
    };
    let rs_mysql_pass = match u.rs_mysql_password.as_deref() {
        Some("") | None => None,
        Some(pass) => {
            check_toml_escapable_str("rs_server.mysql_password", pass)?;
            Some(pass.to_string())
        }
    };
    let room_words = u.room_key_words.as_deref().map(check_room_key_words).transpose()?;
    let room_noun = u.room_noun.as_deref().map(check_room_noun).transpose()?;
    let room_panel_depth = u.room_panel_depth.map(check_room_panel_depth).transpose()?;
    let room_extract_rule = u.room_extract_rule.as_deref().map(check_room_name_rule).transpose()?;
    let room_name_rule = u.room_name_rule.as_deref().map(check_room_name_rule).transpose()?;
    let stack_name = match u.stack_name.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() => {
            check_toml_safe_str("stack_name", name)?;
            Some(name.to_string())
        }
        _ => None,
    };
    Ok(CheckedServices {
        db_host,
        db_user,
        db_pass,
        rs_plat_url,
        rs_plat_ukey,
        rs_puhua_ip,
        rs_puhua_port,
        rs_puhua_user,
        rs_puhua_pass,
        rs_mysql_ip,
        rs_mysql_port,
        rs_mysql_user,
        rs_mysql_pass,
        room_words,
        room_noun,
        room_panel_depth,
        room_extract_rule,
        room_name_rule,
        stack_name,
    })
}

/// 只查不写：[`update_services_toml_with_agent_port`] 会做的、不用读文件的那些检查。
/// 新建站点在动磁盘之前先过这一关。
pub fn check_services_update(u: &ServicesPortUpdate, agent_port: Option<u16>) -> Result<(), String> {
    checked_services(u, agent_port).map(|_| ())
}

pub fn update_services_toml_with_agent_port(stack_toml: &Path, u: &ServicesPortUpdate, agent_port: Option<u16>) -> Result<(), String> {
    let CheckedServices {
        db_host,
        db_user,
        db_pass,
        rs_plat_url,
        rs_plat_ukey,
        rs_puhua_ip,
        rs_puhua_port,
        rs_puhua_user,
        rs_puhua_pass,
        rs_mysql_ip,
        rs_mysql_port,
        rs_mysql_user,
        rs_mysql_pass,
        room_words,
        room_noun,
        room_panel_depth,
        room_extract_rule,
        room_name_rule,
        stack_name,
    } = checked_services(u, agent_port)?;
    let ports = [("database", u.database), ("backend", u.backend), ("rs_server", u.rs_server), ("frontend", u.frontend)];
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
    let set_or_remove_rs = |doc: String, key: &str, opt: Option<&str>| -> String {
        match opt {
            None => doc,
            Some("") => remove_toml_section_key(&doc, "rs_server", key),
            Some(v) => set_toml_section_kv(&doc, "rs_server", key, &toml_quote_str(v)),
        }
    };
    next = set_or_remove_rs(next, "plat_url", rs_plat_url.as_deref());
    if let Some(ukey) = rs_plat_ukey.as_deref() {
        next = set_toml_section_kv(&next, "rs_server", "plat_ukey", &toml_quote_str(ukey));
    }
    next = set_or_remove_rs(next, "puhua_database_ip", rs_puhua_ip.as_deref());
    next = set_or_remove_rs(next, "puhua_database_port", rs_puhua_port.as_deref());
    next = set_or_remove_rs(next, "puhua_database_user", rs_puhua_user.as_deref());
    if let Some(pass) = rs_puhua_pass.as_deref() {
        next = set_toml_section_kv(&next, "rs_server", "puhua_database_password", &toml_quote_str(pass));
    }
    next = set_or_remove_rs(next, "mysql_ip", rs_mysql_ip.as_deref());
    next = set_or_remove_rs(next, "mysql_port", rs_mysql_port.as_deref());
    next = set_or_remove_rs(next, "mysql_user", rs_mysql_user.as_deref());
    if let Some(pass) = rs_mysql_pass.as_deref() {
        next = set_toml_section_kv(&next, "rs_server", "mysql_password", &toml_quote_str(pass));
    }
    next = set_toml_section_kv(&next, "listen", "loopback_only", if u.loopback_only { "true" } else { "false" });
    if let Some(name) = stack_name.as_deref() {
        next = set_toml_section_kv(&next, "stack", "name", &format!("\"{name}\""));
    }
    if let Some(on) = u.room_enabled {
        next = set_toml_section_kv(&next, "backend.config_set", ROOM_ENABLED_KEY, if on { "true" } else { "false" });
    }
    if let Some(words) = room_words.as_deref() {
        next = set_toml_section_kv(&next, "backend.config_set", ROOM_KEY_WORD_KEY, &toml_str_array(words));
    }
    if let Some(noun) = room_noun.as_deref() {
        next = set_toml_section_kv(&next, "backend.config_set", ROOM_NOUN_KEY, &toml_quote_str(noun));
    }
    if let Some(depth) = room_panel_depth {
        next = set_toml_section_kv(&next, "backend.config_set", ROOM_PANEL_DEPTH_KEY, &depth.to_string());
    }
    if let Some(extract) = room_extract_rule.as_deref() {
        next = set_toml_section_kv(&next, "backend.config_set", ROOM_EXTRACT_RULE_KEY, &toml_quote_str(extract));
    }
    if let Some(rule) = room_name_rule.as_deref() {
        next = set_toml_section_kv(&next, "backend.config_set", ROOM_NAME_RULE_KEY, &toml_quote_str(rule));
    }
    if let Some(values) = &u.resources {
        let table = next.parse::<toml::Table>().map_err(|_| "无法解析站点配置，未写入资源设置")?;
        let policy = resource_settings(&table, stack_toml.parent().unwrap_or(Path::new(".")), false).1;
        check_policy(values, policy)?;
        next = write_resources(next, values);
        next.parse::<toml::Table>().map_err(|_| "资源配置格式错误，未写入")?;
    }
    let has_rs_ext = rs_plat_url.is_some()
        || rs_plat_ukey.is_some()
        || rs_puhua_ip.is_some()
        || rs_puhua_port.is_some()
        || rs_puhua_user.is_some()
        || rs_puhua_pass.is_some()
        || rs_mysql_ip.is_some()
        || rs_mysql_port.is_some()
        || rs_mysql_user.is_some()
        || rs_mysql_pass.is_some();
    if has_rs_ext || u.room_enabled.is_some() || room_words.is_some() || room_noun.is_some() || room_panel_depth.is_some() || room_extract_rule.is_some() || room_name_rule.is_some() {
        next.parse::<toml::Table>().map_err(|e| format!("加上设置后 stack.toml 读不回来（{e}），没有写入"))?;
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
            let cleared_rs = [
                ("plat_url", rs_plat_url.as_deref()),
                ("puhua_database_ip", rs_puhua_ip.as_deref()),
                ("puhua_database_user", rs_puhua_user.as_deref()),
                ("ip", rs_mysql_ip.as_deref()),
                ("user", rs_mysql_user.as_deref()),
            ];
            let need_clear_rs = cleared_rs.iter().any(|(_, v)| *v == Some("")) || rs_mysql_port.as_deref() == Some("");
            if need_clear_rs {
                let parsed = next.parse::<toml::Table>().ok();
                let rs_path = parsed
                    .as_ref()
                    .and_then(|t| t.get("rs_server"))
                    .and_then(|v| v.as_table())
                    .map(|s| text(s.get("work_dir")))
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| resolve_cfg_path(root, s.trim()).join("DbOption.toml"))
                    .unwrap_or_else(|| root.join("work/rs-server/DbOption.toml"));
                if rs_path.is_file() {
                    let mut s = std::fs::read_to_string(&rs_path).map_err(|e| format!("读取 rs-server DbOption.toml 失败: {e}"))?;
                    for (k, v) in cleared_rs {
                        if v == Some("") {
                            s = set_toml_top_level_kv(&s, k, "\"\"");
                        }
                    }
                    if rs_mysql_port.as_deref() == Some("") {
                        s = set_toml_top_level_kv(&s, "port", "\"3306\"");
                    }
                    std::fs::write(&rs_path, s.as_bytes()).map_err(|e| format!("写入 rs-server DbOption.toml 失败: {e}"))?;
                }
            }
        }
    }
    Ok(())
}

// ───────────────────────── 新建站点时生成配置（规范 042） ─────────────────────────

/// 一行里注释从哪个字节开始（字符串里的 `#` 不算）；没有注释是 `None`。
fn comment_start(line: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    let mut chars = line.char_indices();
    while let Some((i, c)) = chars.next() {
        match quote {
            Some('"') if c == '\\' => {
                chars.next();
            }
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '"' | '\'' => quote = Some(c),
                '#' => return Some(i),
                _ => {}
            },
        }
    }
    None
}

/// 同 [`set_toml_section_kv`]，多三样：原来的值写了好几行（多行数组）时整段换掉；那一行行尾的注释留着；
/// 没有这个键时加在这一节最后一个键的后面（不是下一节标题的前面，免得落到下一节的说明文字后头）。
fn set_toml_section_value(src: &str, section: &str, key: &str, value_literal: &str) -> String {
    let eol = if src.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = src.lines().map(|l| l.to_string()).collect();
    let header = |line: &str| -> Option<String> {
        let t = line.trim();
        if t.starts_with('[') && !t.starts_with("[[") { t.find(']').map(|end| t[1..end].trim().to_string()) } else { None }
    };
    let key_of = |line: &str| -> Option<String> {
        let code = &line[..comment_start(line).unwrap_or(line.len())];
        code.split_once('=').map(|(k, _)| k.trim().to_string())
    };
    let new_line = format!("{key} = {value_literal}");
    match lines.iter().position(|l| header(l).as_deref() == Some(section)) {
        None => {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(format!("[{section}]"));
            lines.push(new_line);
        }
        Some(start) => {
            // 在这一节里逐个键往下走：多行的值整段跳过，免得把数组里的 `[...]` 行当成下一节的标题
            let mut found: Option<(usize, usize)> = None;
            let mut after_last_key = start + 1;
            let mut i = start + 1;
            while i < lines.len() && header(&lines[i]).is_none() {
                match key_of(&lines[i]) {
                    Some(k) => {
                        let end = value_end(&lines, i);
                        if found.is_none() && k == key {
                            found = Some((i, end));
                        }
                        after_last_key = end;
                        i = end;
                    }
                    None => i += 1,
                }
            }
            match found {
                Some((at, end)) => {
                    let comment = if end == at + 1 { comment_start(&lines[at]).map(|c| lines[at][c..].trim_end().to_string()) } else { None };
                    lines[at] = match comment {
                        Some(c) => format!("{new_line}   {c}"),
                        None => new_line,
                    };
                    lines.drain(at + 1..end);
                }
                None => lines.insert(after_last_key, new_line),
            }
        }
    }
    let mut out = lines.join(eol);
    if src.ends_with('\n') && !out.ends_with('\n') {
        out.push_str(eol);
    }
    out
}

/// 新建站点时的工程参数：先过 [`check_project`]，再多查两样——入口（`stack.ps1`）必填的四项不能空，
/// `code` 放得进 TOML 的整数。
pub fn check_new_project(p: &ProjectForm) -> Result<(), String> {
    check_project(p)?;
    for (key, label, value) in [("name", "工程名", &p.name), ("e3d_root", "E3D 工程根目录", &p.e3d_root), ("code", "工程代号", &p.code), ("e3d_version", "E3D 版本", &p.e3d_version)] {
        if value.trim().is_empty() {
            return Err(format!("{label}（{key}）不能空"));
        }
    }
    if p.code.trim().parse::<i64>().is_err() {
        return Err("工程代号（code）太大".into());
    }
    Ok(())
}

/// 这份工程参数实际用的 MDB 名：空着就是 `ALL`（[`write_project`] 也这么写）。
pub fn mdb_of(p: &ProjectForm) -> &str {
    match p.mdb.trim() {
        "" => "ALL",
        mdb => mdb,
    }
}

/// 把工程参数写进 `[project]` 一节，别的行和行尾注释留着。给新建站点用：那时它没有服务在跑，也还没生成过后端配置，
/// 所以只写 `stack.toml` 这一个文件。写法同桌面端首次配置时的那一份：`e3d_root` 的反斜杠换成正斜杠；
/// `dir` 空着就不写（原来有就删掉）；`code` 写成整数；`mdb` 空着写 `ALL`。
pub fn write_project(stack_toml: &Path, p: &ProjectForm) -> Result<(), String> {
    check_new_project(p)?;
    let code: i64 = p.code.trim().parse().map_err(|_| "工程代号（code）太大".to_string())?;
    let src = std::fs::read_to_string(stack_toml).map_err(|e| format!("读取 stack.toml 失败: {e}"))?;
    let mdb = mdb_of(p);
    let e3d_root = crate::fsx::normalize_path(&p.e3d_root).replace('\\', "/");
    let mut next = src.trim_start_matches('\u{feff}').to_string();
    next = set_toml_section_value(&next, "project", "e3d_root", &toml_quote_str(&e3d_root));
    next = set_toml_section_value(&next, "project", "name", &toml_quote_str(p.name.trim()));
    next = match p.dir.trim() {
        "" => remove_toml_section_key(&next, "project", "dir"),
        dir => set_toml_section_value(&next, "project", "dir", &toml_quote_str(dir)),
    };
    next = set_toml_section_value(&next, "project", "code", &code.to_string());
    next = set_toml_section_value(&next, "project", "e3d_version", &toml_quote_str(p.e3d_version.trim()));
    next = set_toml_section_value(&next, "project", "mdb", &toml_quote_str(mdb));
    let back = next.parse::<toml::Table>().map_err(|e| format!("写上工程参数后 stack.toml 读不回来（{e}），没有写入"))?;
    let project = back.get("project").and_then(|v| v.as_table());
    let same = project.is_some_and(|t| {
        text(t.get("name")) == p.name.trim() && text(t.get("e3d_root")) == e3d_root && t.get("code").and_then(|v| v.as_integer()) == Some(code) && text(t.get("dir")) == p.dir.trim()
    });
    if !same {
        return Err("写上工程参数后读回来的值不对，没有写入".into());
    }
    std::fs::write(stack_toml, next.as_bytes()).map_err(|e| format!("写入 stack.toml 失败: {e}"))
}

fn protect_ports_in(t: &toml::Table) -> Vec<u16> {
    t.get("guard")
        .and_then(|g| g.get("protect_ports"))
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_integer()).filter_map(|x| u16::try_from(x).ok()).collect())
        .unwrap_or_default()
}

/// 把一批端口并进这份配置的 `[guard] protect_ports`（原有的留着，不重复，从小到大排），返回并完之后的名单。
///
/// 新建站点时把当时别的站点的端口和代理的端口列进新站点自己的名单：入口（`stack.ps1`）不动名单里端口上的进程，
/// 自己的服务也不许配到这些端口上。只改这一份文件。
pub fn add_protect_ports(stack_toml: &Path, ports: &[u16]) -> Result<Vec<u16>, String> {
    let raw = std::fs::read_to_string(stack_toml).map_err(|e| format!("读取 stack.toml 失败: {e}"))?;
    let src = raw.trim_start_matches('\u{feff}');
    let table = src.parse::<toml::Table>().map_err(|e| format!("解析 stack.toml 失败: {e}"))?;
    let mut all = protect_ports_in(&table);
    let before = all.len();
    for p in ports {
        if *p != 0 && !all.contains(p) {
            all.push(*p);
        }
    }
    if all.len() == before {
        return Ok(all);
    }
    all.sort_unstable();
    let literal = format!("[{}]", all.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(", "));
    let next = set_toml_section_value(src, "guard", "protect_ports", &literal);
    let back = next.parse::<toml::Table>().map_err(|e| format!("加上受保护端口后 stack.toml 读不回来（{e}），没有写入"))?;
    if protect_ports_in(&back) != all {
        return Err("加上受保护端口后读回来的名单不对，没有写入".into());
    }
    std::fs::write(stack_toml, next.as_bytes()).map_err(|e| format!("写入 stack.toml 失败: {e}"))?;
    Ok(all)
}

/// 新建站点向导要的几项缺省值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackagedDefaults {
    pub loopback_only: bool,
    pub e3d_version: String,
    pub mdb: String,
    pub room_enabled: bool,
}

/// 只从发布包带的缺省配置（`stack.default.toml`）和它指的后端配置模板里读：不看任何站点自己的 `stack.toml`，
/// 也不看哪个站点生成出来的后端配置。读不到的项用和入口一样的缺省（不只听本机、`ALL`、有房间）。
pub fn packaged_defaults(install_root: &Path) -> PackagedDefaults {
    let packaged = crate::config::site_paths::stack_toml(install_root).with_file_name("stack.default.toml");
    let t = read_toml_file(&packaged).unwrap_or_default();
    let section = |name: &str| t.get(name).and_then(|v| v.as_table());
    let project = section("project");
    PackagedDefaults {
        loopback_only: section("listen").and_then(|l| l.get("loopback_only")).and_then(|v| v.as_bool()).unwrap_or(false),
        e3d_version: project.map(|p| text(p.get("e3d_version"))).unwrap_or_default(),
        mdb: project.map(|p| text(p.get("mdb"))).filter(|m| !m.trim().is_empty()).unwrap_or_else(|| "ALL".into()),
        // 第二个参数本来是「生成出来的后端配置」：这里故意给一个不存在的路径，只看缺省配置和模板
        room_enabled: rooms_from(section("backend"), Path::new(""), install_root).enabled,
    }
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
    let db_host = if db_host.is_empty() { "127.0.0.1".to_string() } else { db_host };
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

    let room_noun = match config_set.and_then(|s| s.get(ROOM_NOUN_KEY)) {
        None => None,
        Some(v) => Some(check_room_noun(v.as_str().ok_or("[backend.config_set] 的 room_noun 要写成字符串，如 \"FRMW\"")?)?),
    };
    let room_panel_depth = match config_set.and_then(|s| s.get(ROOM_PANEL_DEPTH_KEY)) {
        None => None,
        Some(v) => {
            let n = v.as_integer().and_then(|i| u32::try_from(i).ok()).ok_or("[backend.config_set] 的 room_panel_depth 要写成 1~8 的整数")?;
            Some(check_room_panel_depth(n)?)
        }
    };
    let room_extract_rule = match config_set.and_then(|s| s.get(ROOM_EXTRACT_RULE_KEY)) {
        None => None,
        Some(v) => Some(check_room_name_rule(v.as_str().ok_or("[backend.config_set] 的 room_extract_rule 要写成字符串")?)?),
    };
    let room_name_rule = match config_set.and_then(|s| s.get(ROOM_NAME_RULE_KEY)) {
        None => None,
        Some(v) => Some(check_room_name_rule(v.as_str().ok_or("[backend.config_set] 的 room_name_rule 要写成字符串")?)?),
    };

    let proj = sec("project");
    let e3d_root = proj.map(|p| crate::fsx::normalize_path(&text(p.get("e3d_root"))).replace('\\', "/")).unwrap_or_default();
    let proj_name = proj.map(|p| text(p.get("name"))).unwrap_or_default();
    let proj_dir = proj.map(|p| text(p.get("dir"))).unwrap_or_default();
    let project_name = if proj_name.trim().is_empty() { proj_dir.trim() } else { proj_name.trim() };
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
        if !project_name.is_empty() {
            s = set_toml_top_level_kv(&s, "project_name", &toml_quote_str(project_name));
            s = set_toml_top_level_kv(&s, "project_folder", &toml_quote_str(proj_dir.trim()));
        }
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
        for key in RESOURCE_KEYS {
            if let Some(value) = config_set.and_then(|t| t.get(key)).and_then(toml::Value::as_integer) {
                s = set_toml_top_level_kv(&s, key, &value.to_string());
            }
        }
        if let Some(on) = room_enabled { s = set_toml_top_level_kv(&s, ROOM_ENABLED_KEY, if on { "true" } else { "false" }); }
        let room_anchors = [ROOM_KEY_WORD_KEY, ROOM_ENABLED_KEY];
        if let Some(words) = room_words.as_deref() { s = set_toml_top_level_kv_after(&s, ROOM_KEY_WORD_KEY, &toml_str_array(words), &[ROOM_ENABLED_KEY]); }
        if let Some(noun) = room_noun.as_deref() { s = set_toml_top_level_kv_after(&s, ROOM_NOUN_KEY, &toml_quote_str(noun), &room_anchors); }
        if let Some(depth) = room_panel_depth { s = set_toml_top_level_kv_after(&s, ROOM_PANEL_DEPTH_KEY, &depth.to_string(), &room_anchors); }
        if let Some(extract) = room_extract_rule.as_deref() { s = set_toml_top_level_kv_after(&s, ROOM_EXTRACT_RULE_KEY, &toml_quote_str(extract), &room_anchors); }
        if let Some(rule) = room_name_rule.as_deref() { s = set_toml_top_level_kv_after(&s, ROOM_NAME_RULE_KEY, &toml_quote_str(rule), &room_anchors); }
        std::fs::write(&be_path, s.as_bytes()).map_err(|e| format!("写入 backend DbOption.toml 失败: {e}"))?;
    }

    let rs_sec = sec("rs_server");
    let rs_plat_url = rs_sec.map(|s| text(s.get("plat_url"))).map(|v| check_plat_url("rs_server.plat_url", &v)).transpose()?.unwrap_or_default();
    let rs_plat_ukey = rs_sec.and_then(|s| s.get("plat_ukey")).and_then(|v| v.as_str()).unwrap_or("").to_string();
    if !rs_plat_ukey.is_empty() {
        check_plat_ukey("rs_server.plat_ukey", &rs_plat_ukey)?;
    }
    // 旧 stack.toml 可能还把端口写在地址里：先拆开再校验，最后合成回 rs-server 认的 `host[:port]`。
    let (rs_puhua_ip, rs_puhua_embedded_port) = split_puhua_host_port(
        &rs_sec.map(|s| text(s.get("puhua_database_ip"))).unwrap_or_default(),
    );
    let rs_puhua_port = rs_sec
        .map(|s| text(s.get("puhua_database_port")))
        .unwrap_or_default()
        .trim()
        .to_string();
    let rs_puhua_port = if rs_puhua_port.is_empty() {
        rs_puhua_embedded_port.unwrap_or_default()
    } else {
        rs_puhua_port
    };
    if !rs_puhua_ip.is_empty() {
        check_puhua_host("rs_server.puhua_database_ip", &rs_puhua_ip)?;
    }
    if !rs_puhua_port.is_empty() {
        check_mysql_port("rs_server.puhua_database_port", &rs_puhua_port)?;
    }
    let rs_puhua_conn_host = join_puhua_host_port(&rs_puhua_ip, &rs_puhua_port);
    let rs_puhua_user = rs_sec.map(|s| text(s.get("puhua_database_user"))).unwrap_or_default().trim().to_string();
    if !rs_puhua_user.is_empty() {
        check_toml_escapable_str("rs_server.puhua_database_user", &rs_puhua_user)?;
    }
    let rs_puhua_pass = rs_sec.and_then(|s| s.get("puhua_database_password")).and_then(|v| v.as_str()).unwrap_or("").to_string();
    if !rs_puhua_pass.is_empty() {
        check_toml_escapable_str("rs_server.puhua_database_password", &rs_puhua_pass)?;
    }
    let rs_mysql_ip = rs_sec.map(|s| text(s.get("mysql_ip"))).unwrap_or_default().trim().to_string();
    if !rs_mysql_ip.is_empty() {
        check_toml_host("rs_server.mysql_ip", &rs_mysql_ip)?;
    }
    let rs_mysql_port = rs_sec.map(|s| text(s.get("mysql_port"))).map(|v| check_mysql_port("rs_server.mysql_port", &v)).transpose()?.unwrap_or_default();
    let rs_mysql_user = rs_sec.map(|s| text(s.get("mysql_user"))).unwrap_or_default().trim().to_string();
    if !rs_mysql_user.is_empty() {
        check_toml_escapable_str("rs_server.mysql_user", &rs_mysql_user)?;
    }
    let rs_mysql_pass = rs_sec.and_then(|s| s.get("mysql_password")).and_then(|v| v.as_str()).unwrap_or("").to_string();
    if !rs_mysql_pass.is_empty() {
        check_toml_escapable_str("rs_server.mysql_password", &rs_mysql_pass)?;
    }

    let rs_path = rs_sec
        .map(|b| text(b.get("work_dir")))
        .filter(|s| !s.trim().is_empty())
        .map(|s| resolve_cfg_path(root, s.trim()).join("DbOption.toml"))
        .unwrap_or_else(|| root.join("work/rs-server/DbOption.toml"));
    if rs_path.is_file() {
        let mut s = std::fs::read_to_string(&rs_path).map_err(|e| format!("读取 rs-server DbOption.toml 失败: {e}"))?;
        if !e3d_root.is_empty() { s = set_toml_top_level_kv(&s, "project_path", &format!("\"{e3d_root}\"")); }
        if !project_name.is_empty() {
            s = set_toml_top_level_kv(&s, "project_name", &toml_quote_str(project_name));
            s = set_toml_top_level_kv(&s, "project_folder", &toml_quote_str(proj_dir.trim()));
        }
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
        s = set_toml_top_level_kv_after(&s, "aios_database_url", &format!("\"http://127.0.0.1:{be_port}\""), &["server_release_ip"]);
        if !rs_plat_url.is_empty() { s = set_toml_top_level_kv(&s, "plat_url", &toml_quote_str(&rs_plat_url)); }
        if !rs_plat_ukey.is_empty() { s = set_toml_top_level_kv_after(&s, "plat_ukey", &toml_quote_str(&rs_plat_ukey), &["plat_url"]); }
        if !rs_puhua_conn_host.is_empty() { s = set_toml_top_level_kv(&s, "puhua_database_ip", &toml_quote_str(&rs_puhua_conn_host)); }
        if !rs_puhua_user.is_empty() { s = set_toml_top_level_kv(&s, "puhua_database_user", &toml_quote_str(&rs_puhua_user)); }
        if !rs_puhua_pass.is_empty() { s = set_toml_top_level_kv(&s, "puhua_database_password", &toml_quote_str(&rs_puhua_pass)); }
        if !rs_mysql_ip.is_empty() { s = set_toml_top_level_kv(&s, "ip", &toml_quote_str(&rs_mysql_ip)); }
        if !rs_mysql_port.is_empty() { s = set_toml_top_level_kv(&s, "port", &toml_quote_str(&rs_mysql_port)); }
        if !rs_mysql_user.is_empty() { s = set_toml_top_level_kv(&s, "user", &toml_quote_str(&rs_mysql_user)); }
        if !rs_mysql_pass.is_empty() { s = set_toml_top_level_kv(&s, "password", &toml_quote_str(&rs_mysql_pass)); }
        std::fs::write(&rs_path, s.as_bytes()).map_err(|e| format!("写入 rs-server DbOption.toml 失败: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_values_are_scoped_persisted_and_round_trip_without_disclosing_env() {
        let dir = std::env::temp_dir().join(format!("resource-test-{}", std::process::id()));
        let be = dir.join("work/backend");
        std::fs::create_dir_all(&be).unwrap();
        let file = dir.join("stack.toml");
        let work = be.join("DbOption.toml");
        std::fs::write(&work, "geometry_workers = 6\n[other]\nvalue = true\n").unwrap();
        std::fs::write(&file, "[database]\nmemory_limit_mb = 2048 # keep\n[database.env]\nSURREAL_ROCKSDB_BLOCK_CACHE_SIZE = '123'\n[backend]\n[backend.env]\nUNRELATED_ENV = 'never-show'\n[backend.config_set]\nother_option = true\n").unwrap();
        let patch = proto::ResourceSettings {
            database_memory_limit_mb: Some(0), backend_memory_budget_mb: Some(3072), memory_enforce: Some(true),
            model_root_inflight_max: Some(3), geometry_workers: Some(2), data_batch_workers: Some(1),
            model_read_connections: Some(0),
        };
        let mut change = ServicesPortUpdate {
            database: 50101, backend: 50102, rs_server:50103, frontend:50104,
            resources:Some(patch.clone()), ..Default::default()
        };
        update_services_toml(&file, &change).unwrap();
        let stack = read_toml_file(&file).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().contains("# keep"));
        assert_eq!(stack["database"]["env"]["SURREAL_ROCKSDB_BLOCK_CACHE_SIZE"].as_str(),Some("123"));
        assert_eq!(stack["backend"]["env"]["AIOS_MEMORY_ENFORCE"].as_str(),Some("1"));
        assert_eq!(stack["backend"]["env"]["UNRELATED_ENV"].as_str(),Some("never-show"));
        assert_eq!(stack["backend"]["config_set"]["other_option"].as_bool(),Some(true));
        let (current, policy) = resource_settings(&stack, &dir, false);
        assert!(policy.managed && policy.cache_overrides);
        assert_eq!(current,patch);
        assert!(!serde_json::to_string(&summary(&file, &dir, None, &[], "")).unwrap().contains("never-show"));
        let generated = read_toml_file(&work).unwrap();
        assert_eq!(generated["geometry_workers"].as_integer(),Some(2));
        assert_eq!(generated["model_root_inflight_max"].as_integer(),Some(3));
        assert_eq!(generated["other"]["value"].as_bool(),Some(true));
        change.resources = Some(proto::ResourceSettings { memory_enforce:Some(false), ..Default::default() });
        update_services_toml(&file,&change).unwrap();
        let stack = read_toml_file(&file).unwrap();
        let (after,_) = resource_settings(&stack, &dir, true);
        assert_eq!(after, proto::ResourceSettings {memory_enforce:Some(false), ..patch});
        let original = std::fs::read(&file).unwrap();
        change.resources = Some(proto::ResourceSettings {geometry_workers: Some(0),..Default::default()});
        assert!(update_services_toml(&file,&change).is_err());
        assert_eq!(original,std::fs::read(&file).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
    fn sync_project_name_and_folder_independently() {
        let root = std::env::temp_dir().join(format!("deploy-agent-project-{}", std::process::id()));
        let stack = root.join("stack.toml");
        let files = ["backend", "rs-server"].map(|svc| root.join("work").join(svc).join("DbOption.toml"));
        for file in &files {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "project_name = \"OLD\"\n").unwrap();
        }
        for (name, dir, expected) in [("工程甲", "1516", "工程甲"), ("  ", "AMS", "AMS"), ("工程乙", "", "工程乙")] {
            std::fs::write(&stack, format!("[project]\nname = \"{name}\"\ndir = \"{dir}\"\ncode = 1516\n")).unwrap();
            sync_work_dboptions(&root, &stack).unwrap();
            for file in &files {
                let t: toml::Table = std::fs::read_to_string(file).unwrap().parse().unwrap();
                assert_eq!(t["project_name"].as_str(), Some(expected));
                assert_eq!(t["project_folder"].as_str(), Some(dir));
                assert_eq!(t["project_code"].as_integer(), Some(1516));
            }
        }
        std::fs::remove_dir_all(root).unwrap();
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
            room_noun: None,
            room_panel_depth: None,
            room_extract_rule: None,
            room_name_rule: None,
            ..Default::default()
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
        let custom: toml::Table = std::fs::read_to_string(dir.join("custom_work/be/DbOption.toml")).unwrap().parse().unwrap();
        assert_eq!(custom["project_name"].as_str(), Some("AMS"));
        assert_eq!(custom["project_folder"].as_str(), Some("AMS_REAL"));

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
    fn the_room_audit_switch_lands_in_config_set_and_the_generated_backend_config() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-stackcfg-room-audit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("work/backend")).unwrap();
        let toml_p = dir.join("stack.toml");
        let dbopt_p = dir.join("work/backend/DbOption.toml");
        std::fs::write(&toml_p, "[backend]\nport = 8022\n").unwrap();
        assert!(!room_audit_configured(&toml_p), "都没写就是关");

        // 还没生成后端配置：只进 config_set，下次生成时带进去
        update_room_audit_toml(&toml_p, true).unwrap();
        let stack: toml::Table = std::fs::read_to_string(&toml_p).unwrap().parse().unwrap();
        assert_eq!(stack["backend"]["config_set"]["room_audit"].as_bool(), Some(true));
        assert!(room_audit_configured(&toml_p));

        // 生成过的后端配置一并改，且优先于 config_set
        std::fs::write(&dbopt_p, "v_port = 8009\nroom_audit = true\n\n[rvm_check]\nenabled = true\n").unwrap();
        update_room_audit_toml(&toml_p, false).unwrap();
        let dbopt: toml::Table = std::fs::read_to_string(&dbopt_p).unwrap().parse().unwrap();
        assert_eq!(dbopt["room_audit"].as_bool(), Some(false));
        assert_eq!(dbopt["rvm_check"]["enabled"].as_bool(), Some(true), "别的节不动");
        assert!(!room_audit_configured(&toml_p));
        std::fs::write(&dbopt_p, "room_audit = true\n").unwrap();
        assert!(room_audit_configured(&toml_p), "后端读的是生成的那份");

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

    /// 发布包里缺省配置的样子（带行尾注释、节与节之间有说明文字），缩短了的。
    const PACKAGED: &str = "# 说明\n[project]\ne3d_root = \"D:/AVEVA/Projects/E3D3.1\"   # E3D 工程根目录\nname = \"AvevaMarineSample\"              # 项目名 = 文件夹 #1\ncode = 1516                             # 项目编码\ne3d_version = \"e3d31\"                   # 版本\nmdb = \"ALL\"                             # MDB\n\n# ───── 端口 ─────\n[database]\nexe = \"bin/surreal.exe\"\nport = 8009\n\n[backend]\nexe = \"bin/aios-database.exe\"\nport = 8022\nconfig_template = \"config/DbOption.factory.toml\"\n\n[rs_server]\nport = 9098\n\n[frontend]\nport = 3100\n\n[listen]\nloopback_only = false\n\n[stack]\nname = \"plant-stack\"\nroot = \".\"\n";

    #[test]
    fn a_new_site_config_is_generated_from_the_packaged_default() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-stackcfg-newsite-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let def = dir.join("stack.default.toml");
        let toml_p = dir.join("stack.toml");
        std::fs::write(&def, PACKAGED).unwrap();

        // 新建站点生成配置的三步：照缺省配置写端口和服务设置，写工程参数，列受保护端口
        let svc = ServicesPortUpdate {
            database: 8109,
            backend: 8122,
            rs_server: 9198,
            frontend: 3200,
            loopback_only: true,
            stack_name: Some("二期".into()),
            database_password: Some("pw-only-here".into()),
            room_enabled: Some(false),
            ..Default::default()
        };
        check_services_update(&svc, Some(8600)).unwrap();
        update_services_toml_with_agent_port(&toml_p, &svc, Some(8600)).unwrap();
        let form = ProjectForm { e3d_root: " D:\\AVEVA\\Projects\\E3D3.1 ".into(), name: "二期".into(), dir: "二期_REAL".into(), code: "0042".into(), mdb: String::new(), e3d_version: "e3d31".into() };
        write_project(&toml_p, &form).unwrap();
        assert_eq!(add_protect_ports(&toml_p, &[8600, 8009, 8022, 9098, 3100, 8009, 0]).unwrap(), vec![3100, 8009, 8022, 8600, 9098]);

        let saved = std::fs::read_to_string(&toml_p).unwrap();
        let t: toml::Table = saved.parse().unwrap();
        let project = t["project"].as_table().unwrap();
        assert_eq!(
            (project["e3d_root"].as_str(), project["name"].as_str(), project["dir"].as_str(), project["code"].as_integer(), project["mdb"].as_str(), project["e3d_version"].as_str()),
            (Some("D:/AVEVA/Projects/E3D3.1"), Some("二期"), Some("二期_REAL"), Some(42), Some("ALL"), Some("e3d31"))
        );
        assert_eq!(["database", "backend", "rs_server", "frontend"].map(|s| t[s]["port"].as_integer()), [Some(8109), Some(8122), Some(9198), Some(3200)]);
        assert_eq!(t["guard"]["protect_ports"].as_array().unwrap().iter().filter_map(|v| v.as_integer()).collect::<Vec<_>>(), vec![3100, 8009, 8022, 8600, 9098]);
        assert_eq!((t["stack"]["name"].as_str(), t["stack"]["root"].as_str(), t["listen"]["loopback_only"].as_bool()), (Some("二期"), Some("."), Some(true)));
        assert_eq!((t["database"]["password"].as_str(), t["backend"]["config_set"]["room_enabled"].as_bool()), (Some("pw-only-here"), Some(false)));
        assert_eq!(t["backend"]["config_template"].as_str(), Some("config/DbOption.factory.toml"), "没让改的行原样留着");
        // [project] 的行尾注释留着（注释里的 # 也不丢）；新加的 dir 紧跟在这一节最后一个键后面，没有跑到下一节的说明文字后头
        assert!(saved.contains("name = \"二期\"   # 项目名 = 文件夹 #1\n"), "{saved}");
        assert!(saved.contains("code = 42   # 项目编码\n"), "{saved}");
        assert!(saved.find("dir = \"二期_REAL\"").unwrap() < saved.find("# ───── 端口").unwrap(), "{saved}");
        // 配置摘要读得回来，而且不带口令
        let sum = summary(&toml_p, &dir, None, &[], "0.1.0");
        assert_eq!(sum.project.as_ref().map(|p| (p.name.as_str(), p.code.as_str())), Some(("二期", "42")));
        assert_eq!(sum.guard.protect_ports, vec![3100, 8009, 8022, 8600, 9098]);
        assert!(sum.database.password_set && !serde_json::to_string(&sum).unwrap().contains("pw-only-here"));
        // 包里带的缺省配置一个字节没动；这个文件夹里也没有多出别的文件
        assert_eq!(std::fs::read_to_string(&def).unwrap(), PACKAGED);
        let mut names: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, vec!["stack.default.toml".to_string(), "stack.toml".to_string()]);

        // 再并一次：没有新端口就不写；有新的就并进去，不重复
        let before = std::fs::read_to_string(&toml_p).unwrap();
        assert_eq!(add_protect_ports(&toml_p, &[8009, 0]).unwrap().len(), 5);
        assert_eq!(std::fs::read_to_string(&toml_p).unwrap(), before);
        assert_eq!(add_protect_ports(&toml_p, &[8700, 8009]).unwrap(), vec![3100, 8009, 8022, 8600, 8700, 9098]);
        assert_eq!(std::fs::read_to_string(&toml_p).unwrap().matches("protect_ports").count(), 1);
        // 列为受保护之后，这个站点自己的服务就配不到别的站点的端口上去了
        let onto_other = ServicesPortUpdate { database: 8009, ..svc.clone() };
        assert!(update_services_toml_with_agent_port(&toml_p, &onto_other, Some(8600)).unwrap_err().contains("protect_ports"));

        // dir 改成空：那一行删掉；只改 [project]，端口和受保护名单不动
        write_project(&toml_p, &ProjectForm { dir: String::new(), ..form.clone() }).unwrap();
        let t: toml::Table = std::fs::read_to_string(&toml_p).unwrap().parse().unwrap();
        assert!(t["project"].get("dir").is_none());
        assert_eq!((t["database"]["port"].as_integer(), t["guard"]["protect_ports"].as_array().map(|a| a.len())), (Some(8109), Some(6)));

        // 必填的四项空着、代号太大、带引号：拒绝，文件不动
        let before = std::fs::read_to_string(&toml_p).unwrap();
        for bad in [
            ProjectForm { name: "  ".into(), ..form.clone() },
            ProjectForm { e3d_root: String::new(), ..form.clone() },
            ProjectForm { code: String::new(), ..form.clone() },
            ProjectForm { e3d_version: String::new(), ..form.clone() },
            ProjectForm { code: "99999999999999999999999".into(), ..form.clone() },
            ProjectForm { name: "a\"b".into(), ..form.clone() },
        ] {
            assert!(check_new_project(&bad).is_err() && write_project(&toml_p, &bad).is_err(), "{bad:?}");
        }
        assert_eq!(std::fs::read_to_string(&toml_p).unwrap(), before);

        // 只查不写的那一关：和真写时拒绝的是同一批，而且不要任何文件
        for bad in [
            ServicesPortUpdate { database: 0, ..svc.clone() },
            ServicesPortUpdate { frontend: 8600, ..svc.clone() },
            ServicesPortUpdate { backend: 8109, ..svc.clone() },
            ServicesPortUpdate { database_host: Some("127.0.0.1:8009".into()), ..svc.clone() },
            ServicesPortUpdate { stack_name: Some("bad\\".into()), ..svc.clone() },
            ServicesPortUpdate { room_key_words: Some(vec![]), ..svc.clone() },
            ServicesPortUpdate { database_user: Some("a\nb".into()), ..svc.clone() },
        ] {
            assert!(check_services_update(&bad, Some(8600)).is_err(), "{bad:?}");
            assert!(update_services_toml_with_agent_port(&dir.join("nowhere").join("stack.toml"), &bad, Some(8600)).is_err());
        }
        assert!(!dir.join("nowhere").exists());

        // 受保护名单原来写了好几行：整段换掉，同一节里别的键留着
        let multi = dir.join("multi.toml");
        std::fs::write(&multi, "[guard]\nprotect_ports = [\n  8023,   # 别人的\n  8029,\n]\nmin_commit_free_gb = 6\n\n[database]\nport = 8009\n").unwrap();
        assert_eq!(add_protect_ports(&multi, &[8600]).unwrap(), vec![8023, 8029, 8600]);
        let t: toml::Table = std::fs::read_to_string(&multi).unwrap().parse().unwrap();
        assert_eq!((t["guard"]["min_commit_free_gb"].as_integer(), t["database"]["port"].as_integer()), (Some(6), Some(8009)));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wizard_defaults_come_from_the_package_not_from_a_site() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-stackcfg-defaults-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::create_dir_all(dir.join("work/backend")).unwrap();
        // 包里的缺省配置和后端配置模板
        std::fs::write(dir.join("stack.default.toml"), "[project]\ne3d_version = \"e3d210\"\n[backend]\nconfig_template = \"config/DbOption.factory.toml\"\n[listen]\nloopback_only = true\n").unwrap();
        std::fs::write(dir.join("config/DbOption.factory.toml"), "room_enabled = false\n").unwrap();
        // 默认站点自己的配置和它生成出来的后端配置，每一项都和包里的相反：不该被读到
        std::fs::write(dir.join("stack.toml"), "[project]\ne3d_version = \"e3d31\"\nmdb = \"SITE-A\"\n[backend.config_set]\nroom_enabled = true\n[listen]\nloopback_only = false\n").unwrap();
        std::fs::write(dir.join("work/backend/DbOption.toml"), "room_enabled = true\n").unwrap();
        assert_eq!(packaged_defaults(&dir), PackagedDefaults { loopback_only: true, e3d_version: "e3d210".into(), mdb: "ALL".into(), room_enabled: false });

        // 包里什么都没写（或者根本没有那份文件）：用和入口一样的缺省
        let bare = PackagedDefaults { loopback_only: false, e3d_version: String::new(), mdb: "ALL".into(), room_enabled: true };
        std::fs::write(dir.join("stack.default.toml"), "").unwrap();
        assert_eq!(packaged_defaults(&dir), bare);
        std::fs::remove_file(dir.join("stack.default.toml")).unwrap();
        assert_eq!(packaged_defaults(&dir), bare);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_project_normalizes_unc_and_double_escaped_unc_paths() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-stackcfg-unc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let toml_p = dir.join("stack.toml");
        std::fs::write(&toml_p, PACKAGED).unwrap();

        for raw in [
            "\\\\10.30.230.8\\projects$\\E3D2.1",
            "//10.30.230.8/projects$/E3D2.1",
            "\\\\\\\\10.30.230.8\\\\projects$\\\\E3D2.1",
        ] {
            let form = ProjectForm {
                e3d_root: raw.into(),
                name: "AMS".into(),
                dir: String::new(),
                code: "1516".into(),
                mdb: "ALL".into(),
                e3d_version: "2.1".into(),
            };
            write_project(&toml_p, &form).unwrap();
            let t: toml::Table = std::fs::read_to_string(&toml_p).unwrap().parse().unwrap();
            assert_eq!(t["project"]["e3d_root"].as_str(), Some("//10.30.230.8/projects$/E3D2.1"), "raw={raw}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rs_server_puhua_and_mysql_config_syncs_safely_without_leaking_secrets() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-stackcfg-rs-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("work/rs-server")).unwrap();
        let toml_p = dir.join("stack.toml");
        let rs_dbopt = dir.join("work/rs-server/DbOption.toml");
        std::fs::write(&toml_p, "[database]\nport = 8009\n[backend]\nport = 8022\n[rs_server]\nport = 9098\n[frontend]\nport = 3100\n").unwrap();
        std::fs::write(&rs_dbopt, "server_release_ip = \"0.0.0.0:9098\"\nplat_url = \"\"\npuhua_database_ip = \"\"\n").unwrap();

        let base = ServicesPortUpdate { database: 8009, backend: 8022, rs_server: 9098, frontend: 3100, ..Default::default() };

        // 1. 写入布置平台接口与 MySQL 配置
        let upd = ServicesPortUpdate {
            rs_plat_url: Some(" http://plat.example.invalid:8080/ ".into()),
            rs_plat_ukey: Some("secret\\ukey\"01".into()),
            rs_puhua_database_ip: Some("10.0.0.10:3306".into()),
            rs_puhua_database_user: Some("ph_admin".into()),
            rs_puhua_database_password: Some("ph\\pass\"99".into()),
            rs_mysql_ip: Some("10.0.0.11".into()),
            rs_mysql_port: Some("3307".into()),
            rs_mysql_user: Some("my_admin".into()),
            rs_mysql_password: Some("my_pass_88".into()),
            ..base.clone()
        };
        update_services_toml_with_agent_port(&toml_p, &upd, Some(8600)).unwrap();

        let t: toml::Table = std::fs::read_to_string(&toml_p).unwrap().parse().unwrap();
        let rs = t["rs_server"].as_table().unwrap();
        assert_eq!(rs["plat_url"].as_str(), Some("http://plat.example.invalid:8080"));
        assert_eq!(rs["plat_ukey"].as_str(), Some("secret\\ukey\"01"));
        assert_eq!(rs["puhua_database_ip"].as_str(), Some("10.0.0.10"));
        assert_eq!(rs["puhua_database_port"].as_str(), Some("3306"));
        assert_eq!(rs["puhua_database_user"].as_str(), Some("ph_admin"));
        assert_eq!(rs["puhua_database_password"].as_str(), Some("ph\\pass\"99"));
        assert_eq!(rs["mysql_ip"].as_str(), Some("10.0.0.11"));
        assert_eq!(rs["mysql_port"].as_str(), Some("3307"));
        assert_eq!(rs["mysql_user"].as_str(), Some("my_admin"));
        assert_eq!(rs["mysql_password"].as_str(), Some("my_pass_88"));

        let d: toml::Table = std::fs::read_to_string(&rs_dbopt).unwrap().parse().unwrap();
        assert_eq!(d["plat_url"].as_str(), Some("http://plat.example.invalid:8080"));
        assert_eq!(d["plat_ukey"].as_str(), Some("secret\\ukey\"01"));
        assert_eq!(d["puhua_database_ip"].as_str(), Some("10.0.0.10:3306"));
        assert_eq!(d["puhua_database_user"].as_str(), Some("ph_admin"));
        assert_eq!(d["puhua_database_password"].as_str(), Some("ph\\pass\"99"));
        assert_eq!(d["ip"].as_str(), Some("10.0.0.11"));
        assert_eq!(d["port"].as_str(), Some("3307"));
        assert_eq!(d["user"].as_str(), Some("my_admin"));
        assert_eq!(d["password"].as_str(), Some("my_pass_88"));

        // 2. summary 绝不回传明文密钥
        let sum = summary(&toml_p, &dir, None, &[], "0.1.0");
        assert_eq!(sum.rs_server.plat_url, "http://plat.example.invalid:8080");
        assert!(sum.rs_server.plat_ukey_set);
        assert_eq!(sum.rs_server.puhua_database_ip, "10.0.0.10");
        assert_eq!(sum.rs_server.puhua_database_port, "3306");
        assert_eq!(sum.rs_server.puhua_database_user, "ph_admin");
        assert!(sum.rs_server.puhua_database_password_set);
        assert_eq!(sum.rs_server.mysql_ip, "10.0.0.11");
        assert_eq!(sum.rs_server.mysql_port, "3307");
        assert_eq!(sum.rs_server.mysql_user, "my_admin");
        assert!(sum.rs_server.mysql_password_set);
        let json = serde_json::to_string(&sum).unwrap();
        for secret in ["secret", "ukey\"01", "ph\\pass", "my_pass_88"] {
            assert!(!json.contains(secret), "摘要绝不能泄漏 {secret}");
        }

        // 2b. 只改端口：stack.toml 仍是地址、端口两栏，DbOption 合成新端口
        let port_only = ServicesPortUpdate {
            rs_puhua_database_port: Some("3307".into()),
            ..base.clone()
        };
        update_services_toml_with_agent_port(&toml_p, &port_only, Some(8600)).unwrap();
        let t3: toml::Table = std::fs::read_to_string(&toml_p).unwrap().parse().unwrap();
        assert_eq!(t3["rs_server"]["puhua_database_ip"].as_str(), Some("10.0.0.10"));
        assert_eq!(t3["rs_server"]["puhua_database_port"].as_str(), Some("3307"));
        let d3: toml::Table = std::fs::read_to_string(&rs_dbopt).unwrap().parse().unwrap();
        assert_eq!(d3["puhua_database_ip"].as_str(), Some("10.0.0.10:3307"));

        // 3. 留空密钥再次保存：保留原密钥不被清空；清空 plat_url 则同步清空
        let keep_and_clear = ServicesPortUpdate {
            rs_plat_url: Some(String::new()),
            rs_puhua_database_ip: Some(String::new()),
            rs_mysql_ip: Some(String::new()),
            rs_mysql_port: Some(String::new()),
            ..base.clone()
        };
        update_services_toml_with_agent_port(&toml_p, &keep_and_clear, Some(8600)).unwrap();
        let d2: toml::Table = std::fs::read_to_string(&rs_dbopt).unwrap().parse().unwrap();
        assert_eq!(d2["plat_ukey"].as_str(), Some("secret\\ukey\"01"));
        assert_eq!(d2["puhua_database_password"].as_str(), Some("ph\\pass\"99"));
        assert_eq!(d2["password"].as_str(), Some("my_pass_88"));
        assert_eq!(d2["plat_url"].as_str(), Some(""));
        assert_eq!(d2["puhua_database_ip"].as_str(), Some(""));
        assert_eq!(d2["ip"].as_str(), Some(""));
        assert_eq!(d2["port"].as_str(), Some("3306"));

        // 4. 从已手工编辑的 work/rs-server/DbOption.toml 兜底读取
        let dir_fb = dir.join("fb");
        std::fs::create_dir_all(dir_fb.join("work/rs-server")).unwrap();
        let fb_toml = dir_fb.join("stack.toml");
        std::fs::write(&fb_toml, "[database]\nport = 8009\n[backend]\nport = 8022\n[rs_server]\nport = 9098\n[frontend]\nport = 3100\n").unwrap();
        std::fs::write(
            dir_fb.join("work/rs-server/DbOption.toml"),
            "plat_url = \"http://hand.example.invalid/\"\nplat_ukey = \"hand-ukey\"\npuhua_database_ip = \"10.1.2.3:3306\"\npuhua_database_user = \"hand_ph\"\npuhua_database_password = \"hand_pw\"\nip = \"10.1.2.4\"\nport = \"3308\"\nuser = \"hand_my\"\npassword = \"hand_mypw\"\n",
        )
        .unwrap();
        let sum_fb = summary(&fb_toml, &dir_fb, None, &[], "0.1.0");
        assert_eq!(sum_fb.rs_server.plat_url, "http://hand.example.invalid");
        assert!(sum_fb.rs_server.plat_ukey_set);
        assert_eq!(sum_fb.rs_server.puhua_database_ip, "10.1.2.3");
        assert_eq!(sum_fb.rs_server.puhua_database_port, "3306");
        assert_eq!(sum_fb.rs_server.mysql_ip, "10.1.2.4");
        assert_eq!(sum_fb.rs_server.mysql_port, "3308");
        assert!(sum_fb.rs_server.mysql_password_set);

        // 5. 非法输入拦截
        for bad in [
            ServicesPortUpdate { rs_plat_url: Some("ftp://bad".into()), ..base.clone() },
            ServicesPortUpdate { rs_plat_url: Some("http://bad url".into()), ..base.clone() },
            ServicesPortUpdate { rs_mysql_port: Some("0".into()), ..base.clone() },
            ServicesPortUpdate { rs_mysql_port: Some("70000".into()), ..base.clone() },
            ServicesPortUpdate { rs_mysql_port: Some("abc".into()), ..base.clone() },
            ServicesPortUpdate { rs_mysql_ip: Some("10.0.0.1:3306".into()), ..base.clone() },
            ServicesPortUpdate { rs_puhua_database_ip: Some("10.0.0.1/bad".into()), ..base.clone() },
            ServicesPortUpdate { rs_puhua_database_ip: Some("10.0.0.1:bad".into()), ..base.clone() },
            ServicesPortUpdate { rs_puhua_database_port: Some("70000".into()), ..base.clone() },
            ServicesPortUpdate { rs_puhua_database_port: Some("abc".into()), ..base.clone() },
            ServicesPortUpdate { rs_plat_ukey: Some("bad\nukey".into()), ..base.clone() },
        ] {
            assert!(check_services_update(&bad, Some(8600)).is_err(), "{bad:?}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_toml_top_level_kv_preserves_inline_comments_and_inserts_near_anchor() {
        let src = concat!(
            "server_release_ip = \"0.0.0.0:9098\"   # 监听地址\n",
            "plat_url = \"http://a#b\"   # 带井号字符串的注释\n",
            "room_enabled = true\n",
            "room_key_word = [\"-RM\"]\n",
            "\n",
            "# ── 兼容区 ──\n",
            "enable_log = false\n",
        );
        let s1 = set_toml_top_level_kv(src, "server_release_ip", "\"127.0.0.1:9013\"");
        assert!(s1.contains("server_release_ip = \"127.0.0.1:9013\"   # 监听地址\n"), "{s1}");
        let s2 = set_toml_top_level_kv(&s1, "plat_url", "\"http://10.27.11.179:80\"");
        assert!(s2.contains("plat_url = \"http://10.27.11.179:80\"   # 带井号字符串的注释\n"), "{s2}");

        let s3 = set_toml_top_level_kv_after(&s2, "aios_database_url", "\"http://127.0.0.1:8022\"", &["server_release_ip"]);
        let s4 = set_toml_top_level_kv_after(&s3, "plat_ukey", "\"tok\"", &["plat_url"]);
        let s5 = set_toml_top_level_kv_after(&s4, "room_audit", "true", &["room_key_word", "room_enabled"]);
        let lines: Vec<&str> = s5.lines().collect();
        let pos = |prefix: &str| lines.iter().position(|l| l.starts_with(prefix)).unwrap();
        assert_eq!(pos("aios_database_url ="), pos("server_release_ip =") + 1, "{s5}");
        assert_eq!(pos("plat_ukey ="), pos("plat_url =") + 1, "{s5}");
        assert_eq!(pos("room_audit ="), pos("room_key_word =") + 1, "{s5}");
        assert!(pos("room_audit =") < pos("enable_log ="), "新键不应落到兼容区之后:\n{s5}");
    }
}
