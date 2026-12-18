//! 本机开机任务归属和策略。查询不创建文件，也不把任务参数或账户返回浏览器。
use crate::{AgentConfig, install, sites};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const CAP: &str = "boot_start.v1";
pub const WINDOW: u64 = 1800;
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

pub fn gui(root: &Path, file: &str) -> PathBuf {
    root.join("run").join("gui").join(file)
}

pub(crate) fn atomic<T: Serialize>(path: &Path, data: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension(format!("{}.{}.tmp", std::process::id(), crate::sites::new_marker_token()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec_pretty(data).map_err(|e| e.to_string())?;
    let write = file.write_all(&bytes).and_then(|_| file.sync_all());
    drop(file);
    if let Err(e) = write.and_then(|_| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(tmp);
        return Err(e.to_string());
    }
    Ok(())
}
pub(crate) fn load<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    match fs::read_to_string(path) {
        Ok(t) => serde_json::from_str(t.trim_start_matches('\u{feff}'))
            .map(Some)
            .map_err(|_| "记录格式损坏".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("记录无法读取".into()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Policy {
    #[default]
    Previous,
    AllEnabled,
}
impl Policy {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "previous" => Ok(Self::Previous),
            "all-enabled" => Ok(Self::AllEnabled),
            _ => Err("--boot-policy 只接受 previous 或 all-enabled".into()),
        }
    }
}
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Install {
    pub v: u8,
    pub policy: Policy,
    pub boot: u64,
    pub root: PathBuf,
    pub exe: PathBuf,
    pub installed_at: u64,
}
pub fn installed(root: &Path) -> Result<Option<Install>, String> {
    let record = load::<Install>(&gui(root, "boot-install.json"))?;
    if let Some(i) = &record {
        if i.v != 1 || !same(&i.root, root) || i.boot == 0 || i.installed_at < i.boot {
            return Err("开机安装记录无效或属于其他安装根".into());
        }
    }
    Ok(record)
}
pub(crate) fn same(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .trim_start_matches(r"\\?\")
            .to_lowercase()
    };
    norm(a) == norm(b)
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Task {
    pub state: String,
    pub boot: u64,
    pub uptime: u64,
    pub clock_ok: bool,
    pub kind: String,
    pub repeat: bool,
    pub enabled: bool,
    pub running: bool,
    pub login: String,
    pub result: String,
    pub matches: bool,
    pub account_ok: bool,
    pub valid: bool,
    pub shortcut_conflict: bool,
    pub trial: String,
}
impl Task {
    pub fn reliable(&self, ts: u64) -> bool {
        self.clock_ok && self.boot > 0 && self.boot <= ts && ts.saturating_sub(self.boot).abs_diff(self.uptime) <= 120
    }
    pub fn can_register(&self) -> bool {
        !self.shortcut_conflict && (self.state == "absent" || (self.matches && self.state != "unknown"))
    }
    pub fn healthy(&self) -> bool {
        self.state == "configured" && self.matches && self.account_ok && self.valid && self.enabled && self.kind == "boot" && self.repeat
    }
}

#[cfg(windows)]
pub fn inspect(root: &Path, program: &Path) -> Task {
    use std::{process::Stdio, thread, time::Instant};
    let unknown = || Task {
        state: "unknown".into(),
        ..Default::default()
    };
    let script = format!(
        "$root={}\n$exe={}\n$name={}\n{}",
        install::ps_quote(&root.display().to_string()),
        install::ps_quote(&program.display().to_string()),
        install::ps_quote(install::TASK_NAME),
        include_str!("boot_status.ps1")
    );
    let encoded = install::encoded_command(&script);
    let wrapped = format!("& ([scriptblock]::Create([Text.Encoding]::Unicode.GetString([Convert]::FromBase64String('{encoded}'))))");
    let mut child = match install::windows_powershell_command(&wrapped)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(p) => p,
        Err(_) => return unknown(),
    };
    let limit = Instant::now() + Duration::from_secs(12);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < limit => thread::sleep(Duration::from_millis(80)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return unknown();
            }
        }
    }
    let Ok(o) = child.wait_with_output() else { return unknown() };
    if !o.status.success() {
        return unknown();
    }
    serde_json::from_slice(&o.stdout).unwrap_or_else(|_| unknown())
}
#[cfg(not(windows))]
pub fn inspect(_: &Path, _: &Path) -> Task {
    Task {
        state: "unsupported".into(),
        ..Default::default()
    }
}

pub fn status(root: &Path, exe: &Path) -> i32 {
    let t = inspect(root, exe);
    let install = installed(root);
    println!(
        "{}",
        serde_json::json!({"task":t,"policy":install.as_ref().ok().and_then(|s|s.as_ref()).map(|i|i.policy).unwrap_or_default(),
        "root":root,"record_error":install.err(),"recovery":load::<serde_json::Value>(&gui(root,"boot-recovery.json")).ok().flatten()})
    );
    if t.state == "unknown" { 1 } else { 0 }
}

pub fn compatible(root: &Path) -> bool {
    fs::read_to_string(root.join("stack.ps1"))
        .is_ok_and(|s| s.contains("# deploy-dash boot-control.v1") && s.contains("function Test-StackRecovery("))
}

pub fn inventory(cfg: &AgentConfig, store_password: bool) -> Result<(), String> {
    let root = &cfg.root;
    let reg = sites::load_registry(root).map_err(|_| "站点登记表不可读")?;
    let mut roots = vec![(String::from("默认站点"), root.clone())];
    roots.extend(reg.sites.iter().map(|s| (s.name.clone(), sites::site_root(root, &s.dir))));
    let mut ports = std::collections::BTreeSet::from([cfg.listen.port()]);
    let mut problems = Vec::new();
    for (name, path) in roots {
        if !compatible(&path) {
            problems.push(format!("{name} 缺少配套 stack.ps1"));
            continue;
        }
        let file = path.join("stack.toml");
        if !file.exists() && path == *root {
            println!("默认站点尚未配置，跳过");
            continue;
        }
        let Ok(t) = fs::read_to_string(file) else {
            problems.push(format!("{name} 目录或配置不可读"));
            continue;
        };
        let Ok(table) = t.trim_start_matches('\u{feff}').parse::<toml::Table>() else {
            problems.push(format!("{name} 的 stack.toml 不合法"));
            continue;
        };
        let claim = sites::read_claim(&path, path == *root);
        if claim.name.is_empty() {
            println!("{name} 尚未配置，跳过");
            continue;
        }
        if path != *root && !sites::same_name(&name, &claim.name) {
            problems.push(format!("{name} 工程名与登记表不符"))
        }
        let mut kinds = Vec::new();
        for svc in crate::proto::SvcName::ALL {
            let key = svc.as_str();
            let section = table.get(key);
            if !section
                .and_then(|s| s.get("enabled"))
                .and_then(toml::Value::as_bool)
                .unwrap_or(section.is_some() || svc.index().unwrap() < 2)
            {
                continue;
            }
            if svc == crate::proto::SvcName::Database && external(&table) {
                continue;
            }
            let port = claim.ports[svc.index().unwrap()];
            if !ports.insert(port) || claim.protect_ports.contains(&port) {
                problems.push(format!("{name} 的 {key} 端口冲突或受保护"))
            }
            if let Some(exe) = section.and_then(|s| s.get("exe")).and_then(toml::Value::as_str) {
                if !path.join(exe).is_file() {
                    problems.push(format!("{name} 的 {key} 程序不存在或不可读"))
                }
            }
            kinds.push(key);
        }
        println!("开机计划：{name} [{}]", kinds.join(", "));
        for warning in install::boot_path_warnings(&path, Some(&t), &crate::sys::is_network_drive) {
            if warning.contains("映射的网络盘") || !store_password || warning.starts_with("安装根") {
                problems.push(warning)
            } else {
                println!("核对运行账户的共享权限：{warning}")
            }
        }
    }
    if problems.is_empty() { Ok(()) } else { Err(problems.join("\n")) }
}

pub fn external(table: &toml::Table) -> bool {
    let Some(db) = table.get("database") else { return false };
    if db.get("enabled").and_then(toml::Value::as_bool) == Some(false) {
        return true;
    }
    let host = db.get("host").and_then(toml::Value::as_str).unwrap_or("").trim();
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        return false;
    }
    match host.trim_matches(&['[', ']'][..]).parse::<std::net::IpAddr>() {
        Ok(ip) => !(ip.is_loopback() || ip.is_unspecified() || std::net::TcpListener::bind((ip, 0)).is_ok()),
        Err(_) => true,
    }
}

