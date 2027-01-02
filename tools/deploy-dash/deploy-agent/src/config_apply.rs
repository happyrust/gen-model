//! 配置变更影响面分析、原子落盘与按需单服务选择性重启。
//!
//! 职责边界：
//! - 纯函数 [`plan_config_apply`] 根据当前配置摘要、运行态和补丁，计算实际发生变化的字段、
//!   受影响服务集合以及需要重启的运行中服务（无副作用，可直接单测）；
//! - [`apply_config_files`] 负责快照保护下的 `stack.toml` 与 `work/*/DbOption.toml` 写入与失败回滚；
//! - [`execute_selective_restart`] 负责在停服前做后端忙态预检，仅按拓扑逆序停止受影响且运行中的服务，
//!   写入配置后再按拓扑正序仅拉起这批服务，未受影响的服务全程保持运行。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use deploy_dash_proto as proto;
use proto::{
    ConfigApplyMode, ConfigApplyPlan, ConfigApplyRequest, ConfigApplyResponse, ConfigFieldChange, ConfigSummary, ProjectForm, SvcName,
};

use crate::backend::StackState;
use crate::stackcfg::{self, CheckedRoomsRule, RoomsRuleUpdate, ServicesPortUpdate};
use crate::svc_upgrade::BackendBusy;

#[derive(Clone, Debug)]
pub struct PreparedApply {
    pub plan: ConfigApplyPlan,
    pub merged_services: ServicesPortUpdate,
    pub merged_project: Option<ProjectForm>,
    pub checked_rooms: Option<CheckedRoomsRule>,
    pub history_archive_enabled: Option<bool>,
    pub services_or_listen_or_rs_changed: bool,
    pub project_changed: bool,
    pub ports_changed: bool,
    pub effective_ports: [u16; 4],
}

#[derive(Clone, Copy, Debug)]
struct ImpactSpec {
    key: &'static str,
    label: &'static str,
    group: &'static str,
    services: &'static [SvcName],
}

const IMPACT_LISTEN_LOOPBACK: ImpactSpec = ImpactSpec {
    key: "listen.loopback_only",
    label: "访问范围（仅本机）",
    group: "general",
    services: &[SvcName::Backend, SvcName::RsServer, SvcName::Frontend],
};
const IMPACT_DB_HOST: ImpactSpec = ImpactSpec {
    key: "database.host",
    label: "数据库 IP",
    group: "database",
    services: &[SvcName::Database, SvcName::Backend, SvcName::RsServer],
};
const IMPACT_DB_PORT: ImpactSpec = ImpactSpec {
    key: "database.port",
    label: "数据库端口",
    group: "database",
    services: &[SvcName::Database, SvcName::Backend, SvcName::RsServer],
};
const IMPACT_DB_USER: ImpactSpec = ImpactSpec {
    key: "database.user",
    label: "数据库用户名",
    group: "database",
    services: &[SvcName::Database, SvcName::Backend, SvcName::RsServer],
};
const IMPACT_DB_PASSWORD: ImpactSpec = ImpactSpec {
    key: "database.password",
    label: "数据库密码",
    group: "database",
    services: &[SvcName::Database, SvcName::Backend, SvcName::RsServer],
};
const IMPACT_BE_PORT: ImpactSpec = ImpactSpec {
    key: "backend.port",
    label: "后端端口",
    group: "backend",
    services: &[SvcName::Backend, SvcName::RsServer, SvcName::Frontend],
};
const IMPACT_RS_PORT: ImpactSpec = ImpactSpec {
    key: "rs_server.port",
    label: "rs-server 端口",
    group: "rs_server",
    services: &[SvcName::RsServer],
};
const IMPACT_RS_PLAT_URL: ImpactSpec = ImpactSpec {
    key: "rs_server.plat_url",
    label: "布置平台地址",
    group: "rs_server",
    services: &[SvcName::RsServer],
};
const IMPACT_RS_PLAT_UKEY: ImpactSpec = ImpactSpec {
    key: "rs_server.plat_ukey",
    label: "平台令牌（plat_ukey）",
    group: "rs_server",
    services: &[SvcName::RsServer],
};
const IMPACT_RS_PUHUA_IP: ImpactSpec = ImpactSpec {
    key: "rs_server.puhua_database_ip",
    label: "布置平台材料库地址",
    group: "rs_server",
    services: &[SvcName::RsServer],
};
const IMPACT_RS_PUHUA_PORT: ImpactSpec = ImpactSpec {
    key: "rs_server.puhua_database_port",
    label: "布置平台材料库端口",
    group: "rs_server",
    services: &[SvcName::RsServer],
};
const IMPACT_RS_PUHUA_USER: ImpactSpec = ImpactSpec {
    key: "rs_server.puhua_database_user",
    label: "布置平台材料库用户名",
    group: "rs_server",
    services: &[SvcName::RsServer],
};
const IMPACT_RS_PUHUA_PASS: ImpactSpec = ImpactSpec {
    key: "rs_server.puhua_database_password",
    label: "布置平台材料库密码",
    group: "rs_server",
    services: &[SvcName::RsServer],
};
const IMPACT_RS_MYSQL_IP: ImpactSpec = ImpactSpec {
    key: "rs_server.mysql_ip",
    label: "MySQL 业务库地址",
    group: "rs_server",
    services: &[SvcName::RsServer],
};
const IMPACT_RS_MYSQL_PORT: ImpactSpec = ImpactSpec {
    key: "rs_server.mysql_port",
    label: "MySQL 业务库端口",
    group: "rs_server",
    services: &[SvcName::RsServer],
};
const IMPACT_RS_MYSQL_USER: ImpactSpec = ImpactSpec {
    key: "rs_server.mysql_user",
    label: "MySQL 业务库用户名",
    group: "rs_server",
    services: &[SvcName::RsServer],
};
const IMPACT_RS_MYSQL_PASS: ImpactSpec = ImpactSpec {
    key: "rs_server.mysql_password",
    label: "MySQL 业务库密码",
    group: "rs_server",
    services: &[SvcName::RsServer],
};
const IMPACT_FE_PORT: ImpactSpec = ImpactSpec {
    key: "frontend.port",
    label: "前端端口",
    group: "frontend",
    services: &[SvcName::RsServer, SvcName::Frontend],
};
const IMPACT_PROJECT_ROOT: ImpactSpec = ImpactSpec {
    key: "project.e3d_root",
    label: "E3D 根目录",
    group: "backend",
    services: &[SvcName::Backend, SvcName::RsServer],
};
const IMPACT_PROJECT_NAME: ImpactSpec = ImpactSpec {
    key: "project.name",
    label: "工程名称",
    group: "backend",
    services: &[SvcName::Backend, SvcName::RsServer],
};
const IMPACT_PROJECT_DIR: ImpactSpec = ImpactSpec {
    key: "project.dir",
    label: "工程子目录",
    group: "backend",
    services: &[SvcName::Backend, SvcName::RsServer],
};
const IMPACT_PROJECT_CODE: ImpactSpec = ImpactSpec {
    key: "project.code",
    label: "工程代号",
    group: "backend",
    services: &[SvcName::Backend, SvcName::RsServer],
};
const IMPACT_PROJECT_VERSION: ImpactSpec = ImpactSpec {
    key: "project.e3d_version",
    label: "E3D 版本",
    group: "backend",
    services: &[SvcName::Backend, SvcName::RsServer],
};
const IMPACT_PROJECT_MDB: ImpactSpec = ImpactSpec {
    key: "project.mdb",
    label: "MDB 名称",
    group: "backend",
    services: &[SvcName::Backend, SvcName::RsServer],
};

fn current_port(current: &ConfigSummary, svc: SvcName) -> u16 {
    let default_port = SvcName::ALL
        .iter()
        .zip(stackcfg::DEFAULT_PORTS)
        .find_map(|(s, p)| (*s == svc).then_some(p))
        .unwrap_or(8009);
    current
        .services
        .iter()
        .find(|s| s.name == svc)
        .map(|s| s.port)
        .filter(|&p| p > 0)
        .unwrap_or(default_port)
}

fn norm_path_slash(raw: &str) -> String {
    crate::fsx::normalize_path(raw.trim()).replace('\\', "/")
}

fn norm_words(words: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for w in words.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if !out.iter().any(|x| x == w) {
            out.push(w.to_string());
        }
    }
    out
}

fn record_change(changes: &mut Vec<ConfigFieldChange>, affected: &mut BTreeSet<SvcName>, spec: ImpactSpec) {
    changes.push(ConfigFieldChange {
        key: spec.key.to_string(),
        label: spec.label.to_string(),
        group: spec.group.to_string(),
    });
    for &svc in spec.services {
        affected.insert(svc);
    }
}

fn titles_joined(services: &[SvcName]) -> String {
    services.iter().map(|s| s.title()).collect::<Vec<_>>().join("、")
}

/// 检查端口是否命中 `[guard] protect_ports` 保护名单。
pub fn check_protect_ports(effective_ports: [u16; 4], protect_ports: &[u16]) -> Result<(), String> {
    for (svc, port) in SvcName::ALL.iter().zip(effective_ports) {
        if protect_ports.contains(&port) {
            return Err(format!("{} 端口 {port} 在保护名单 protect_ports 里，不能占用", svc.title()));
        }
    }
    Ok(())
}

/// 根据当前配置摘要、运行态快照和请求补丁计算影响面与重启计划（纯函数）。
pub fn plan_config_apply(
    current: &ConfigSummary,
    stack: Option<&StackState>,
    req: &ConfigApplyRequest,
    agent_port: Option<u16>,
    protect_ports: &[u16],
    has_stack_toml: bool,
) -> Result<PreparedApply, String> {
    let db_port = req.database.unwrap_or_else(|| current_port(current, SvcName::Database));
    let be_port = req.backend.unwrap_or_else(|| current_port(current, SvcName::Backend));
    let rs_port = req.rs_server.unwrap_or_else(|| current_port(current, SvcName::RsServer));
    let fe_port = req.frontend.unwrap_or_else(|| current_port(current, SvcName::Frontend));
    let effective_ports = [db_port, be_port, rs_port, fe_port];

    let loopback_only = req.loopback_only.unwrap_or(current.listen.loopback_only);
    let cur_db_host = if current.database.host.trim().is_empty() {
        "127.0.0.1".to_string()
    } else {
        current.database.host.trim().to_string()
    };
    let next_db_host = match req.database_host.as_deref().map(str::trim) {
        Some("") => "127.0.0.1".to_string(),
        Some(v) => v.to_string(),
        None => cur_db_host.clone(),
    };
    let cur_db_user = current.database.user.trim().to_string();
    let next_db_user = req
        .database_user
        .as_deref()
        .map(str::trim)
        .map(str::to_string)
        .unwrap_or_else(|| cur_db_user.clone());

    let cur_plat_url = current.rs_server.plat_url.trim().trim_end_matches('/').to_string();
    let next_plat_url = req
        .rs_plat_url
        .as_deref()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .unwrap_or_else(|| cur_plat_url.clone());

    let cur_puhua_ip = current.rs_server.puhua_database_ip.trim().to_string();
    let next_puhua_ip = req
        .rs_puhua_database_ip
        .as_deref()
        .map(str::trim)
        .map(str::to_string)
        .unwrap_or_else(|| cur_puhua_ip.clone());

    let cur_puhua_port = current.rs_server.puhua_database_port.trim().to_string();
    let next_puhua_port = req
        .rs_puhua_database_port
        .as_deref()
        .map(str::trim)
        .map(str::to_string)
        .unwrap_or_else(|| cur_puhua_port.clone());

    let cur_puhua_user = current.rs_server.puhua_database_user.trim().to_string();
    let next_puhua_user = req
        .rs_puhua_database_user
        .as_deref()
        .map(str::trim)
        .map(str::to_string)
        .unwrap_or_else(|| cur_puhua_user.clone());

    let cur_mysql_ip = current.rs_server.mysql_ip.trim().to_string();
    let next_mysql_ip = req
        .rs_mysql_ip
        .as_deref()
        .map(str::trim)
        .map(str::to_string)
        .unwrap_or_else(|| cur_mysql_ip.clone());

    let cur_mysql_port = current.rs_server.mysql_port.trim().to_string();
    let next_mysql_port = req
        .rs_mysql_port
        .as_deref()
        .map(str::trim)
        .map(str::to_string)
        .unwrap_or_else(|| cur_mysql_port.clone());

    let cur_mysql_user = current.rs_server.mysql_user.trim().to_string();
    let next_mysql_user = req
        .rs_mysql_user
        .as_deref()
        .map(str::trim)
        .map(str::to_string)
        .unwrap_or_else(|| cur_mysql_user.clone());

    let mut merged_services = ServicesPortUpdate {
        resources: req.resources.clone(),
        database: db_port,
        backend: be_port,
        rs_server: rs_port,
        frontend: fe_port,
        loopback_only,
        stack_name: None,
        reset_work: false,
        database_host: req.database_host.clone(),
        database_user: req.database_user.clone(),
        database_password: req.database_password.clone(),
        rs_plat_url: req.rs_plat_url.clone(),
        rs_plat_ukey: req.rs_plat_ukey.clone(),
        rs_puhua_database_ip: req.rs_puhua_database_ip.clone(),
        rs_puhua_database_port: req.rs_puhua_database_port.clone(),
        rs_puhua_database_user: req.rs_puhua_database_user.clone(),
        rs_puhua_database_password: req.rs_puhua_database_password.clone(),
        rs_mysql_ip: req.rs_mysql_ip.clone(),
        rs_mysql_port: req.rs_mysql_port.clone(),
        rs_mysql_user: req.rs_mysql_user.clone(),
        rs_mysql_password: req.rs_mysql_password.clone(),
        ..Default::default()
    };

    stackcfg::check_services_update(&merged_services, agent_port)?;
    check_protect_ports(effective_ports, protect_ports)?;

    let mut changed_fields: Vec<ConfigFieldChange> = Vec::new();
    let mut affected_set: BTreeSet<SvcName> = BTreeSet::new();
    let mut ports_changed = false;
    let mut services_or_listen_or_rs_changed = false;

    if let Some(patch) = &req.resources {
        let defaults = proto::ResourceSettings::default();
        let old = current.resources.as_ref().unwrap_or(&defaults);
        if patch.database_memory_limit_mb.is_some()
            && (!crate::resources::local_host(&next_db_host)
                || current.services.iter().any(|s| s.name == SvcName::Database && !s.enabled)) {
            return Err("只允许为本机托管数据库设置内存上限".into());
        }
        macro_rules! setting {
            ($field:ident, $label:literal, $service:ident) => {
                if patch.$field.is_some() && patch.$field != old.$field {
                    record_change(&mut changed_fields, &mut affected_set, ImpactSpec {
                        key: concat!("resources.", stringify!($field)), label: $label,
                        group: "resources", services: &[SvcName::$service],
                    });
                    services_or_listen_or_rs_changed = true;
                }
            };
        }
        setting!(database_memory_limit_mb, "数据库内存上限", Database);
        setting!(backend_memory_budget_mb, "后端内存预算", Backend);
        setting!(memory_enforce, "自动降载", Backend);
        setting!(model_root_inflight_max, "模型生成并发上限", Backend);
        setting!(geometry_workers, "几何计算并发", Backend);
        setting!(data_batch_workers, "数据入库并发", Backend);
        setting!(model_read_connections, "模型读取连接数", Backend);
    }
    if loopback_only != current.listen.loopback_only {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_LISTEN_LOOPBACK);
        services_or_listen_or_rs_changed = true;
    }
    if next_db_host != cur_db_host {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_DB_HOST);
        services_or_listen_or_rs_changed = true;
    }
    if db_port != current_port(current, SvcName::Database) {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_DB_PORT);
        ports_changed = true;
        services_or_listen_or_rs_changed = true;
    }
    if next_db_user != cur_db_user {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_DB_USER);
        services_or_listen_or_rs_changed = true;
    }
    if req.database_password.as_deref().is_some_and(|p| !p.is_empty()) {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_DB_PASSWORD);
        services_or_listen_or_rs_changed = true;
    }
    if be_port != current_port(current, SvcName::Backend) {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_BE_PORT);
        ports_changed = true;
        services_or_listen_or_rs_changed = true;
    }
    if rs_port != current_port(current, SvcName::RsServer) {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_RS_PORT);
        ports_changed = true;
        services_or_listen_or_rs_changed = true;
    }
    if next_plat_url != cur_plat_url {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_RS_PLAT_URL);
        services_or_listen_or_rs_changed = true;
    }
    if req.rs_plat_ukey.as_deref().is_some_and(|p| !p.is_empty()) {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_RS_PLAT_UKEY);
        services_or_listen_or_rs_changed = true;
    }
    if next_puhua_ip != cur_puhua_ip {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_RS_PUHUA_IP);
        services_or_listen_or_rs_changed = true;
    }
    if next_puhua_port != cur_puhua_port {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_RS_PUHUA_PORT);
        services_or_listen_or_rs_changed = true;
    }
    if next_puhua_user != cur_puhua_user {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_RS_PUHUA_USER);
        services_or_listen_or_rs_changed = true;
    }
    if req.rs_puhua_database_password.as_deref().is_some_and(|p| !p.is_empty()) {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_RS_PUHUA_PASS);
        services_or_listen_or_rs_changed = true;
    }
    if next_mysql_ip != cur_mysql_ip {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_RS_MYSQL_IP);
        services_or_listen_or_rs_changed = true;
    }
    if next_mysql_port != cur_mysql_port {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_RS_MYSQL_PORT);
        services_or_listen_or_rs_changed = true;
    }
    if next_mysql_user != cur_mysql_user {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_RS_MYSQL_USER);
        services_or_listen_or_rs_changed = true;
    }
    if req.rs_mysql_password.as_deref().is_some_and(|p| !p.is_empty()) {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_RS_MYSQL_PASS);
        services_or_listen_or_rs_changed = true;
    }
    if fe_port != current_port(current, SvcName::Frontend) {
        record_change(&mut changed_fields, &mut affected_set, IMPACT_FE_PORT);
        ports_changed = true;
        services_or_listen_or_rs_changed = true;
    }

    let mut project_changed = false;
    let merged_project = if let Some(pp) = req.project.as_ref() {
        let cur_p = current.project.clone().unwrap_or_default();
        let cur_mdb = if cur_p.mdb.trim().is_empty() {
            "ALL".to_string()
        } else {
            cur_p.mdb.trim().to_string()
        };
        let next_mdb = match pp.mdb.as_deref().map(str::trim) {
            Some("") => "ALL".to_string(),
            Some(v) => v.to_string(),
            None => cur_mdb.clone(),
        };
        let next_proj = ProjectForm {
            e3d_root: pp
                .e3d_root
                .as_deref()
                .map(str::trim)
                .unwrap_or(cur_p.e3d_root.trim())
                .to_string(),
            name: pp.name.as_deref().map(str::trim).unwrap_or(cur_p.name.trim()).to_string(),
            dir: pp.dir.as_deref().map(str::trim).unwrap_or(cur_p.dir.trim()).to_string(),
            code: pp.code.as_deref().map(str::trim).unwrap_or(cur_p.code.trim()).to_string(),
            mdb: next_mdb.clone(),
            e3d_version: pp
                .e3d_version
                .as_deref()
                .map(str::trim)
                .unwrap_or(cur_p.e3d_version.trim())
                .to_string(),
        };
        stackcfg::check_project(&next_proj)?;
        if norm_path_slash(&next_proj.e3d_root) != norm_path_slash(&cur_p.e3d_root) {
            record_change(&mut changed_fields, &mut affected_set, IMPACT_PROJECT_ROOT);
            project_changed = true;
        }
        if next_proj.name != cur_p.name.trim() {
            record_change(&mut changed_fields, &mut affected_set, IMPACT_PROJECT_NAME);
            project_changed = true;
        }
        if next_proj.dir != cur_p.dir.trim() {
            record_change(&mut changed_fields, &mut affected_set, IMPACT_PROJECT_DIR);
            project_changed = true;
        }
        if next_proj.code != cur_p.code.trim() {
            record_change(&mut changed_fields, &mut affected_set, IMPACT_PROJECT_CODE);
            project_changed = true;
        }
        if next_proj.e3d_version != cur_p.e3d_version.trim() {
            record_change(&mut changed_fields, &mut affected_set, IMPACT_PROJECT_VERSION);
            project_changed = true;
        }
        if next_mdb != cur_mdb {
            record_change(&mut changed_fields, &mut affected_set, IMPACT_PROJECT_MDB);
            project_changed = true;
        }
        if project_changed {
            stackcfg::check_new_project(&next_proj)?;
            Some(next_proj)
        } else {
            None
        }
    } else {
        None
    };

    let mut rooms_changed = false;
    let checked_rooms = if let Some(rp) = req.rooms.as_ref() {
        let cur_r = &current.rooms;
        let live_rule = stack.and_then(|s| s.backend.as_ref()).and_then(|b| b.room_rule.as_ref());
        let cur_words = if !cur_r.key_words.is_empty() {
            norm_words(&cur_r.key_words)
        } else {
            live_rule.map(|lr| norm_words(&lr.key_words)).unwrap_or_default()
        };
        let cur_noun = cur_r.room_noun.clone().or_else(|| {
            live_rule
                .map(|lr| lr.room_noun.trim().to_ascii_uppercase())
                .filter(|s| !s.is_empty())
        });
        let cur_depth = cur_r
            .panel_depth
            .or_else(|| live_rule.map(|lr| lr.panel_depth).filter(|&d| (1..=8).contains(&d)));
        let cur_extract = cur_r
            .extract_rule
            .as_deref()
            .or_else(|| live_rule.and_then(|lr| lr.extract_rule.as_deref()))
            .map(str::trim);
        let cur_name_rule = cur_r
            .name_rule
            .as_deref()
            .or_else(|| live_rule.and_then(|lr| lr.name_rule.as_deref()))
            .map(str::trim);

        let enabled_changed = rp.enabled.is_some_and(|v| v != cur_r.enabled);
        let noun_changed = rp.room_noun.as_deref().is_some_and(|n| {
            let trimmed = n.trim().to_ascii_uppercase();
            !trimmed.is_empty() && Some(trimmed.as_str()) != cur_noun.as_deref()
        });
        let depth_changed = rp.panel_depth.is_some_and(|d| Some(d) != cur_depth);
        let extract_changed = rp
            .extract_rule
            .as_deref()
            .is_some_and(|r| cur_extract.unwrap_or("") != r.trim());
        let name_rule_changed = rp
            .name_rule
            .as_deref()
            .is_some_and(|r| cur_name_rule.unwrap_or("") != r.trim());

        let effective_enabled = rp.enabled.unwrap_or(cur_r.enabled);
        let update_for_check = RoomsRuleUpdate {
            enabled: Some(effective_enabled),
            key_words: rp.key_words.clone(),
            room_noun: rp.room_noun.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
            panel_depth: rp.panel_depth,
            extract_rule: if extract_changed { rp.extract_rule.clone() } else { None },
            name_rule: if name_rule_changed { rp.name_rule.clone() } else { None },
        };
        let checked = stackcfg::check_rooms_rule_update(&update_for_check)?;
        let words_changed = checked
            .key_words
            .as_deref()
            .is_some_and(|w| norm_words(w) != cur_words);

        if enabled_changed {
            changed_fields.push(ConfigFieldChange {
                key: "rooms.enabled".into(),
                label: "房间开关".into(),
                group: "backend".into(),
            });
            rooms_changed = true;
            merged_services.room_enabled = rp.enabled;
        }
        if words_changed {
            changed_fields.push(ConfigFieldChange {
                key: "rooms.key_words".into(),
                label: "房间名称关键字".into(),
                group: "backend".into(),
            });
            rooms_changed = true;
            merged_services.room_key_words = checked.key_words.clone();
        }
        if noun_changed {
            changed_fields.push(ConfigFieldChange {
                key: "rooms.room_noun".into(),
                label: "房间节点类型".into(),
                group: "backend".into(),
            });
            rooms_changed = true;
            merged_services.room_noun = checked.room_noun.clone();
        }
        if depth_changed {
            changed_fields.push(ConfigFieldChange {
                key: "rooms.panel_depth".into(),
                label: "房间面板搜索层数".into(),
                group: "backend".into(),
            });
            rooms_changed = true;
            merged_services.room_panel_depth = checked.panel_depth;
        }
        if extract_changed {
            changed_fields.push(ConfigFieldChange {
                key: "rooms.extract_rule".into(),
                label: "房间号提取正则".into(),
                group: "backend".into(),
            });
            rooms_changed = true;
            merged_services.room_extract_rule = checked.extract_rule.clone();
        }
        if name_rule_changed {
            changed_fields.push(ConfigFieldChange {
                key: "rooms.name_rule".into(),
                label: "房间号命名正则".into(),
                group: "backend".into(),
            });
            rooms_changed = true;
            merged_services.room_name_rule = checked.name_rule.clone();
        }

        if rooms_changed {
            Some(CheckedRoomsRule {
                enabled: enabled_changed.then_some(effective_enabled),
                key_words: if words_changed { checked.key_words } else { None },
                room_noun: if noun_changed { checked.room_noun } else { None },
                panel_depth: if depth_changed { checked.panel_depth } else { None },
                extract_rule: if extract_changed { checked.extract_rule } else { None },
                name_rule: if name_rule_changed { checked.name_rule } else { None },
            })
        } else {
            None
        }
    } else {
        None
    };

    let history_archive_enabled = req.history_archive_enabled
        .filter(|&on| on != current.history_archive_enabled.unwrap_or(false));
    if let Some(on) = history_archive_enabled {
        if req.force {
            return Err("切换历史归档不允许强制停止后端".into());
        }
        if !has_stack_toml || current.history_archive_enabled.is_none() {
            return Err("请先完成站点配置，再切换历史归档".into());
        }
        if !changed_fields.is_empty() {
            return Err("请单独应用历史归档设置".into());
        }
        record_change(&mut changed_fields, &mut affected_set, ImpactSpec {
            key: "history_archive_enabled", label: if on { "启用历史归档" } else { "停用历史归档" },
            group: "backend", services: &[SvcName::Backend],
        });
    }
    if !has_stack_toml && !changed_fields.is_empty() {
        services_or_listen_or_rs_changed = true;
    }

    let is_running = |svc: SvcName| {
        stack.is_some_and(|s| {
            s.service(svc)
                .is_some_and(|st| st.pid != 0 || (svc != SvcName::Database && st.state == proto::SvcState::Ok))
        })
    };
    let affected_services: Vec<SvcName> = SvcName::ALL
        .into_iter()
        .filter(|s| affected_set.contains(s))
        .collect();

    let mut restart_set: BTreeSet<SvcName> = affected_services
        .iter()
        .copied()
        .filter(|&s| is_running(s))
        .collect();

    // 强制保留拓扑依赖耦合：重启底层服务时必须联动重启运行中的下游依赖服务。
    if restart_set.contains(&SvcName::Database) {
        if is_running(SvcName::Backend) {
            restart_set.insert(SvcName::Backend);
        }
        if is_running(SvcName::RsServer) {
            restart_set.insert(SvcName::RsServer);
        }
    }
    if restart_set.contains(&SvcName::Backend) && is_running(SvcName::RsServer) {
        restart_set.insert(SvcName::RsServer);
    }

    let restart_services: Vec<SvcName> = SvcName::ALL
        .into_iter()
        .filter(|s| restart_set.contains(s))
        .collect();
    let unaffected_running: Vec<SvcName> = SvcName::ALL
        .into_iter()
        .filter(|s| is_running(*s) && !restart_set.contains(s))
        .collect();

    let rooms_hot_update = rooms_changed && !restart_set.contains(&SvcName::Backend) && stack.is_some_and(|s| s.backend_ok());
    let needs_confirm = !restart_services.is_empty() || project_changed || history_archive_enabled.is_some();

    let summary = if changed_fields.is_empty() {
        "设置没有变化，无需保存或重启".to_string()
    } else if restart_services.is_empty() {
        if rooms_hot_update {
            format!("变更 {} 项设置；房间规则将热推送到后端，无需重启任何服务", changed_fields.len())
        } else if unaffected_running.is_empty() {
            format!("变更 {} 项设置；当前无受影响服务在运行，直接保存配置", changed_fields.len())
        } else {
            format!(
                "变更 {} 项设置；受影响服务当前未运行，直接保存配置，{}保持运行",
                changed_fields.len(),
                titles_joined(&unaffected_running)
            )
        }
    } else if unaffected_running.is_empty() {
        format!(
            "变更 {} 项设置；将重启受影响服务：{}",
            changed_fields.len(),
            titles_joined(&restart_services)
        )
    } else {
        format!(
            "变更 {} 项设置；仅重启受影响服务：{}；保持运行不中断：{}",
            changed_fields.len(),
            titles_joined(&restart_services),
            titles_joined(&unaffected_running)
        )
    };

    Ok(PreparedApply {
        plan: ConfigApplyPlan {
            changed_fields,
            affected_services,
            restart_services,
            unaffected_running,
            rooms_hot_update,
            needs_confirm,
            summary,
        },
        merged_services,
        merged_project,
        checked_rooms,
        history_archive_enabled,
        services_or_listen_or_rs_changed,
        project_changed,
        ports_changed,
        effective_ports,
    })
}