#[cfg(windows)]
pub fn configure(cfg: &AgentConfig, exe: &Path, listen: bool, password: bool, apply: bool, policy: Option<Policy>) -> i32 {
    let task = inspect(&cfg.root, exe);
    let prior = match installed(&cfg.root) {
        Ok(v) => v,
        Err(e) => {
            println!("{e}");
            return 1;
        }
    };
    let chosen = policy.or_else(|| prior.as_ref().map(|p| p.policy)).unwrap_or_default();
    println!("安装根 {}，当前任务 {}，开机策略 {:?}", cfg.root.display(), task.state, chosen);
    if !task.can_register() && apply {
        println!("任务或登录快捷方式不属于当前根，或归属无法确认。请核对原安装，禁止直接覆盖。");
        return 1;
    }
    if !task.can_register() {
        println!("警告：无法确认同名任务或属于另一安装根，执行时将拒绝覆盖。")
    }
    if !task.reliable(now()) && apply {
        println!("无法核对系统启动时间，请检查 Windows 管理服务");
        return 1;
    }
    let mut preview_ok = task.can_register() && task.reliable(now());
    if chosen == Policy::AllEnabled {
        if let Err(e) = inventory(cfg, password) {
            println!("开机预检失败：{e}");
            if apply {
                return 1;
            }
            preview_ok = false;
        }
        println!("下一次整机启动将启动全部已配置站点的启用项，包括此前手动停止的项。安装和试跑不会提交全启。");
    }
    {
        if let Err(e) = cfg.check_listen(&crate::config::stack_protect_ports(&cfg.stack_toml_path())) {
            println!("监听配置不合法：{e}");
            if apply {
                return 1;
            }
            preview_ok = false;
        }
        if !install::boot_path_warnings(exe, None, &crate::sys::is_network_drive).is_empty() || !root_local(&cfg.root) {
            println!("代理与安装根必须位于本机磁盘");
            if apply {
                return 1;
            }
            preview_ok = false;
        }
    }
    let rc = install::install_boot_start(cfg, exe, listen, password, apply);
    if !apply || rc != 0 {
        return if !apply && !preview_ok { 1 } else { rc };
    }
    let after = inspect(&cfg.root, exe);
    if !after.healthy() || after.login != if password { "Password" } else { "S4U" } || after.boot != task.boot {
        println!("任务已注册，但定义回读与本次配置不符。未确认新策略，需核对任务。");
        return 1;
    }
    let next = Install {
        v: 1,
        policy: chosen,
        root: cfg.root.clone(),
        exe: exe.into(),
        boot: task.boot,
        installed_at: now(),
    };
    if let Err(e) = atomic(&gui(&cfg.root, "boot-install.json"), &next) {
        println!("任务已注册，开机策略未保存：{e}");
        return 1;
    }
    println!("任务定义回读通过，试跑状态 {}，真实开机恢复仍需现场验收。", after.trial);
    0
}