pub fn apply_mode_for_plan(plan: &ConfigApplyPlan) -> ConfigApplyMode {
    if plan.changed_fields.is_empty() {
        ConfigApplyMode::NoChange
    } else if !plan.restart_services.is_empty() {
        ConfigApplyMode::SelectiveRestart
    } else if plan.rooms_hot_update {
        ConfigApplyMode::Hot
    } else {
        ConfigApplyMode::SavedStopped
    }
}

pub fn dry_run_response(agent_version: &str, plan: ConfigApplyPlan) -> ConfigApplyResponse {
    let mode = apply_mode_for_plan(&plan);
    let message = plan.summary.clone();
    ConfigApplyResponse {
        schema: proto::SCHEMA,
        agent_version: agent_version.to_string(),
        ok: true,
        mode,
        dry_run: true,
        plan,
        rooms_applied_live: false,
        job_id: None,
        job: None,
        message,
    }
}

fn work_dboption_path(root: &Path, table: Option<&toml::Table>, sec: &str, default_rel: &str) -> PathBuf {
    table
        .and_then(|t| t.get(sec))
        .and_then(|v| v.as_table())
        .map(|s| stackcfg::text(s.get("work_dir")))
        .filter(|s| !s.trim().is_empty())
        .map(|s| stackcfg::resolve_cfg_path(root, s.trim()).join("DbOption.toml"))
        .unwrap_or_else(|| root.join(default_rel))
}