#[cfg(not(windows))]
pub fn configure(cfg: &AgentConfig, exe: &Path, listen: bool, password: bool, apply: bool, policy: Option<Policy>) -> i32 {
    if policy.is_some() {
        println!("--boot-policy 仅适用于 Windows");
        return 1;
    }
    install::install_boot_start(cfg, exe, listen, password, apply)
}

#[cfg(windows)]
fn root_local(root: &Path) -> bool {
    root.is_dir() && install::boot_path_warnings(root, None, &crate::sys::is_network_drive).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_other_root_or_broken_definition() {
        let mut task = Task {
            state: "conflict".into(),
            ..Default::default()
        };
        assert!(!task.can_register());
        task.state = "absent".into();
        assert!(task.can_register());
        task.shortcut_conflict = true;
        assert!(!task.can_register());
        task = Task {
            state: "configured".into(),
            kind: "boot".into(),
            matches: true,
            valid: true,
            enabled: true,
            repeat: true,
            account_ok: true,
            ..Default::default()
        };
        assert!(task.healthy());
        task.account_ok = false;
        assert!(!task.healthy());
        task.account_ok = true;
        task.kind = "logon".into();
        assert!(!task.healthy());
    }
    #[test]
    fn uptime_must_match() {
        let t = Task {
            boot: 1010,
            uptime: 40,
            clock_ok: true,
            ..Default::default()
        };
        assert!(t.reliable(1050));
        assert!(!t.reliable(11));
        assert!(!t.reliable(2040));
    }
    #[test]
    fn preview_does_not_create_default_config() {
        let dir = std::env::temp_dir().join(format!("dry-check-{}", std::process::id()));
        AgentConfig::load_mode(&dir, None, false).unwrap();
        assert!(!dir.exists());
    }
}