struct FileSnapshot {
    path: PathBuf,
    bytes: Option<Vec<u8>>,
}

impl FileSnapshot {
    fn capture(path: PathBuf) -> Result<Self, String> {
        match std::fs::read(&path) {
            Ok(data) => Ok(Self { path, bytes: Some(data) }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self { path, bytes: None }),
            Err(e) => Err(format!("读取配置文件快照失败（{}）：{e}", path.display())),
        }
    }

    fn restore(&self) {
        match &self.bytes {
            Some(data) => {
                let _ = std::fs::write(&self.path, data);
            }
            None => {
                if self.path.exists() {
                    let _ = std::fs::remove_file(&self.path);
                }
            }
        }
    }
}

/// 写入 `stack.toml` 与同步 `work/*/DbOption.toml`，失败时回滚到写前快照。
pub fn apply_config_files(
    root: &Path,
    toml_path: &Path,
    prepared: &PreparedApply,
    agent_port: Option<u16>,
) -> Result<(), String> {
    if prepared.plan.changed_fields.is_empty() {
        return Ok(());
    }
    let parsed_before = stackcfg::read_toml_file(toml_path);
    let def_parsed = stackcfg::read_toml_file(&toml_path.with_file_name("stack.default.toml"));
    let ref_tbl = parsed_before.as_ref().or(def_parsed.as_ref());
    let be_dbopt = work_dboption_path(root, ref_tbl, "backend", "work/backend/DbOption.toml");
    let rs_dbopt = work_dboption_path(root, ref_tbl, "rs_server", "work/rs-server/DbOption.toml");

    let snaps = [
        FileSnapshot::capture(toml_path.to_path_buf())?,
        FileSnapshot::capture(be_dbopt)?,
        FileSnapshot::capture(rs_dbopt)?,
    ];

    let write_res = (|| -> Result<(), String> {
        if !toml_path.is_file() {
            let def_path = toml_path.with_file_name("stack.default.toml");
            if def_path.is_file() {
                std::fs::copy(&def_path, toml_path)
                    .map_err(|e| format!("从 stack.default.toml 初始化 stack.toml 失败: {e}"))?;
            }
        }
        if let Some(on) = prepared.history_archive_enabled {
            stackcfg::update_archive_toml(root, toml_path, on)?;
        }
        if prepared.services_or_listen_or_rs_changed {
            stackcfg::update_services_toml_with_agent_port(toml_path, &prepared.merged_services, agent_port)?;
        } else if let Some(ref rooms) = prepared.checked_rooms {
            stackcfg::update_rooms_toml(toml_path, rooms)?;
        }
        if let Some(ref proj) = prepared.merged_project {
            stackcfg::write_project(toml_path, proj)?;
            stackcfg::sync_work_dboptions(root, toml_path)?;
        }
        Ok(())
    })();

    if write_res.is_err() {
        for snap in &snaps {
            snap.restore();
        }
    }
    write_res
}

pub(crate) fn archive_status(port: u16) -> anyhow::Result<serde_json::Value> {
    let (code, body) = tokio::runtime::Handle::try_current()?.block_on(crate::server::send_backend_json(
        "GET", port, "/api/v1/history-archive/status", "", std::time::Duration::from_secs(10),
    )).map_err(|_| anyhow::anyhow!("读取历史归档状态失败"))?;
    anyhow::ensure!(code == 200, "当前后端不支持归档状态检查");
    let status: serde_json::Value = serde_json::from_str(&body).map_err(|_| anyhow::anyhow!("无法识别历史归档状态"))?;
    anyhow::ensure!(status["enabled"].is_boolean() && status["offline"] == false, "无法识别站点的在线归档状态");
    Ok(status)
}

pub(crate) fn check_archive_idle(status: &serde_json::Value) -> anyhow::Result<()> {
    let jobs = status["jobs"].as_array().ok_or_else(|| anyhow::anyhow!("无法核对历史归档任务"))?;
    anyhow::ensure!(
        status["maintenance_active"] != true && !jobs.iter().any(|j| {
            !matches!(j["state"].as_str(), Some("paused" | "failed" | "cancelled" | "succeeded"))
        }),
        "历史归档仍在运行，请暂停采集或等待维护完成后再应用设置"
    );
    Ok(())
}

/// 执行「先停受影响运行服务 → 写入配置 → 拉起刚才停掉的服务」的选择性重启流程。
pub fn execute_selective_restart(
    root: &Path,
    toml_path: &Path,
    prepared: &PreparedApply,
    agent_port: Option<u16>,
    force: bool,
    mut on_log: impl FnMut(&str),
    mut on_progress: impl FnMut(u32, u32, &str),
) -> anyhow::Result<()> {
    let script = crate::stack_cli::script_of(root);
    if !script.is_file() {
        anyhow::bail!("包里没有 {}（{}）", crate::stack_cli::ENTRY_SCRIPT, script.display());
    }
    if !toml_path.is_file() {
        anyhow::bail!("找不到配置文件（{}）", toml_path.display());
    }

    let start_order = &prepared.plan.restart_services;
    let stop_order: Vec<SvcName> = start_order.iter().copied().rev().collect();
    let total = (stop_order.len() + 1 + start_order.len()) as u32;
    let mut done: u32 = 0;

    let archive_snapshot = if prepared.history_archive_enabled.is_some() {
        anyhow::ensure!(!force, "切换历史归档不能强制停止后端");
        check_archive_idle(&archive_status(prepared.effective_ports[1])?)?;
        Some(FileSnapshot::capture(toml_path.to_path_buf()).map_err(anyhow::Error::msg)?)
    } else {
        None
    };

    if start_order.contains(&SvcName::Backend) && !force {
        on_log("[热更新] 要重启后端：先检查后端是否正在忙...");
        let busy = check_backend_idle(root, toml_path)?;
        if !busy.known {
            let message = "后端接口没应答，判断不了是否在写东西，一个服务都没停（请确认强制重启后再试）".to_string();
            on_log(&format!("[热更新] ✗ {message}"));
            return Err(BackendBusy { reasons: Vec::new(), message }.into());
        }
        if !busy.reasons.is_empty() {
            let message = format!(
                "后端正在忙，一个服务都没停：{}。等它忙完再试，或使用强制停止",
                busy.reasons.join("；")
            );
            on_log(&format!("[热更新] ✗ {message}"));
            return Err(BackendBusy { reasons: busy.reasons, message }.into());
        }
    }

    let mut stopped: Vec<SvcName> = Vec::new();
    for &svc in &stop_order {
        on_progress(done, total, &format!("停止{}", svc.title()));
        on_log(&format!("[热更新] 停止受影响服务：{}...", svc.title()));
        match stop_single_service(root, toml_path, svc, force, &mut on_log) {
            Ok(was_running) => {
                if was_running {
                    stopped.push(svc);
                }
                done += 1;
            }
            Err(e) => {
                for &prev in stopped.iter().rev() {
                    on_log(&format!("[热更新] 停止失败，正在恢复启动 {}...", prev.title()));
                    let _ = start_single_service(root, toml_path, prev, &mut on_log);
                }
                return Err(e);
            }
        }
    }

    on_progress(done, total, "写入配置");
    on_log("[热更新] 写入 stack.toml 并同步底层配置...");
    if let Err(msg) = apply_config_files(root, toml_path, prepared, agent_port) {
        on_log(&format!("[热更新] ✗ 写入配置失败，正在恢复已停止的服务：{msg}"));
        for &prev in stopped.iter().rev() {
            let _ = start_single_service(root, toml_path, prev, &mut on_log);
        }
        anyhow::bail!("{msg}");
    }
    done += 1;

    for (index, &svc) in start_order.iter().enumerate() {
        on_progress(done, total, &format!("启动{}", svc.title()));
        on_log(&format!("[热更新] 启动受影响服务：{}...", svc.title()));
        let result = start_single_service(root, toml_path, svc, &mut on_log).and_then(|()| {
            if svc == SvcName::Backend && let Some(on) = prepared.history_archive_enabled {
                let actual = archive_status(prepared.effective_ports[1])?;
                anyhow::ensure!(
                    actual["enabled"] == on && actual["startup_error"].is_null()
                        && (actual["configured"].is_null() || actual["configured"] == on),
                    "历史归档实际状态与配置不符"
                );
            }
            Ok(())
        });
        if let Err(e) = result {
            if let Some(snap) = &archive_snapshot {
                on_log("[热更新] 归档设置应用失败，正在恢复站点配置及原运行服务");
                for &started in start_order[..=index].iter().rev() {
                    stop_single_service(root, toml_path, started, false, &mut on_log)?;
                }
                snap.restore();
                anyhow::ensure!(std::fs::read(toml_path).ok() == snap.bytes, "无法恢复站点配置，请核对站点");
                for &prev in stopped.iter().rev() {
                    start_single_service(root, toml_path, prev, &mut on_log)?;
                }
            }
            return Err(e);
        }
        done += 1;
    }

    on_progress(total, total, "完成");
    on_log(&format!(
        "[热更新] ✓ 配置已生效，仅重启：{}",
        titles_joined(start_order)
    ));
    Ok(())
}

#[cfg(windows)]
fn check_backend_idle(root: &Path, toml_path: &Path) -> anyhow::Result<crate::stack_cli::BusyCheck> {
    let script = crate::svc_upgrade::ps_quote(&root.join("stack.ps1"));
    let cfg = crate::svc_upgrade::ps_quote(toml_path);
    let body = format!(
        r#"$ErrorActionPreference = 'Stop'
. '{script}' __lib
try {{ [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding -ArgumentList $false }} catch {{ }}
try {{
    $cfg = Get-StackConfig '{cfg}'
    $state = Read-StackState $cfg
    [void](Invoke-Adopt $cfg $state $false @('backend') $true)
    if (-not $state.ContainsKey('backend') -or -not (Test-RecordedProcess $cfg 'backend' $state['backend']).Ours) {{
        Write-Output 'BACKEND_BUSY=not_running'
        exit 0
    }}
    $busy = Get-BackendBusy $cfg
    if (-not $busy.Known) {{
        Write-Output 'BACKEND_BUSY=unknown'
        exit 0
    }}
    foreach ($reason in $busy.Reasons) {{ Write-Output ('BACKEND_BUSY_REASON=' + $reason) }}
    if ($busy.Busy) {{ Write-Output 'BACKEND_BUSY=busy' }} else {{ Write-Output 'BACKEND_BUSY=idle' }}
    exit 0
}} catch {{
    Write-Output "✗ $($_.Exception.Message)"
    exit 1
}}"#
    );
    let (code, lines) = crate::svc_upgrade::run_powershell_encoded(root, &body)?;
    if code != 0 {
        let reason = lines.last().cloned().unwrap_or_else(|| format!("退出码 {code}"));
        anyhow::bail!("检查后端忙态失败：{reason}");
    }
    let mut out = crate::stack_cli::BusyCheck::default();
    let mut answer = None;
    for l in &lines {
        if let Some(r) = l.strip_prefix("BACKEND_BUSY_REASON=") {
            out.reasons.push(r.to_string());
        } else if let Some(a) = l.strip_prefix("BACKEND_BUSY=") {
            answer = Some(a.to_string());
        }
    }
    match answer.as_deref() {
        Some("busy") => out.known = true,
        Some("idle") | Some("not_running") => out = crate::stack_cli::BusyCheck { known: true, ..Default::default() },
        Some("unknown") => out = crate::stack_cli::BusyCheck::default(),
        _ => anyhow::bail!("检查后端忙态未得到应答：{}", lines.last().map(String::as_str).unwrap_or("无输出")),
    }
    Ok(out)
}

#[cfg(not(windows))]
fn check_backend_idle(root: &Path, _toml_path: &Path) -> anyhow::Result<crate::stack_cli::BusyCheck> {
    crate::svc_upgrade::query_backend_busy(root)
}

#[cfg(windows)]
fn stop_single_service(
    root: &Path,
    toml_path: &Path,
    svc: SvcName,
    force: bool,
    on_log: &mut impl FnMut(&str),
) -> anyhow::Result<bool> {
    let script = crate::svc_upgrade::ps_quote(&root.join("stack.ps1"));
    let cfg = crate::svc_upgrade::ps_quote(toml_path);
    let name = svc.as_str();
    let force_ps = if force { "$true" } else { "$false" };
    let body = format!(
        r#"$ErrorActionPreference = 'Stop'
. '{script}' __lib
try {{
    $cfg = Get-StackConfig '{cfg}'
    foreach ($dir in $cfg.Root, $cfg.RunDir, $cfg.LogsDir) {{ New-Dir $dir }}
    Enter-StackLock $cfg
    $state = Read-StackState $cfg
    $name = '{name}'
    $forceBusy = {force_ps}
    if ($name -eq 'database' -and -not (Test-IsManagedDatabase $cfg)) {{
        Say "  数据库位于远端 $($cfg.Database.Host):$($cfg.Database.Port)，不在本机停止" 'Yellow'
        Write-Output "WAS_RUNNING=0"
        exit 0
    }}
    [void](Invoke-Adopt $cfg $state $true @($name))
    if (-not $state.ContainsKey($name)) {{
        Write-Output "WAS_RUNNING=0"
        exit 0
    }}
    if ($name -eq 'backend' -and (Test-RecordedProcess $cfg 'backend' $state['backend']).Ours) {{
        $busy = Get-BackendBusy $cfg
        if (-not $busy.Known) {{
            if ($forceBusy) {{ Say "  注意：后端接口没应答，按 Force 强停" 'Yellow' }}
            else {{ Stop-Stack "后端接口没应答，判断不了是否在写东西（请使用强制停止再试）" 6 }}
        }} elseif ($busy.Busy) {{
            if ($forceBusy) {{ Say "  注意：后端正在忙，按 Force 强停" 'Yellow' }}
            else {{
                foreach ($r in $busy.Reasons) {{ Write-Output ('BUSY_REASON=' + $r) }}
                Stop-Stack ("后端正在忙：" + ($busy.Reasons -join '；')) 6
            }}
        }}
    }}
    Write-Output "WAS_RUNNING=1"
    $record = $state[$name]
    if ($cfg.Guard.ProtectPorts.Count -gt 0) {{ [void](Get-ListenTable -Fresh) }}
    $check = Test-RecordedProcess $cfg $name $record
    if ($check.Unreadable) {{ Stop-Stack ("读不到进程路径：" + $check.Why) 4 }}
    if ($check.Ours) {{
        $kids = @()
        foreach ($kid in (Get-ChildProcs $record.pid $record.startTicks)) {{ $kids += @{{ pid = [int]$kid.ProcessId; ticks = (Get-ProcTicks $kid); name = $kid.Name }} }}
        $graceful = Request-GracefulStop $cfg $name $record $check.Proc
        if (-not $graceful.Exited) {{
            if (-not (Stop-VerifiedProcess $record.pid $record.startTicks)) {{ Stop-Stack "进程未能停止" 4 }}
        }}
        if ($cfg.Guard.ProtectPorts.Count -gt 0 -and ($kids.Count -gt 0 -or $record.wrapperPid -gt 0)) {{ [void](Get-ListenTable -Fresh) }}
        foreach ($kid in $kids) {{
            if ($kid.name -ieq 'conhost.exe') {{ continue }}
            Start-Sleep -Milliseconds 200
            $p = Get-ProcInfo $kid.pid
            if ($null -eq $p -or -not (Test-SameStart $kid.ticks $p)) {{ continue }}
            $guarded = Get-ProtectedPortOf $cfg $kid.pid -MaxAgeMs 6000
            if ($guarded -gt 0) {{
                Say "    没有动子进程 $($kid.pid)（$($kid.name)）：它占着受保护的端口 $guarded" 'Yellow'
                continue
            }}
            [void](Stop-VerifiedProcess $kid.pid $kid.ticks)
        }}
        if ($record.wrapperPid -gt 0) {{
            Start-Sleep -Milliseconds 200
            $w = Get-ProcInfo $record.wrapperPid
            if ($null -ne $w -and $w.Name -ieq 'cmd.exe' -and (Get-ProtectedPortOf $cfg $record.wrapperPid -MaxAgeMs 6000) -eq 0) {{ [void](Stop-VerifiedProcess $record.wrapperPid $record.wrapperTicks) }}
        }}
    }}
    $state.Remove($name)
    Save-StackState $cfg $state
    exit 0
}} catch {{
    $code = 1
    $ex = $_.Exception
    if ($null -ne $ex -and $null -ne $ex.Data -and $ex.Data.Contains('StackExitCode')) {{ $code = [int]$ex.Data['StackExitCode'] }}
    Write-Output "✗ $($ex.Message)"
    exit $code
}}"#
    );
    let (code, lines) = crate::svc_upgrade::run_powershell_encoded(root, &body)?;
    let mut was_running = false;
    let mut busy_reasons = Vec::new();
    for l in &lines {
        if l.trim() == "WAS_RUNNING=1" {
            was_running = true;
        } else if let Some(r) = l.strip_prefix("BUSY_REASON=") {
            busy_reasons.push(r.to_string());
        } else if l.trim() != "WAS_RUNNING=0" {
            on_log(l);
        }
    }
    if code == 6 {
        let message = lines.last().cloned().unwrap_or_else(|| "后端正在忙".into());
        return Err(BackendBusy { reasons: busy_reasons, message }.into());
    }
    if code != 0 {
        let reason = lines.last().cloned().unwrap_or_else(|| format!("退出码 {code}"));
        anyhow::bail!("停止 {} 失败：{reason}", svc.title());
    }
    Ok(was_running)
}

#[cfg_attr(windows, allow(dead_code))]
fn parse_linux_busy_reasons(lines: &[String]) -> Vec<String> {
    let mut reasons = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        if let Some(r) = trimmed.strip_prefix("· ") {
            let item = r.trim();
            if !item.is_empty() {
                reasons.push(item.to_string());
            }
        } else {
            let normalized = trimmed.trim_start_matches('✗').trim();
            if let Some(rest) = normalized.strip_prefix("后端正在忙：") {
                let body = rest.split('。').next().unwrap_or(rest);
                for part in body.split('；') {
                    let item = part.trim();
                    if !item.is_empty() {
                        reasons.push(item.to_string());
                    }
                }
            }
        }
    }
    reasons
}

#[cfg(not(windows))]
fn stop_single_service(
    root: &Path,
    _toml_path: &Path,
    svc: SvcName,
    force: bool,
    on_log: &mut impl FnMut(&str),
) -> anyhow::Result<bool> {
    let status_run = crate::stack_cli::run(root, &["status", "-Json"], |_| {})?;
    let raw_json = status_run.lines.join("\n");
    let was_running = serde_json::from_str::<serde_json::Value>(&raw_json)
        .ok()
        .and_then(|v| {
            v.get("services")?
                .as_array()?
                .iter()
                .find(|s| s.get("name").and_then(|n| n.as_str()) == Some(svc.as_str()))
                .and_then(|s| s.get("state").and_then(|st| st.as_str()))
                .map(|st| st != "stopped")
        })
        .unwrap_or(false);
    if !was_running {
        return Ok(false);
    }
    let args: Vec<&str> = if force {
        vec!["stop", svc.as_str(), "-Force"]
    } else {
        vec!["stop", svc.as_str()]
    };
    let run = crate::stack_cli::run(root, &args, &mut *on_log)?;
    if run.code == 0 {
        return Ok(true);
    }
    if run.code == 6 {
        let reasons = parse_linux_busy_reasons(&run.lines);
        return Err(BackendBusy { reasons, message: run.reason() }.into());
    }
    anyhow::bail!("停止 {} 失败：{}", svc.title(), run.reason());
}

#[cfg(windows)]
fn start_single_service(
    root: &Path,
    toml_path: &Path,
    svc: SvcName,
    on_log: &mut impl FnMut(&str),
) -> anyhow::Result<()> {
    let script = crate::svc_upgrade::ps_quote(&root.join("stack.ps1"));
    let cfg = crate::svc_upgrade::ps_quote(toml_path);
    let name = svc.as_str();
    let body = format!(
        r#"$ErrorActionPreference = 'Stop'
. '{script}' __lib
try {{
    $cfg = Get-StackConfig '{cfg}'
    foreach ($dir in $cfg.Root, $cfg.RunDir, $cfg.LogsDir) {{ New-Dir $dir }}
    Enter-StackLock $cfg
    $state = Read-StackState $cfg
    $name = '{name}'
    $title = Get-ServiceTitle $name
    if ($name -eq 'database' -and -not (Test-IsManagedDatabase $cfg)) {{
        $dbHealth = Test-ServiceHealth $cfg 'database'
        if ($dbHealth.Ok) {{ Say "  ✓ 远端数据库 $($cfg.Database.Host):$($cfg.Database.Port) 已连通（$($dbHealth.Version)）" 'Green' }}
        else {{ Stop-Stack "远端数据库 $($cfg.Database.Host):$($cfg.Database.Port) 不可达：$($dbHealth.Reason)" 4 }}
        exit 0
    }}
    [void](Invoke-Adopt $cfg $state $true @($name))
    $info = Get-ServiceState $cfg $state $name
    if ($info.State -eq 'ok') {{
        Say "  $title 已经在跑（进程 $($info.Pid)）" 'Green'
        exit 0
    }}
    if ($state.ContainsKey($name)) {{ $state.Remove($name); Save-StackState $cfg $state }}
    $port = Get-ServicePort $cfg $name
    $owners = Get-PortOwners $port -Fresh
    if ($owners.Count -gt 0) {{
        Stop-Stack "端口 $port 已被进程 $($owners[0]) 占用，无法启动 $title" 4
    }}
    if ($name -eq 'database') {{
        Initialize-BackendFiles $cfg
        New-Dir $cfg.Database.DataDir
    }} elseif ($name -eq 'backend') {{
        Initialize-BackendFiles $cfg
        if (Test-IsManagedDatabase $cfg) {{
            if ((Get-ServiceState $cfg $state 'database').State -ne 'ok') {{ Stop-Stack "数据库未正常运行，无法启动后端" 4 }}
        }} else {{
            $dbHealth = Test-ServiceHealth $cfg 'database'
            if (-not $dbHealth.Ok) {{ Stop-Stack "远端数据库（$($cfg.Database.Host):$($cfg.Database.Port)）不可达，无法启动后端" 4 }}
        }}
    }} elseif ($name -eq 'rs_server') {{
        if ((Get-ServiceState $cfg $state 'backend').State -ne 'ok') {{ Stop-Stack "后端未正常运行，无法启动 rs-server" 4 }}
        if ($cfg.RsServer.WaitStorageVersion) {{
            $sv = Wait-StorageVersion $cfg $state
            if ($sv.Kind -ne 'ok') {{
                Stop-Stack ("后端的库版本还没对上（$($sv.Text)），暂不启动 rs-server") 4
            }}
            Say "  后端的库版本一致（$($sv.Text)），可以起"
        }}
        Initialize-RsServerFiles $cfg
    }} elseif ($name -eq 'frontend') {{
        Initialize-FrontendFiles $cfg
    }}
    Start-StackService $cfg $state $name 1 1
    if ($name -eq 'frontend' -and $cfg.Frontend.Kind -eq 'nginx' -and (Get-ServiceState $cfg $state 'backend').State -ne 'ok') {{
        $deadline = (Get-Date).AddSeconds((Get-ServiceTimeout $cfg 'frontend'))
        $ready = $false
        while ((Get-Date) -lt $deadline) {{
            $r = Invoke-StackHttp 'GET' ((Get-FrontendUrl $cfg) + '/') '' 3
            if ($r.Ok -and $r.Body -match 'id="app"') {{ $ready = $true; break }}
            Start-Sleep -Milliseconds 500
        }}
        if (-not $ready) {{ Stop-Stack "$title 启动超时" 4 }}
        Say "  ✓ $title 已启动（首页可访问）" 'Green'
    }} else {{
        Wait-ServiceReady $cfg $state $name 1 1
    }}
    if (($name -eq 'rs_server' -or $name -eq 'backend') -and (Get-ServiceState $cfg $state 'backend').State -eq 'ok') {{ Update-PlantUiWebConfig $cfg }}
    exit 0
}} catch {{
    $code = 1
    $ex = $_.Exception
    if ($null -ne $ex -and $null -ne $ex.Data -and $ex.Data.Contains('StackExitCode')) {{ $code = [int]$ex.Data['StackExitCode'] }}
    Write-Output "✗ $($ex.Message)"
    exit $code
}}"#
    );
    let (code, lines) = crate::svc_upgrade::run_powershell_encoded(root, &body)?;
    for l in &lines {
        on_log(l);
    }
    if code != 0 {
        let reason = lines.last().cloned().unwrap_or_else(|| format!("退出码 {code}"));
        anyhow::bail!("启动 {} 失败：{reason}", svc.title());
    }
    Ok(())
}

#[cfg(not(windows))]
fn start_single_service(
    root: &Path,
    _toml_path: &Path,
    svc: SvcName,
    on_log: &mut impl FnMut(&str),
) -> anyhow::Result<()> {
    let run = crate::stack_cli::run(root, &["start", svc.as_str()], &mut *on_log)?;
    if run.code != 0 {
        anyhow::bail!("启动 {} 失败：{}", svc.title(), run.reason());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::ServiceState;
    use proto::{
        BackendConfigInfo, DatabaseConfigSummary, FsConfig, GuardConfig, InitConfig, ListenConfig,
        ProjectInfo, ProjectPatch, ReasonCode, RoomsConfig, RoomsRulePatch, RsServerConfigSummary,
        ServiceConfig, SvcState, Urls,
    };
    use std::time::SystemTime;

    #[test]
    fn archive_activation_is_site_local_and_checked_against_the_manifest() {
        use crate::sites::{Registry, SiteEntry, save_registry};
        let dir = std::env::temp_dir().join(format!("archive-check-{}", std::process::id()));
        let site = dir.join("sites/other");
        let runtime = dir.join("bin/duckdb");
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::create_dir_all(&site).unwrap();
        save_registry(&dir, &Registry {
            sites: vec![SiteEntry { name:"other".into(), dir:"other".into(), ..Default::default() }],
            ..Default::default()
        }).unwrap();
        let config = dir.join("stack.toml");
        let source = "[backend]\nport=8022\n[backend.env]\nAIOS_HISTORY_MIN_FREE_MIB='0'\n";
        std::fs::write(&config, source).unwrap();
        let mut rows = Vec::new();
        for name in ["duckdb.dll", "ducklake.duckdb_extension"] {
            let f = runtime.join(name);
            std::fs::write(&f, name).unwrap();
            rows.push(serde_json::json!({"path":format!("bin/duckdb/{name}"), "bytes":name.len(),
                "sha256":crate::upgrade_store::file_sha256(&f).unwrap()}));
        }
        let manifest = serde_json::json!({"name":"test","version":"1","files":rows});
        std::fs::write(dir.join("release.json"), manifest.to_string()).unwrap();
        let other = site.join("stack.toml");
        std::fs::write(&other, "[backend]\nport=8122\n").unwrap();
        stackcfg::check_archive_enable(&dir, &dir).unwrap();
        assert!(!dir.join("data").exists());
        assert_eq!(std::fs::read_to_string(&config).unwrap(), source);
        stackcfg::update_archive_toml(&dir, &config, true).unwrap();
        let archive = dir.join("data/history-archive");
        let parsed = stackcfg::read_toml_file(&config).unwrap();
        assert_eq!(parsed["backend"]["env"]["AIOS_HISTORY_ARCHIVE_DIR"].as_str(), archive.to_str());
        assert!(stackcfg::read_toml_file(&other).unwrap()["backend"].get("env").is_none());
        stackcfg::update_archive_toml(&dir, &config, false).unwrap();
        std::fs::write(&other, format!("[backend.env]\nAIOS_HISTORY_ARCHIVE_DIR = '{}'\n", archive.display())).unwrap();
        assert!(stackcfg::check_archive_enable(&dir, &dir).unwrap_err().contains("另一个站点"));
        std::fs::write(&other, "[backend]\nport=8122\n").unwrap();
        std::fs::write(runtime.join("duckdb.dll"), "bad").unwrap();
        assert!(stackcfg::check_archive_enable(&dir, &dir).unwrap_err().contains("运行库"));
        std::fs::write(&config, format!("{source}AIOS_STORE_MODE='mem'\n")).unwrap();
        assert!(stackcfg::check_archive_enable(&dir, &dir).unwrap_err().contains("RocksDB"));
        std::fs::write(&config, "[backend.env]\nAIOS_HISTORY_SAVED_DIR='relative-dir'\n").unwrap();
        assert!(stackcfg::check_archive_enable(&dir, &dir).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn archive_unknown_running_and_maintaining_are_not_idle() {
        use serde_json::json;
        for state in ["running", "queued", "unexpected"] {
            assert!(check_archive_idle(&json!({"jobs":[{"state":state}]})).is_err());
        }
        assert!(check_archive_idle(&json!({"maintenance_active":true,"jobs":[]})).is_err());
        assert!(check_archive_idle(&json!({"maintenance_active":false,"jobs":[{"state":"paused"}]})).is_ok());
        assert!(check_archive_idle(&json!({})).is_err());
    }

    #[test]
    fn archive_preview_restart_and_preserve_on_omission() {
        let current = sample_config();
        let running = all_running_stack();
        let req: ConfigApplyRequest = serde_json::from_str(r#"{"history_archive_enabled":true}"#).unwrap();
        let prep = plan_config_apply(&current, Some(&running), &req, None, &[], true).unwrap();
        assert_eq!(prep.plan.restart_services, [SvcName::Backend, SvcName::RsServer]);
        assert_eq!(prep.plan.unaffected_running, [SvcName::Database, SvcName::Frontend]);
        assert!(prep.plan.needs_confirm);
        let forced = ConfigApplyRequest { force: true, ..req.clone() };
        assert!(plan_config_apply(&current, Some(&running), &forced, None, &[], true).is_err());
        let dir = std::env::temp_dir().join(format!("archive-plan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stack.toml");
        let archive = dir.join("旧归档");
        let src = format!("[backend]\nport=8022\n[backend.env]\nAIOS_HISTORY_ARCHIVE_DIR = '{}'\nUNCHANGED = 'keep'\n",archive.display());
        std::fs::write(&path, &src).unwrap();
        let config = || stackcfg::summary(&path, &dir, None, &[], "1");
        let cur = config();
        assert_eq!(serde_json::to_value(&cur).unwrap()["history_archive_enabled"], true);
        assert!(!serde_json::to_string(&cur).unwrap().contains("旧归档"));
        for patch in [ConfigApplyRequest::default(), req] {
            let p = plan_config_apply(&cur, Some(&running), &patch, None, &[], true).unwrap();
            assert!(p.plan.changed_fields.is_empty());
            apply_config_files(&dir, &path, &p, None).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), src);
        }
        let disable: ConfigApplyRequest = serde_json::from_str(r#"{"history_archive_enabled":false}"#).unwrap();
        let p = plan_config_apply(&cur, None, &disable, None, &[], true).unwrap();
        apply_config_files(&dir, &path, &p, None).unwrap();
        let t = stackcfg::read_toml_file(&path).unwrap();
        assert_eq!(t["backend"]["env"]["UNCHANGED"].as_str(), Some("keep"));
        assert!(t["backend"]["env"].get("AIOS_HISTORY_ARCHIVE_DIR").is_none());
        assert_eq!(t["backend"]["env"]["AIOS_HISTORY_SAVED_DIR"].as_str(), archive.to_str());
        assert_eq!(serde_json::to_value(config()).unwrap()["history_archive_enabled"], false);
        stackcfg::update_archive_toml(&dir, &path, true).unwrap();
        let t = stackcfg::read_toml_file(&path).unwrap();
        assert_eq!(t["backend"]["env"]["AIOS_HISTORY_ARCHIVE_DIR"].as_str(), archive.to_str());
        assert!(t["backend"]["env"].get("AIOS_HISTORY_SAVED_DIR").is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resource_preview_only_restarts_changed_services_and_dependents() {
        let mut config = sample_config();
        config.resources = Some(proto::ResourceSettings {database_memory_limit_mb:Some(2048), ..Default::default()});
        let running = all_running_stack();
        let plan = |patch| plan_config_apply(&config, Some(&running), &ConfigApplyRequest {
            resources:Some(patch), ..Default::default()
        }, None, &[], true).unwrap().plan;
        let db = |v| proto::ResourceSettings { database_memory_limit_mb:Some(v), ..Default::default() };
        assert!(plan(db(2048)).changed_fields.is_empty());
        let p = plan(db(1024));
        assert_eq!(p.restart_services, [SvcName::Database, SvcName::Backend, SvcName::RsServer]);
        assert!(p.needs_confirm);
        let p = plan(proto::ResourceSettings {geometry_workers:Some(3), ..Default::default()});
        assert_eq!(p.restart_services, [SvcName::Backend, SvcName::RsServer]);
        assert_eq!(p.unaffected_running, [SvcName::Database, SvcName::Frontend]);
    }

    fn sample_config() -> ConfigSummary {
        ConfigSummary {
            resources: None,
            resource_advice: None,
            schema: 1,
            agent_version: "0.1.0".into(),
            project: Some(ProjectInfo {
                e3d_root: "D:/AVEVA/Projects".into(),
                name: "PLANT-A".into(),
                dir: String::new(),
                code: "9001".into(),
                mdb: "ALL".into(),
                e3d_version: "e3d31".into(),
            }),
            project_defaults: None,
            services: vec![
                ServiceConfig { name: SvcName::Database, enabled: true, port: 8009 },
                ServiceConfig { name: SvcName::Backend, enabled: true, port: 8022 },
                ServiceConfig { name: SvcName::RsServer, enabled: true, port: 9098 },
                ServiceConfig { name: SvcName::Frontend, enabled: true, port: 3100 },
            ],
            listen: ListenConfig { loopback_only: false },
            database: DatabaseConfigSummary { host: "127.0.0.1".into(), user: "root".into(), password_set: true },
            rs_server: RsServerConfigSummary {
                plat_url: "http://10.0.0.10:8080".into(),
                plat_ukey_set: true,
                puhua_database_ip: "10.0.0.10".into(),
                puhua_database_port: "3306".into(),
                puhua_database_user: "ph".into(),
                puhua_database_password_set: true,
                mysql_ip: "10.0.0.11".into(),
                mysql_port: "3306".into(),
                mysql_user: "my".into(),
                mysql_password_set: true,
            },
            guard: GuardConfig::default(),
            init: InitConfig::default(),
            backend_config: BackendConfigInfo { generated: true, drift: Vec::new() },
            fs: FsConfig::default(),
            rooms: RoomsConfig {
                enabled: true,
                key_words: vec!["-RM".into()],
                room_noun: Some("FRMW".into()),
                panel_depth: Some(2),
                extract_rule: None,
                name_rule: Some("^[A-Z]\\d{3}$".into()),
            },
            project_name_locked: false,
            history_archive_enabled: Some(false),
        }
    }

    fn all_running_stack() -> StackState {
        let mk = |svc, port, pid| ServiceState {
            svc,
            enabled: true,
            state: SvcState::Ok,
            reason_code: ReasonCode::None,
            reason: String::new(),
            checked: String::new(),
            next: String::new(),
            port,
            pid,
            ours: true,
            started_at: None,
            version: String::new(),
            log: String::new(),
        };
        StackState {
            generated_at: SystemTime::now(),
            elapsed_ms: 1,
            stack_version: "1".into(),
            first_run: false,
            name: "s".into(),
            root: ".".into(),
            project: None,
            urls: Urls::default(),
            lock: Default::default(),
            backend: None,
            backend_config_generated: true,
            drift: Vec::new(),
            guard: Default::default(),
            backend_exe_note: String::new(),
            services: vec![
                mk(SvcName::Database, 8009, 1001),
                mk(SvcName::Backend, 8022, 1002),
                mk(SvcName::RsServer, 9098, 1003),
                mk(SvcName::Frontend, 3100, 1004),
            ],
        }
    }

    #[test]
    fn no_change_plans_empty_restart_and_no_change_mode() {
        let cur = sample_config();
        let st = all_running_stack();
        let req = ConfigApplyRequest {
            rs_server: Some(9098),
            rs_plat_url: Some("http://10.0.0.10:8080/".into()),
            rs_plat_ukey: Some(String::new()),
            ..Default::default()
        };
        let prep = plan_config_apply(&cur, Some(&st), &req, Some(8600), &[], true).unwrap();
        assert!(prep.plan.changed_fields.is_empty());
        assert!(prep.plan.restart_services.is_empty());
        assert_eq!(apply_mode_for_plan(&prep.plan), ConfigApplyMode::NoChange);
    }

    #[test]
    fn rs_server_change_restarts_only_rs_server() {
        let cur = sample_config();
        let st = all_running_stack();
        let req = ConfigApplyRequest {
            rs_server: Some(19098),
            rs_plat_ukey: Some("secret-token".into()),
            ..Default::default()
        };
        let prep = plan_config_apply(&cur, Some(&st), &req, Some(8600), &[], true).unwrap();
        assert_eq!(prep.plan.affected_services, vec![SvcName::RsServer]);
        assert_eq!(prep.plan.restart_services, vec![SvcName::RsServer]);
        assert_eq!(
            prep.plan.unaffected_running,
            vec![SvcName::Database, SvcName::Backend, SvcName::Frontend]
        );
        assert_eq!(apply_mode_for_plan(&prep.plan), ConfigApplyMode::SelectiveRestart);
        assert!(
            !format!("{:?}", prep.plan.changed_fields).contains("secret-token"),
            "密钥明文不得出现在变更摘要里"
        );
    }

    #[test]
    fn frontend_port_change_restarts_rs_server_and_frontend() {
        let cur = sample_config();
        let st = all_running_stack();
        let req = ConfigApplyRequest { frontend: Some(3200), ..Default::default() };
        let prep = plan_config_apply(&cur, Some(&st), &req, Some(8600), &[], true).unwrap();
        assert_eq!(prep.plan.affected_services, vec![SvcName::RsServer, SvcName::Frontend]);
        assert_eq!(prep.plan.restart_services, vec![SvcName::RsServer, SvcName::Frontend]);
        assert_eq!(prep.plan.unaffected_running, vec![SvcName::Database, SvcName::Backend]);
    }

    #[test]
    fn backend_port_and_project_impact_sets_and_stopped_filtering() {
        let cur = sample_config();
        let mut st = all_running_stack();
        st.services[2].pid = 0;
        st.services[2].state = SvcState::Stopped;
        let req = ConfigApplyRequest { backend: Some(8122), ..Default::default() };
        let prep = plan_config_apply(&cur, Some(&st), &req, Some(8600), &[], true).unwrap();
        assert_eq!(
            prep.plan.affected_services,
            vec![SvcName::Backend, SvcName::RsServer, SvcName::Frontend]
        );
        assert_eq!(prep.plan.restart_services, vec![SvcName::Backend, SvcName::Frontend]);
        assert_eq!(prep.plan.unaffected_running, vec![SvcName::Database]);

        let st_all = all_running_stack();
        let proj_req = ConfigApplyRequest {
            project: Some(ProjectPatch { mdb: Some("PIPING".into()), ..Default::default() }),
            ..Default::default()
        };
        let prep_proj = plan_config_apply(&cur, Some(&st_all), &proj_req, Some(8600), &[], true).unwrap();
        assert_eq!(prep_proj.plan.restart_services, vec![SvcName::Backend, SvcName::RsServer]);
        assert_eq!(prep_proj.plan.unaffected_running, vec![SvcName::Database, SvcName::Frontend]);

        let db_req = ConfigApplyRequest { database_user: Some("ops".into()), ..Default::default() };
        let prep_db = plan_config_apply(&cur, Some(&st_all), &db_req, Some(8600), &[], true).unwrap();
        assert_eq!(
            prep_db.plan.restart_services,
            vec![SvcName::Database, SvcName::Backend, SvcName::RsServer]
        );
        assert_eq!(prep_db.plan.unaffected_running, vec![SvcName::Frontend]);
    }

    #[test]
    fn rooms_only_is_hot_update_without_restart_and_rejects_bad_ports() {
        let cur = sample_config();
        let st = all_running_stack();
        let req = ConfigApplyRequest {
            rooms: Some(RoomsRulePatch {
                key_words: Some(vec!["-R-".into()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        let prep = plan_config_apply(&cur, Some(&st), &req, Some(8600), &[], true).unwrap();
        assert!(prep.plan.rooms_hot_update);
        assert!(prep.plan.restart_services.is_empty());
        assert_eq!(apply_mode_for_plan(&prep.plan), ConfigApplyMode::Hot);

        let dup = ConfigApplyRequest { frontend: Some(8022), ..Default::default() };
        assert!(plan_config_apply(&cur, Some(&st), &dup, Some(8600), &[], true).is_err());

        let prot = ConfigApplyRequest { rs_server: Some(9999), ..Default::default() };
        assert!(plan_config_apply(&cur, Some(&st), &prot, Some(8600), &[9999], true).is_err());
    }

    #[test]
    fn apply_config_files_updates_toml_and_rolls_back_on_error() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-cfg-apply-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("work/rs-server")).unwrap();
        std::fs::create_dir_all(dir.join("work/backend")).unwrap();
        let toml_p = dir.join("stack.toml");
        let rs_dbopt = dir.join("work/rs-server/DbOption.toml");
        let be_dbopt = dir.join("work/backend/DbOption.toml");
        std::fs::write(
            &toml_p,
            "[project]\ne3d_root = \"D:/AVEVA/Projects\"\nname = \"PLANT-A\"\ncode = 9001\ne3d_version = \"e3d31\"\nmdb = \"ALL\"\n[database]\nport = 8009\n[backend]\nport = 8022\n[rs_server]\nport = 9098\n[frontend]\nport = 3100\n",
        )
        .unwrap();
        std::fs::write(&be_dbopt, "v_port = 8009\nhttp_api_addr = \"0.0.0.0:8022\"\n").unwrap();
        std::fs::write(&rs_dbopt, "server_release_ip = \"0.0.0.0:9098\"\nplat_url = \"\"\n").unwrap();

        let cur = stackcfg::summary(&toml_p, &dir, None, &[], "0.1.0");
        let req = ConfigApplyRequest {
            rs_server: Some(19098),
            rs_plat_url: Some("http://10.0.0.10:8080".into()),
            ..Default::default()
        };
        let prep = plan_config_apply(&cur, None, &req, Some(8600), &[], true).unwrap();
        apply_config_files(&dir, &toml_p, &prep, Some(8600)).unwrap();

        let rs_after = std::fs::read_to_string(&rs_dbopt).unwrap();
        assert!(rs_after.contains("server_release_ip = \"0.0.0.0:19098\""));
        assert!(rs_after.contains("plat_url = \"http://10.0.0.10:8080\""));

        let before_toml = std::fs::read_to_string(&toml_p).unwrap();
        let before_rs = std::fs::read_to_string(&rs_dbopt).unwrap();
        let bad_req = ConfigApplyRequest {
            rs_server: Some(19198),
            project: Some(ProjectPatch { e3d_root: Some("D:/NEW".into()), ..Default::default() }),
            ..Default::default()
        };
        let cur2 = stackcfg::summary(&toml_p, &dir, None, &[], "0.1.0");
        let mut bad_prep = plan_config_apply(&cur2, None, &bad_req, Some(8600), &[], true).unwrap();
        bad_prep.merged_project.as_mut().unwrap().code = "not_a_number".into();
        assert!(apply_config_files(&dir, &toml_p, &bad_prep, Some(8600)).is_err());
        assert_eq!(std::fs::read_to_string(&toml_p).unwrap(), before_toml);
        assert_eq!(std::fs::read_to_string(&rs_dbopt).unwrap(), before_rs);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_room_rule_defaults_match_form_and_empty_string_clears_default() {
        let mut cur = sample_config();
        cur.rooms = proto::RoomsConfig {
            enabled: true,
            key_words: Vec::new(),
            room_noun: None,
            panel_depth: None,
            extract_rule: None,
            name_rule: None,
        };
        let mut st = all_running_stack();
        st.backend = Some(proto::BackendHealth {
            room_rule: Some(proto::RoomRule {
                room_noun: "FRMW".into(),
                panel_depth: 3,
                key_words: vec!["-RM".into()],
                extract_rule: Some(r"^(?<id>\d+)$".into()),
                name_rule: Some(r"^R\d+$".into()),
                name_rule_text: String::new(),
            }),
            ..Default::default()
        });

        let unchanged = ConfigApplyRequest {
            rooms: Some(RoomsRulePatch {
                enabled: Some(true),
                key_words: Some(vec!["-RM".into()]),
                room_noun: Some("FRMW".into()),
                panel_depth: Some(3),
                extract_rule: Some(r"^(?<id>\d+)$".into()),
                name_rule: Some(r"^R\d+$".into()),
            }),
            ..Default::default()
        };
        let prep_same = plan_config_apply(&cur, Some(&st), &unchanged, Some(8600), &[], true).unwrap();
        assert!(prep_same.plan.changed_fields.is_empty(), "{:?}", prep_same.plan.changed_fields);
        assert_eq!(apply_mode_for_plan(&prep_same.plan), ConfigApplyMode::NoChange);

        let clear_rules = ConfigApplyRequest {
            rooms: Some(RoomsRulePatch {
                enabled: Some(true),
                key_words: Some(vec!["-RM".into()]),
                room_noun: Some("FRMW".into()),
                panel_depth: Some(3),
                extract_rule: Some(String::new()),
                name_rule: Some(String::new()),
            }),
            ..Default::default()
        };
        let prep_clear = plan_config_apply(&cur, Some(&st), &clear_rules, Some(8600), &[], true).unwrap();
        let keys: Vec<&str> = prep_clear.plan.changed_fields.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(keys, vec!["rooms.extract_rule", "rooms.name_rule"]);
        let cr = prep_clear.checked_rooms.as_ref().unwrap();
        assert_eq!(cr.extract_rule.as_deref(), Some(""));
        assert_eq!(cr.name_rule.as_deref(), Some(""));

        let disable_empty_words = ConfigApplyRequest {
            rooms: Some(RoomsRulePatch {
                enabled: Some(false),
                key_words: Some(Vec::new()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let prep_dis = plan_config_apply(&cur, Some(&st), &disable_empty_words, Some(8600), &[], true).unwrap();
        let dis_keys: Vec<&str> = prep_dis.plan.changed_fields.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(dis_keys, vec!["rooms.enabled"]);
    }

    #[test]
    fn remote_database_is_not_treated_as_local_running_service() {
        let mut cur = sample_config();
        cur.database.host = "10.0.0.50".into();

        let mut all_local_stopped = all_running_stack();
        all_local_stopped.services[0].pid = 0;
        all_local_stopped.services[0].ours = false;
        all_local_stopped.services[0].state = SvcState::Ok;
        for svc in &mut all_local_stopped.services[1..] {
            svc.pid = 0;
            svc.ours = false;
            svc.state = SvcState::Stopped;
        }
        let req_switch_local = ConfigApplyRequest { database_host: Some("127.0.0.1".into()), ..Default::default() };
        let prep_stopped = plan_config_apply(&cur, Some(&all_local_stopped), &req_switch_local, Some(8600), &[], true).unwrap();
        assert!(prep_stopped.plan.restart_services.is_empty(), "{:?}", prep_stopped.plan.restart_services);
        assert_eq!(apply_mode_for_plan(&prep_stopped.plan), ConfigApplyMode::SavedStopped);

        let mut be_running = all_running_stack();
        be_running.services[0].pid = 0;
        be_running.services[0].ours = false;
        be_running.services[0].state = SvcState::Ok;
        be_running.services[3].pid = 0;
        be_running.services[3].state = SvcState::Stopped;
        let prep_running = plan_config_apply(&cur, Some(&be_running), &req_switch_local, Some(8600), &[], true).unwrap();
        assert_eq!(prep_running.plan.restart_services, vec![SvcName::Backend, SvcName::RsServer]);
    }

    #[test]
    fn parse_linux_busy_reasons_handles_cross_prefix_and_bullet_lines() {
        let cross_line = vec!["  ✗ 后端正在忙：库 7997 正在解析；房间模型正在重建。没有停它；等它做完再停".to_string()];
        assert_eq!(
            parse_linux_busy_reasons(&cross_line),
            vec!["库 7997 正在解析".to_string(), "房间模型正在重建".to_string()]
        );

        let bullet_lines = vec![
            "后端正在忙：".to_string(),
            "  · 库 7997 正在解析".to_string(),
            "  · 正在导出".to_string(),
        ];
        assert_eq!(
            parse_linux_busy_reasons(&bullet_lines),
            vec!["库 7997 正在解析".to_string(), "正在导出".to_string()]
        );
    }

    #[test]
    fn omitted_database_host_defaults_to_loopback_and_preserves_v_ip_on_rs_server_apply() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-dbhost-default-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("work/backend")).unwrap();
        std::fs::create_dir_all(dir.join("work/rs-server")).unwrap();
        let toml_p = dir.join("stack.toml");
        let be_dbopt = dir.join("work/backend/DbOption.toml");
        let rs_dbopt = dir.join("work/rs-server/DbOption.toml");
        std::fs::write(
            &toml_p,
            "[project]\ne3d_root = \"D:/AVEVA/Projects\"\nname = \"PLANT-A\"\ncode = 1516\ne3d_version = \"e3d31\"\nmdb = \"ALL\"\n[database]\nport = 18009\n[backend]\nport = 18022\n[rs_server]\nport = 19098\n[frontend]\nport = 13100\n",
        )
        .unwrap();
        std::fs::write(&be_dbopt, "v_ip = \"127.0.0.1\"\nv_port = 18009\n").unwrap();
        std::fs::write(&rs_dbopt, "v_ip = \"127.0.0.1\"\nv_port = 18009\nserver_release_ip = \"0.0.0.0:19098\"\n").unwrap();

        let cur = stackcfg::summary(&toml_p, &dir, None, &[], "0.1.0");
        assert_eq!(cur.database.host, "127.0.0.1");

        let req = ConfigApplyRequest { rs_server: Some(19198), ..Default::default() };
        let prep = plan_config_apply(&cur, None, &req, Some(18796), &[], true).unwrap();
        assert_eq!(
            prep.plan.changed_fields.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(),
            vec!["rs_server.port"]
        );
        apply_config_files(&dir, &toml_p, &prep, Some(18796)).unwrap();

        assert!(std::fs::read_to_string(&be_dbopt).unwrap().contains("v_ip = \"127.0.0.1\""));
        let rs_txt = std::fs::read_to_string(&rs_dbopt).unwrap();
        assert!(rs_txt.contains("v_ip = \"127.0.0.1\""), "{rs_txt}");
        assert!(rs_txt.contains("server_release_ip = \"0.0.0.0:19198\""), "{rs_txt}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
