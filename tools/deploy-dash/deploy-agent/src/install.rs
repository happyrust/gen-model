//! 安装类子命令（R7 / R8、规范 045）：`open-firewall`、`install-autostart`、`install-boot-start`、`uninstall-autostart`、`show-token`、`rotate-token`。
//!
//! - 前四个会改这台机器：**缺省只打印**要执行的命令（`--dry-run` 是同义词），加 `--apply` 才真执行。
//!   真执行那条路还没在任何机器上跑过（留到验收时用户在场）。
//! - `open-firewall`：只放行代理端口的入站 TCP，范围 Domain、Private（不含 Public），程序限定为代理的 exe，
//!   对方地址缺省本网段（`remoteip=localsubnet`；`--remote-ip <网段>` 可以换，没有「不限地址」）。
//!   要管理员权限：`--apply` 时经 PowerShell `Start-Process -Verb RunAs` 提权跑 `netsh`；提权失败或 netsh 报错，
//!   就把 netsh 原文交回，让人复制到管理员窗口里自己跑。
//! - `install-autostart`：当前账户登录时起代理、之后每 5 分钟看一次的任务计划（[`task_xml`] 的登录型，**不提权**）——
//!   和平时双击 `开始.cmd` 的是同一个账户、同一个完整性级别（设计 3.3：起停服务要同样权限）。建不了任务计划时
//!   退到「启动」文件夹的快捷方式（只在登录时起一次）。
//! - `install-boot-start`：开机就起代理的任务计划，不用登录（同一个账户，不存密码用 S4U，`--store-password` 存密码），
//!   换掉登录自启。开机时运行的任务只有管理员能建，`--apply` 时提权跑；装之前看一眼路径（网络共享、映射的网络盘）。
//! - `uninstall-autostart`：两种任务计划都删，连同快捷方式；开机型是提权建的，普通账户删不了就提权再删。
//! - 这些函数分三层：拼命令（纯函数，有单测）、只打印时的全文（`*_preview`，有单测）、真去执行（`execute_*`，单测不跑）。
//!   `open_firewall` / `install_autostart` / `install_boot_start` / `uninstall_autostart` 把三层串起来，`deploy-agent-dev` 和 `deploy-dash --agent` 共用。

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::AgentConfig;
use crate::token::{self, Token};

/// 防火墙规则名、任务计划名（设计第 6 节）与 Linux systemd 单元名。
pub const RULE_NAME: &str = "AIOS 部署代理";
pub const TASK_NAME: &str = "AIOS 部署代理";
pub const SYSTEMD_AGENT_UNIT: &str = "aios-deploy-dash-agent.service";
pub const SYSTEMD_STACK_UNIT: &str = "aios-plant-stack.service";

/// 子命令的执行结果：成功的说明，或者失败时交给人的原文。
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Done(String),
    /// 没做成：原因 + 让人自己在管理员窗口里跑的那条命令。
    Manual { reason: String, command: String },
    /// 做了，可结果不对：说明和下一步（再跑同一段命令没用）。
    Failed(String),
}

// ───────────────────────── 对方地址 ─────────────────────────

/// 防火墙规则只放这些对方地址（netsh 的 `remoteip=`，防火墙界面里「作用域 → 远程 IP 地址」）。
/// 缺省本网段（`localsubnet`）；可以换成具体的地址、网段、范围（逗号隔开）。没有「不限地址」：
/// `any`、`*`、`/0`、比 IPv4 /8（IPv6 /7）还宽的都不收。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteIp(String);

/// IPv4 最宽写到 /8、IPv6 最宽 /7；再宽就差不多是不限地址了。
const WIDEST_V4: u32 = 8;
const WIDEST_V6: u32 = 7;

impl RemoteIp {
    pub const LOCAL_SUBNET: &'static str = "localsubnet";

    /// 解析 `--remote-ip` 的值，错了回给人看的一句话。
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err(format!("--remote-ip 后面要写网段，例如 192.0.2.0/24；不写这个开关就是只放本网段（{}）", Self::LOCAL_SUBNET));
        }
        let items = text.split(',').map(|i| remote_item(i.trim())).collect::<Result<Vec<_>, _>>()?;
        Ok(Self(items.join(",")))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_local_subnet(&self) -> bool {
        self.0 == Self::LOCAL_SUBNET
    }
}

impl Default for RemoteIp {
    fn default() -> Self {
        Self(Self::LOCAL_SUBNET.into())
    }
}

impl std::fmt::Display for RemoteIp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::str::FromStr for RemoteIp {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Self::parse(s)
    }
}

/// `--remote-ip` 的一项：`localsubnet`、一个地址、`地址/前缀`、`起-止`。回规范写法。
fn remote_item(item: &str) -> Result<String, String> {
    let unlimited = || format!("--remote-ip 不给「不限地址」（{item}）：不写这个开关就是只放本网段，要放别的就写具体网段，例如 192.0.2.0/24");
    let unknown = || format!("--remote-ip 认不出「{item}」：写成 192.0.2.0/24（网段）、192.0.2.10（一个地址）、192.0.2.10-192.0.2.20（范围）或 localsubnet，多个用逗号隔开");
    let too_wide = || format!("--remote-ip {item} 太宽了，差不多等于不限地址：IPv4 最宽写到 /{WIDEST_V4}，IPv6 最宽 /{WIDEST_V6}");
    let ip = |s: &str| s.trim().parse::<IpAddr>().map_err(|_| unknown());
    let lower = item.to_ascii_lowercase();
    match lower.as_str() {
        "" => return Err("--remote-ip 里逗号之间是空的".into()),
        RemoteIp::LOCAL_SUBNET => return Ok(lower),
        "any" | "*" => return Err(unlimited()),
        _ => {}
    }
    if let Some((addr, prefix)) = item.split_once('/') {
        let addr = ip(addr)?;
        let prefix: u32 = prefix.trim().parse().map_err(|_| unknown())?;
        let (max, widest) = if addr.is_ipv4() { (32, WIDEST_V4) } else { (128, WIDEST_V6) };
        return match prefix {
            0 => Err(unlimited()),
            p if p > max => Err(unknown()),
            p if p < widest => Err(too_wide()),
            p => Ok(format!("{addr}/{p}")),
        };
    }
    if let Some((from, to)) = item.split_once('-') {
        let (from, to) = (ip(from)?, ip(to)?);
        let narrow_enough = match (from, to) {
            (IpAddr::V4(a), IpAddr::V4(b)) if a <= b => u32::from(b) - u32::from(a) < 1 << (32 - WIDEST_V4),
            (IpAddr::V6(a), IpAddr::V6(b)) if a <= b => u128::from(b) - u128::from(a) < 1 << (128 - WIDEST_V6),
            _ => return Err(unknown()),
        };
        return if narrow_enough { Ok(format!("{from}-{to}")) } else { Err(too_wide()) };
    }
    Ok(ip(item)?.to_string())
}

// ───────────────────────── 防火墙 ─────────────────────────

/// `netsh advfirewall firewall add rule …` 的参数（不含 `netsh` 本身），对方地址只放本网段。
pub fn netsh_add_rule_args(port: u16, program: &Path) -> Vec<String> {
    netsh_add_rule_args_scoped(port, program, &RemoteIp::default())
}

/// 同上，对方地址由 `remote` 定（`--remote-ip`）。
pub fn netsh_add_rule_args_scoped(port: u16, program: &Path, remote: &RemoteIp) -> Vec<String> {
    vec![
        "advfirewall".into(),
        "firewall".into(),
        "add".into(),
        "rule".into(),
        format!("name={RULE_NAME}"),
        "dir=in".into(),
        "action=allow".into(),
        "protocol=TCP".into(),
        format!("localport={port}"),
        format!("program={}", program.display()),
        "profile=domain,private".into(),
        format!("remoteip={remote}"),
        "enable=yes".into(),
    ]
}

/// 给人复制的那一行（`name=`、`program=` 的值加双引号），对方地址只放本网段。
pub fn netsh_command_line(port: u16, program: &Path) -> String {
    netsh_command_line_scoped(port, program, &RemoteIp::default())
}

/// 同上，对方地址由 `remote` 定。
pub fn netsh_command_line_scoped(port: u16, program: &Path, remote: &RemoteIp) -> String {
    let args: Vec<String> = netsh_add_rule_args_scoped(port, program, remote)
        .into_iter()
        .map(|a| match a.split_once('=') {
            Some((k, v)) if v.contains(' ') || k == "name" || k == "program" => format!("{k}=\"{v}\""),
            _ => a,
        })
        .collect();
    format!("netsh {}", args.join(" "))
}

/// 删旧同名规则的命令行（重建前清旧同名规则）。
pub fn netsh_delete_rule_line() -> String {
    format!("netsh advfirewall firewall delete rule name=\"{RULE_NAME}\"")
}

/// 查规则用的那一行（验收时看「只有代理端口」）。
pub fn netsh_show_rule_line() -> String {
    format!("netsh advfirewall firewall show rule name=\"{RULE_NAME}\"")
}

/// 提权跑 netsh 的 PowerShell 脚本：先删旧同名规则再新建；UAC 被拒（1223）或 netsh 失败时以非 0 退出。对方地址只放本网段。
pub fn elevated_netsh_script(port: u16, program: &Path) -> String {
    elevated_netsh_script_scoped(port, program, &RemoteIp::default())
}

/// 同上，对方地址由 `remote` 定。
pub fn elevated_netsh_script_scoped(port: u16, program: &Path, remote: &RemoteIp) -> String {
    let add_line = netsh_command_line_scoped(port, program, remote);
    let del_line = netsh_delete_rule_line();
    let cmd_args = format!("/c {del_line} >nul 2>&1 & {add_line}");
    format!(
        "$ErrorActionPreference = 'Stop'\r\n\
         try {{\r\n\
         \x20   $p = Start-Process -FilePath 'cmd.exe' -ArgumentList {} -Verb RunAs -Wait -PassThru -WindowStyle Hidden\r\n\
         \x20   exit $p.ExitCode\r\n\
         }} catch {{\r\n\
         \x20   Write-Output $_.Exception.Message\r\n\
         \x20   exit 1223\r\n\
         }}\r\n",
        ps_quote(&cmd_args)
    )
}

/// 真去建防火墙规则（会弹 UAC），对方地址只放本网段。失败时回 netsh 原文。
pub fn execute_open_firewall(port: u16, program: &Path) -> Outcome {
    execute_open_firewall_scoped(port, program, &RemoteIp::default())
}

/// 同上，对方地址由 `remote` 定。
pub fn execute_open_firewall_scoped(port: u16, program: &Path, remote: &RemoteIp) -> Outcome {
    let script = elevated_netsh_script_scoped(port, program, remote);
    let out = windows_powershell_command(&script).output();
    let manual_cmd = format!("{}\r\n{}", netsh_delete_rule_line(), netsh_command_line_scoped(port, program, remote));
    match out {
        Ok(o) if o.status.success() => Outcome::Done(format!(
            "已放行 TCP {port} 入站（Domain、Private，对方地址 {remote}），程序 {}。核对：{}",
            program.display(),
            netsh_show_rule_line()
        )),
        Ok(o) => Outcome::Manual {
            reason: format!("没做成（退出码 {:?}：{}）。请在「以管理员身份运行」的命令行窗口里跑下面这几行", o.status.code(), token::decode_console(&o.stdout).trim()),
            command: manual_cmd,
        },
        Err(e) => Outcome::Manual { reason: format!("起不了 PowerShell：{e}"), command: manual_cmd },
    }
}

// ───────────────────────── 登录自启 ─────────────────────────

/// 登录自启的脚本碰上提权建的同名任务（开机自启）时的退出码：普通账户改不了它，也不该退到快捷方式（那就有两份自启）。
const BOOT_TASK_IN_THE_WAY: i32 = 3;
/// 任务计划的 COM 接口报的「拒绝访问」（0x80070005）、「不存在」（0x80070002）：按错误码分，不看提示文字。
const E_ACCESS_DENIED: i32 = 0x8007_0005_u32 as i32;
const E_NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

/// 登录自启的 PowerShell 脚本（不提权跑）：按 `xml`（[`task_xml`] 的登录型）建任务计划。同名的任务是开机型、
/// 或者有却读不了（提权建的），就不动它，以 [`BOOT_TASK_IN_THE_WAY`] 退出。
pub fn autostart_script(xml: &str) -> String {
    format!(
        "$ErrorActionPreference = 'Stop'\r\n\
         $name = {name}\r\n\
         $svc = New-Object -ComObject Schedule.Service\r\n\
         $svc.Connect()\r\n\
         $boot = $false\r\n\
         try {{\r\n\
         \x20   $old = $svc.GetFolder('\\').GetTask($name)\r\n\
         \x20   $boot = [bool]($old.Definition.Triggers | Where-Object {{ $_.Type -eq 8 }})\r\n\
         }} catch {{\r\n\
         \x20   $e = $_.Exception\r\n\
         \x20   while ($e.InnerException) {{ $e = $e.InnerException }}\r\n\
         \x20   if ($e.HResult -eq {denied}) {{ $boot = $true }} elseif ($e.HResult -ne {missing}) {{ throw }}\r\n\
         }}\r\n\
         if ($boot) {{\r\n\
         \x20   Write-Output '已经装了开机自启（提权建的任务计划），普通账户改不了，没动它：要换成登录自启，先 uninstall-autostart --apply 卸掉（会弹 UAC）再装'\r\n\
         \x20   exit {in_the_way}\r\n\
         }}\r\n\
         Register-ScheduledTask -TaskName $name -Xml {xml} -Force | Out-Null\r\n\
         Write-Output '已建任务计划：登录时起代理，之后每 5 分钟看一次，不在就再起（现在就会先看一次）'\r\n",
        name = ps_quote(TASK_NAME),
        denied = E_ACCESS_DENIED,
        missing = E_NOT_FOUND,
        in_the_way = BOOT_TASK_IN_THE_WAY,
        xml = ps_quote(xml),
    )
}

/// 降级方案：当前用户无权建计划任务时，在用户「启动」目录创建快捷方式。
pub fn startup_shortcut_script(exe: &Path, args: &[String], workdir: &Path) -> String {
    let arg_line = args.iter().map(|a| win_quote(a)).collect::<Vec<_>>().join(" ");
    format!(
        "$ErrorActionPreference = 'Stop'\r\n\
         $startup = [Environment]::GetFolderPath('Startup')\r\n\
         $lnk = Join-Path $startup {lnk_name}\r\n\
         $ws = New-Object -ComObject WScript.Shell\r\n\
         $sc = $ws.CreateShortcut($lnk)\r\n\
         $sc.TargetPath = {exe}\r\n\
         $sc.Arguments = {args}\r\n\
         $sc.WorkingDirectory = {dir}\r\n\
         $sc.Description = {desc}\r\n\
         $sc.WindowStyle = 7\r\n\
         $sc.Save()\r\n\
         Write-Output \"已创建启动目录快捷方式：$lnk\"\r\n",
        lnk_name = ps_quote(&format!("{TASK_NAME}.lnk")),
        exe = ps_quote(&exe.display().to_string()),
        args = ps_quote(&arg_line),
        dir = ps_quote(&workdir.display().to_string()),
        desc = ps_quote("部署面板的 stack 代理：当前账户登录时在后台起（不提权）"),
    )
}

/// 普通账户删不了任务计划时（开机型是提权建的）[`uninstall_autostart_script`] 的退出码：调用方提权再删。
const TASK_NEEDS_ELEVATION: i32 = 5;

/// 删掉自启：任务计划（登录型、开机型同名）和启动文件夹里的快捷方式。任务计划拒绝访问时快捷方式照删，以
/// [`TASK_NEEDS_ELEVATION`] 退出；两样都没有时报错。
pub fn uninstall_autostart_script() -> String {
    uninstall_script_for(TASK_NAME)
}

fn uninstall_script_for(name: &str) -> String {
    format!(
        "$ErrorActionPreference = 'Stop'\r\n\
         $name = {name}\r\n\
         $removed = $false\r\n\
         $denied = $false\r\n\
         $svc = New-Object -ComObject Schedule.Service\r\n\
         $svc.Connect()\r\n\
         try {{\r\n\
         \x20   $svc.GetFolder('\\').DeleteTask($name, 0)\r\n\
         \x20   Write-Output '已删掉任务计划'\r\n\
         \x20   $removed = $true\r\n\
         }} catch {{\r\n\
         \x20   $e = $_.Exception\r\n\
         \x20   while ($e.InnerException) {{ $e = $e.InnerException }}\r\n\
         \x20   if ($e.HResult -eq {denied}) {{ $denied = $true }} elseif ($e.HResult -ne {missing}) {{ throw }}\r\n\
         }}\r\n\
         $lnk = Join-Path ([Environment]::GetFolderPath('Startup')) {lnk}\r\n\
         if (Test-Path -LiteralPath $lnk) {{\r\n\
         \x20   Remove-Item -LiteralPath $lnk -Force\r\n\
         \x20   Write-Output '已删掉启动文件夹里的快捷方式'\r\n\
         \x20   $removed = $true\r\n\
         }}\r\n\
         if ($denied) {{ exit {elevate} }}\r\n\
         if (-not $removed) {{ throw '没有找到任务计划或启动文件夹里的快捷方式' }}\r\n",
        name = ps_quote(name),
        denied = E_ACCESS_DENIED,
        missing = E_NOT_FOUND,
        lnk = ps_quote(&format!("{name}.lnk")),
        elevate = TASK_NEEDS_ELEVATION,
    )
}

/// 提权删任务计划的那段（开机型是提权建的，普通账户删不了）。
fn unregister_task_script() -> String {
    format!(
        "$ErrorActionPreference = 'Stop'\r\n\
         $svc = New-Object -ComObject Schedule.Service\r\n\
         $svc.Connect()\r\n\
         $svc.GetFolder('\\').DeleteTask({name}, 0)\r\n\
         Write-Output '已删掉任务计划（提权）'\r\n",
        name = ps_quote(TASK_NAME),
    )
}

/// 代理登录自启时的命令行参数：`--agent --root <根> [--listen <地址>]`（给 deploy-dash.exe 用）。
pub fn agent_args(cfg: &AgentConfig, listen_explicit: bool) -> Vec<String> {
    let mut v = vec!["--agent".to_string(), "--root".to_string(), cfg.root.display().to_string()];
    if listen_explicit {
        v.push("--listen".into());
        v.push(cfg.listen.to_string());
    }
    v
}

// ───────────────────────── 计划任务 XML ─────────────────────────

/// 起代理的计划任务（P15–P17）。两种同名（[`TASK_NAME`]），装一种就换掉另一种。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskKind {
    /// 开机就起，不用登录；要管理员建。`store_password` 为 false 用 S4U：不存密码，起来的进程没有网络凭据；
    /// 为 true 用 Password：密码注册时交给系统保管，不进 XML。
    Boot { store_password: bool },
    /// 这个账户登录时起，用登录会话的令牌；不要管理员。
    Logon,
}

/// 计划任务起代理的参数：照 [`agent_args`]，后面加 `--quiet-if-running`——任务每 5 分钟起一次，代理已经在跑就安静地退。
pub fn task_args(cfg: &AgentConfig, listen_explicit: bool) -> Vec<String> {
    let mut v = agent_args(cfg, listen_explicit);
    v.push("--quiet-if-running".into());
    v
}

/// 任务 XML（1.2 版，Windows Server 2008 起都认）：开机或登录时起，注册时也起一次，之后每 5 分钟再起一次（重复不写时长就是不限）。
/// 开机、登录触发器的重复要等下次开机、登录才开始；装好以后到那时候的这一段靠注册触发器，注册时起的那一次也就是试跑。
/// 不提权、已在跑就不再起、不限运行时长、用电池也照跑、错过了补跑；优先级 4（正常。计划任务缺省给 7，
/// stack 起的服务是代理的子孙，会继承下来）。`user` 写「域\用户名」。XML 里没有密码。
pub fn task_xml(kind: TaskKind, user: &str, exe: &Path, args: &[String], workdir: &Path) -> String {
    let user = xml_escape(user);
    let (trigger, logon_type, desc) = match kind {
        TaskKind::Boot { store_password } => (
            "BootTrigger",
            if store_password { "Password" } else { "S4U" },
            "部署面板的 stack 代理：开机时在后台起（不用登录、不提权），之后每 5 分钟看一次，不在就再起",
        ),
        TaskKind::Logon => ("LogonTrigger", "InteractiveToken", "部署面板的 stack 代理：当前账户登录时在后台起（不提权），之后每 5 分钟看一次，不在就再起"),
    };
    let only_this_user = if kind == TaskKind::Logon { format!("\n      <UserId>{user}</UserId>") } else { String::new() };
    let arg_line = args.iter().map(|a| win_quote(a)).collect::<Vec<_>>().join(" ");
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>{desc}</Description>
  </RegistrationInfo>
  <Triggers>
    <{trigger}>
      <Repetition>
        <Interval>PT5M</Interval>
        <StopAtDurationEnd>false</StopAtDurationEnd>
      </Repetition>
      <Enabled>true</Enabled>{only_this_user}
    </{trigger}>
    <RegistrationTrigger>
      <Repetition>
        <Interval>PT5M</Interval>
        <StopAtDurationEnd>false</StopAtDurationEnd>
      </Repetition>
      <Enabled>true</Enabled>
    </RegistrationTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>{logon_type}</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>{args}</Arguments>
      <WorkingDirectory>{dir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        desc = xml_escape(desc),
        exe = xml_escape(&exe.display().to_string()),
        args = xml_escape(&arg_line),
        dir = xml_escape(&workdir.display().to_string()),
    )
    .replace('\n', "\r\n")
}

// ───────────────────────── 开机自启 ─────────────────────────

/// 登录自启降级时放在「启动」文件夹里的快捷方式，按当前账户的 `%APPDATA%` 推。要在提权之前取：提权以后可能换了账户。
pub fn startup_shortcut() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(appdata).join("Microsoft\\Windows\\Start Menu\\Programs\\Startup").join(format!("{TASK_NAME}.lnk")))
}

/// 一个路径在哪。
#[derive(Debug, PartialEq, Eq)]
enum Place {
    Local,
    Share,
    MappedDrive(char),
}

/// `\\服务器\共享`、`//服务器/共享`、`\\?\UNC\…` 是网络共享（`canonical_root` 去掉 `\\?\` 以后剩下的 `UNC\…` 也算）；
/// `X:` 开头的看盘符是不是映射的网络盘；别的（相对路径、网址、普通的值）不管。
fn place(path: &str, is_network_drive: &dyn Fn(char) -> bool) -> Place {
    let p = path.trim().replace('/', "\\");
    if p.starts_with("\\\\.\\") {
        return Place::Local;
    }
    let p = match p.strip_prefix("\\\\?\\") {
        Some(rest) => rest,
        None if p.starts_with("\\\\") => return Place::Share,
        None => p.as_str(),
    };
    if p.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("UNC\\")) {
        return Place::Share;
    }
    let mut chars = p.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(d), Some(':'), None | Some('\\')) if d.is_ascii_alphabetic() => {
            let d = d.to_ascii_uppercase();
            if is_network_drive(d) { Place::MappedDrive(d) } else { Place::Local }
        }
        _ => Place::Local,
    }
}

/// TOML 里所有的字符串值，带上它的键（`表.键`、`键[序号]`）。
fn toml_strings(key: &str, value: &toml::Value, out: &mut Vec<(String, String)>) {
    match value {
        toml::Value::String(s) => out.push((key.to_string(), s.clone())),
        toml::Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                toml_strings(&format!("{key}[{i}]"), item, out);
            }
        }
        toml::Value::Table(table) => {
            for (k, item) in table {
                toml_strings(&if key.is_empty() { k.clone() } else { format!("{key}.{k}") }, item, out);
            }
        }
        _ => {}
    }
}

/// 开机时起的代理碰不到的路径（P20）：安装根，加上 `stack.toml`（原文；读不懂就不看）里所有像路径的字符串。
/// 在网络共享上、在映射的网络盘上的，一条一句；`is_network_drive` 回答一个盘符是不是映射的网络盘。
pub fn boot_path_warnings(root: &Path, stack_toml: Option<&str>, is_network_drive: &dyn Fn(char) -> bool) -> Vec<String> {
    let mut paths = vec![("安装根".to_string(), root.display().to_string())];
    if let Some(table) = stack_toml.and_then(|t| t.trim_start_matches('\u{feff}').parse::<toml::Table>().ok()) {
        let mut found = Vec::new();
        toml_strings("", &toml::Value::Table(table), &mut found);
        paths.extend(found.into_iter().map(|(key, p)| (format!("stack.toml 的 {key}"), p)));
    }
    paths
        .into_iter()
        .filter_map(|(whose, p)| match place(&p, is_network_drive) {
            Place::Local => None,
            Place::Share => Some(format!("{whose} 在网络共享上：{p}")),
            Place::MappedDrive(d) => Some(format!("{whose} 在映射的网络盘 {d}: 上：{p}")),
        })
        .collect()
}

/// 装开机自启的脚本，在提权的 Windows PowerShell 里跑：按 XML 注册（同名，换掉登录型）、删启动文件夹里的快捷方式、
/// 等注册时起的那一次跑完读结果（试跑，P19；一直没起就自己起一次）。这个任务起的代理还在跑时不试：
/// 已在跑就不再起，试了也试不到新装的。存密码时弹系统凭据框，密码只在这个进程里交给 `Register-ScheduledTask`，
/// 不进参数、文件、日志。`shortcut` 取不到时退回提权那边的启动文件夹。
pub fn boot_start_script(xml: &str, user: &str, store_password: bool, shortcut: Option<&Path>) -> String {
    let register = if store_password {
        format!(
            "$cred = Get-Credential -UserName {user} -Message {msg}\r\n\
             if (-not $cred) {{ throw '没有输入密码，什么都没改' }}\r\n\
             Register-ScheduledTask -TaskName $name -Xml $xml -User $cred.UserName -Password $cred.GetNetworkCredential().Password -Force | Out-Null\r\n",
            user = ps_quote(user),
            msg = ps_quote("开机自启要存这个账户的密码：交给系统保管，开机没人登录时代理也能访问网络共享"),
        )
    } else {
        "Register-ScheduledTask -TaskName $name -Xml $xml -Force | Out-Null\r\n".to_string()
    };
    let lnk = match shortcut {
        Some(p) => ps_quote(&p.display().to_string()),
        None => format!("(Join-Path ([Environment]::GetFolderPath('Startup')) {})", ps_quote(&format!("{TASK_NAME}.lnk"))),
    };
    format!(
        "$ErrorActionPreference = 'Stop'\r\n\
         $name = {name}\r\n\
         $xml = {xml}\r\n\
         $running = [bool](Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue | Where-Object State -eq 'Running')\r\n\
         $t0 = (Get-Date).AddSeconds(-2)\r\n\
         {register}\
         Write-Output '已建任务计划：开机时起代理，之后每 5 分钟看一次'\r\n\
         $lnk = {lnk}\r\n\
         if (Test-Path -LiteralPath $lnk) {{ Remove-Item -LiteralPath $lnk -Force; Write-Output \"已删掉启动文件夹里的快捷方式：$lnk\" }}\r\n\
         if ($running) {{\r\n\
         \x20   Write-Output '试跑结果：没试（这个任务起的代理还在跑，新装的下次开机生效）'\r\n\
         }} else {{\r\n\
         \x20   for ($i = 0; $i -lt 20; $i++) {{\r\n\
         \x20       Start-Sleep -Milliseconds 500\r\n\
         \x20       $info = Get-ScheduledTaskInfo -TaskName $name\r\n\
         \x20       if ($i -eq 4 -and $info.LastRunTime -lt $t0) {{ Start-ScheduledTask -TaskName $name }}\r\n\
         \x20       if ($i -ge 7 -and $info.LastRunTime -ge $t0) {{ break }}\r\n\
         \x20   }}\r\n\
         \x20   if ($info.LastRunTime -ge $t0) {{ Write-Output ('试跑结果：{{0}}' -f $info.LastTaskResult) }} else {{ Write-Output '试跑结果：没跑起来' }}\r\n\
         }}\r\n",
        name = ps_quote(TASK_NAME),
        xml = ps_quote(xml),
    )
}

/// `powershell.exe -EncodedCommand` 要的写法：UTF-16LE 再 base64。
pub(crate) fn encoded_command(script: &str) -> String {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    crate::svc_upgrade::encode_base64(&utf16)
}

/// 提权跑 `script` 的那一层（[`elevated_launcher`] 经 `-EncodedCommand` 交出去）：输出、报错一行一行收起来，跑完写进
/// `result`（UTF-8），出错时退出码 1。提权的窗口不藏，先说一句在做什么（`doing`）：存密码时的凭据框要有个看得见的主人。
fn elevated_body(doing: &str, script: &str, result: &Path) -> String {
    format!(
        "Write-Host {doing}\r\n\
         $lines = New-Object System.Collections.Generic.List[string]\r\n\
         $code = 0\r\n\
         try {{\r\n\
         \x20   & {{\r\n{script}}} 2>&1 | ForEach-Object {{ $lines.Add([string]$_) }}\r\n\
         }} catch {{\r\n\
         \x20   $lines.Add('出错：' + $_.Exception.Message)\r\n\
         \x20   $code = 1\r\n\
         }}\r\n\
         [System.IO.File]::WriteAllLines({result}, $lines)\r\n\
         exit $code\r\n",
        doing = ps_quote(doing),
        result = ps_quote(&result.display().to_string()),
    )
}

/// 在普通的 Windows PowerShell 里跑：把 [`elevated_body`] 交给提权的 Windows PowerShell（会弹 UAC），等它跑完，以它的
/// 退出码退出。UAC 里选了「否」退出码 1223；别的原因起不来时打印原因、退出码 1。用 `Process.Start` 不用 `Start-Process`：
/// 后者把系统错误码丢掉了，分不出「选了否」和别的失败。
pub fn elevated_launcher(doing: &str, script: &str, result: &Path) -> String {
    format!(
        "$si = New-Object System.Diagnostics.ProcessStartInfo\r\n\
         $si.FileName = Join-Path $PSHOME 'powershell.exe'\r\n\
         $si.Arguments = '-NoProfile -ExecutionPolicy Bypass -EncodedCommand {encoded}'\r\n\
         $si.Verb = 'runas'\r\n\
         $si.UseShellExecute = $true\r\n\
         try {{\r\n\
         \x20   $p = [System.Diagnostics.Process]::Start($si)\r\n\
         }} catch {{\r\n\
         \x20   $e = $_.Exception\r\n\
         \x20   while ($e -and $e -isnot [System.ComponentModel.Win32Exception]) {{ $e = $e.InnerException }}\r\n\
         \x20   if ($e -and $e.NativeErrorCode -eq 1223) {{ exit 1223 }}\r\n\
         \x20   Write-Output $_.Exception.Message\r\n\
         \x20   exit 1\r\n\
         }}\r\n\
         $p.WaitForExit()\r\n\
         exit $p.ExitCode\r\n",
        encoded = encoded_command(&elevated_body(doing, script, result)),
    )
}

/// 试跑结果（任务的 `LastTaskResult`）翻成人话：成了没有、下一步做什么。
/// 0（已经有代理在跑、试跑的那个安静地退了）、267009（0x41301，正在跑）、「已经有一个实例在跑」算成了。
pub fn explain_trial(code: u32) -> (bool, String) {
    let next = match code {
        0 => "已经有代理在跑，试跑的那个安静地退了。开机自启装好了".to_string(),
        0x0004_1301 => "任务起的代理正在跑。开机自启装好了".to_string(),
        0x8004_131F => "任务已经有一个实例在跑（它起的代理还在）。开机自启装好了".to_string(),
        0x8007_0569 => "这个账户没有「作为批处理作业登录」的权限，任务起不了代理：在「本地安全策略 → 本地策略 → 用户权限分配 → \
                        作为批处理作业登录」里加上这个账户（域里的机器可能要请域管理员改组策略），再装一次"
            .to_string(),
        0x8007_052E => "账户名或密码不对：用 --store-password 再装一次，输入这个账户现在的密码".to_string(),
        0x8007_0005 => "拒绝访问：任务起代理时没有权限。看安装根和 exe 的权限；它们在网络共享上时要用 --store-password".to_string(),
        0x8007_0002 | 0x8007_0003 => "找不到程序或目录：看 exe 和安装根还在不在；在映射的网络盘上的，开机时就没有".to_string(),
        1 => "代理一起来就退了（退出码 1）：看安装根下 logs\\gui\\agent-worker.log".to_string(),
        _ => format!("没见过的结果：看任务计划程序里「{TASK_NAME}」的历史"),
    };
    (matches!(code, 0 | 0x0004_1301 | 0x8004_131F), format!("试跑结果 {code}（0x{code:08X}）：{next}。"))
}

/// 提权那边跑完以后的结论：`code` 是启动脚本的退出码（1223 是 UAC 里选了「否」），`lines` 是提权那边写回的输出，
/// `launcher_out` 是启动脚本自己的输出。没装上时把 `script` 交给人在管理员窗口里跑；装上了、试跑不对是 `Failed`。
fn boot_start_outcome(code: Option<i32>, lines: &str, launcher_out: &str, script: &str) -> Outcome {
    let manual = |reason: String| Outcome::Manual { reason, command: script.to_string() };
    if code == Some(1223) {
        return manual("UAC 里选了「否」，什么都没改。要装就再跑一次、选「是」；也可以在「以管理员身份运行」的 Windows PowerShell 窗口里跑下面这段".into());
    }
    let said: Vec<&str> = lines.lines().chain(launcher_out.lines()).map(str::trim).filter(|l| !l.is_empty()).collect();
    if code != Some(0) {
        let code = code.map_or_else(|| "没有".to_string(), |c| c.to_string());
        let what = if said.is_empty() { "提权那边什么也没写回".to_string() } else { said.join("；") };
        return manual(format!("没装上（退出码 {code}）：{what}。可以在「以管理员身份运行」的 Windows PowerShell 窗口里跑下面这段"));
    }
    let mut out = Vec::new();
    let mut trial = None;
    for l in said {
        match l.strip_prefix("试跑结果：") {
            Some(r) => {
                trial = Some(match r.parse::<u32>() {
                    Ok(n) => explain_trial(n),
                    Err(_) if r.starts_with("没试") => (true, l.to_string()),
                    Err(_) => (false, format!("{l}：10 秒里没见任务跑起来，看任务计划程序里「{TASK_NAME}」的历史")),
                })
            }
            None => out.push(l.to_string()),
        }
    }
    let (ok, text) = trial.unwrap_or_else(|| (false, format!("没读到试跑结果：看任务计划程序里「{TASK_NAME}」的历史")));
    out.push(text);
    if ok { Outcome::Done(out.join("\n")) } else { Outcome::Failed(out.join("\n")) }
}

/// 真去建任务计划（不提权）。
pub fn execute_powershell(script: &str) -> Outcome {
    let out = windows_powershell_command(script).output();
    match out {
        Ok(o) if o.status.success() => Outcome::Done(token::decode_console(&o.stdout).trim().to_string()),
        Ok(o) => Outcome::Manual {
            reason: format!("没做成（退出码 {:?}）：{}{}", o.status.code(), token::decode_console(&o.stdout).trim(), token::decode_console(&o.stderr).trim()),
            command: script.to_string(),
        },
        Err(e) => Outcome::Manual { reason: format!("起不了 PowerShell：{e}"), command: script.to_string() },
    }
}

// ───────────────────────── 缺省只打印，--apply 才执行 ─────────────────────────

/// 只打印时的最后一句。
pub const APPLY_HINT: &str = "要真执行加 --apply";

/// `--apply`、`--dry-run` → 真不真执行。缺省只打印，`--dry-run` 是它的同义词；两个一起给是写错了。
pub fn wants_apply(apply: bool, dry_run: bool) -> Result<bool, String> {
    if apply && dry_run {
        return Err("--apply 和 --dry-run 只能给一个（缺省就是只打印）".into());
    }
    Ok(apply)
}

/// `open-firewall` 只打印时的全文。
pub fn open_firewall_preview(port: u16, program: &Path, remote: &RemoteIp) -> String {
    let scope = if remote.is_local_subnet() { format!("本网段（{remote}）") } else { format!(" {remote}") };
    format!(
        "（只打印，没执行）要在「以管理员身份运行」的窗口里跑的是：\n{}\n{}\n\n对方地址只放{scope}；要换网段用 --remote-ip <网段>。\n{APPLY_HINT}（会弹 UAC）。",
        netsh_delete_rule_line(),
        netsh_command_line_scoped(port, program, remote)
    )
}

/// `install-autostart` 只打印时的全文。
pub fn install_autostart_preview(cfg: &AgentConfig, program: &Path, listen_explicit: bool, user: &str) -> String {
    let xml = task_xml(TaskKind::Logon, user, program, &task_args(cfg, listen_explicit), &cfg.root);
    format!(
        "（只打印，没执行）登录自启：{user} 登录时起代理，之后每 5 分钟看一次，不在就再起；不提权。\n\
         要在普通（不提权）的 Windows PowerShell 窗口里、用平时起停服务的那个账户跑的是：\n{}\n\n\
         - 建不了任务计划时退到「启动」文件夹的快捷方式：只在登录时起一次，没有每 5 分钟的检查。\n\
         - 已经装了开机自启（提权建的）就不动它：先 uninstall-autostart --apply 卸掉再装。\n\n{APPLY_HINT}。",
        autostart_script(&xml).trim_end()
    )
}

/// `uninstall-autostart` 只打印时的全文。
pub fn uninstall_autostart_preview() -> String {
    format!(
        "（只打印，没执行）要在普通的 Windows PowerShell 窗口里跑的是：\n{}\n\n\
         开机自启的任务计划是提权建的，普通账户删不了：这时 --apply 会弹 UAC，提权再删（快捷方式照删）。\n{APPLY_HINT}。",
        uninstall_autostart_script().trim_end()
    )
}

/// `install-boot-start` 只打印时的全文：要做的事、要在管理员窗口里跑的脚本、要注意的几件事、路径检查的结果。
pub fn install_boot_start_preview(script: &str, user: &str, store_password: bool, warnings: &[String]) -> String {
    let account = if store_password {
        "存密码：执行时弹系统凭据框输入，密码交给系统保管，不经过这个程序"
    } else {
        "不存密码：开机时起的代理没有网络凭据，碰不到网络共享"
    };
    let mut notes = vec![
        "要管理员确认一次：--apply 时会弹 UAC。".to_string(),
        format!("会换掉登录自启（同名任务「{TASK_NAME}」），并删掉启动文件夹里登录自启的快捷方式。"),
    ];
    if store_password {
        notes.push("账户改了密码以后，要再装一次。".into());
    } else {
        notes.push("这个账户要有「作为批处理作业登录」的权限；没有的话试跑会报出来，怎么开见安装说明。".into());
        notes.push("工程文件夹、E3D 根目录、数据在网络共享上时，改用 --store-password。".into());
    }
    notes.push("试跑结果是 0 或 267009 就是成了：0 是已经有代理在跑、试跑的那个安静地退了；267009 是任务起的代理正在跑。".into());
    let mut s = format!(
        "（只打印，没执行）开机自启：开机就起代理，不用登录；装好时也起一次（就是试跑），之后每 5 分钟看一次，不在就再起。\n\
         账户：{user}，{account}。\n\
         要在「以管理员身份运行」的 Windows PowerShell 窗口里跑的是：\n{}\n\n注意：\n",
        script.trim_end()
    );
    for n in notes {
        s.push_str(&format!("- {n}\n"));
    }
    if !warnings.is_empty() {
        s.push_str("\n路径检查：开机时没有登录会话，开机起的代理可能碰不到下面这些：\n");
        for w in warnings {
            s.push_str(&format!("- {w}\n"));
        }
        s.push_str("网络共享（\\\\ 开头）要用 --store-password；映射的网络盘的盘符开机时根本没有（存密码也一样）：安装根要放到本机盘上，stack.toml 里的改写成 \\\\服务器\\共享\\… 的写法。\n");
    }
    s.push_str(&format!("\n{APPLY_HINT}（会弹 UAC）。"));
    s
}

/// `open-firewall` 子命令：缺省打印，`apply` 时提权执行。回进程退出码：0 = 打印了或做成了；1 = 没做成（原文已打出来）。
pub fn open_firewall(port: u16, program: &Path, remote: &RemoteIp, apply: bool) -> i32 {
    #[cfg(not(windows))]
    {
        let _ = program;
        let scope = if remote.is_local_subnet() { "<本网段，例如 192.168.1.0/24>".to_string() } else { remote.to_string() };
        let cmd = format!("sudo ufw allow from {scope} to any port {port} proto tcp comment 'AIOS deploy-dash-agent'");
        if !apply {
            println!("（只打印，没执行）Linux 防火墙放行参考命令（按发行版选用 ufw 或 firewalld）：\n{cmd}");
            return 0;
        }
        println!("Linux 防火墙策略因发行版（ufw / firewalld / nftables）不同，请管理员核对网段后手工执行：\n{cmd}");
        return 1;
    }
    #[cfg(windows)]
    print_or_apply(apply, || open_firewall_preview(port, program, remote), || execute_open_firewall_scoped(port, program, remote))
}

/// `install-autostart` 子命令：缺省打印，`apply` 时执行（不提权，建不了任务计划时退到启动文件夹的快捷方式）。退出码同上。
pub fn install_autostart(cfg: &AgentConfig, program: &Path, listen_explicit: bool, apply: bool) -> i32 {
    #[cfg(not(windows))]
    {
        return install_boot_start(cfg, program, listen_explicit, false, apply);
    }
    #[cfg(windows)]
    {
        let Some(user) = crate::sys::current_user() else {
            println!("取不到当前账户名，登录自启没法装");
            return 1;
        };
        print_or_apply(
            apply,
            || install_autostart_preview(cfg, program, listen_explicit, &user),
            || execute_install_autostart(cfg, program, listen_explicit, &user),
        )
    }
}

// 在最终执行（包括 UAC 提权后）再次核对同名任务，拒绝覆盖其它安装。
fn guard_task(root:&Path)->String{
    format!(r#"$ErrorActionPreference='Stop'
$expected=[IO.Path]::GetFullPath({}).TrimEnd('\')
$s=New-Object -ComObject Schedule.Service
$s.Connect()
$old=$null
try {{$old=$s.GetFolder('\').GetTask({})}} catch {{
 $e=$_.Exception
 while($e.InnerException){{$e=$e.InnerException}}
 if ($e.HResult -ne -2147024894){{throw}}
}}
if ($old){{
 $a=$old.Definition.Actions.Item(1)
 if ($old.Definition.Actions.Count -ne 1 -or !$a.WorkingDirectory -or [IO.Path]::GetFullPath($a.WorkingDirectory).TrimEnd('\') -ne $expected -or [IO.Path]::GetFileName($a.Path) -notin 'deploy-dash.exe','deploy-dash-agent.exe' -or $a.Arguments -notmatch '^--agent\s+--root\s+(?:"([^"]+)"|(\S+))(?:\s+--listen\s+\S+)?(?:\s+--quiet-if-running)?$' -or [IO.Path]::GetFullPath(($Matches[1]+$Matches[2])).TrimEnd('\') -ne $expected){{throw '同名任务属于另一安装或无法核对，拒绝修改'}}
}}
"#,ps_quote(&root.display().to_string()),ps_quote(TASK_NAME))
}

pub fn execute_install_autostart(cfg: &AgentConfig, program: &Path, listen_explicit: bool, user: &str) -> Outcome {
    let task=crate::boot::inspect(&cfg.root, program);
    if !task.can_register(){return Outcome::Failed("请先核对同名任务与快捷方式的归属".into())}
    let script = guard_task(&cfg.root)+&autostart_script(&task_xml(TaskKind::Logon, user, program, &task_args(cfg, listen_explicit), &cfg.root));
    let reason = match windows_powershell_command(&script).output() {
        Ok(o) => match autostart_result(o.status.code(), &token::decode_console(&o.stdout), &token::decode_console(&o.stderr)) {
            Ok(outcome) => return outcome,
            Err(reason) => reason,
        },
        Err(e) => format!("起不了 PowerShell：{e}"),
    };
    if !crate::boot::inspect(&cfg.root,program).can_register() {
        return Outcome::Failed("任务归属不明确，未创建快捷方式".into());
    }
    let shortcut = execute_powershell(&startup_shortcut_script(program, &agent_args(cfg, listen_explicit), &cfg.root));
    shortcut_fallback(&reason, shortcut, script)
}

/// 登录自启那段脚本跑完以后：成了；提权建的同名任务挡着（照实说，不退到快捷方式）；别的失败由调用方退到快捷方式（`Err` 里是原因）。
fn autostart_result(code: Option<i32>, stdout: &str, stderr: &str) -> Result<Outcome, String> {
    match code {
        Some(0) => Ok(Outcome::Done(stdout.trim().to_string())),
        Some(BOOT_TASK_IN_THE_WAY) => Ok(Outcome::Failed(stdout.trim().to_string())),
        code => Err(format!("退出码 {}：{}{}", code.map_or_else(|| "没有".to_string(), |c| c.to_string()), stdout.trim(), stderr.trim())),
    }
}

/// 任务计划建不了（`reason`）、退到启动文件夹的快捷方式以后的结论。快捷方式也没成时交回建任务计划的 `script`。
fn shortcut_fallback(reason: &str, shortcut: Outcome, script: String) -> Outcome {
    match shortcut {
        Outcome::Done(msg) => Outcome::Done(format!(
            "任务计划建不了（{reason}），退到了启动文件夹的快捷方式：{msg}\n快捷方式只在登录时起一次代理，没有每 5 分钟的检查。"
        )),
        Outcome::Manual { reason: s_reason, .. } | Outcome::Failed(s_reason) => Outcome::Manual {
            reason: format!("任务计划建不了（{reason}），退到启动文件夹的快捷方式也没成：{s_reason}"),
            command: script,
        },
    }
}

/// `uninstall-autostart` 子命令：缺省打印，`apply` 时执行（任务计划拒绝访问时提权再删，会弹 UAC）。退出码同上。
pub fn uninstall_autostart(apply: bool) -> i32 {
    #[cfg(not(windows))]
    {
        return print_or_apply(apply, linux_uninstall_autostart_preview, execute_linux_uninstall_autostart);
    }
    #[cfg(windows)]
    {
        let Ok(exe) = std::env::current_exe() else {return 1};
        let Some(root) = exe.parent() else {return 1};
        uninstall_for_root(root,&exe,apply)
    }
}

/// 按原安装根核对，禁止卸掉另一套安装的任务。
pub fn uninstall_for_root(root:&Path,exe:&Path,apply:bool)->i32{
    if !cfg!(windows){return uninstall_autostart(apply)}
    let guard=guard_task(root);
    if !apply{println!("{}\\n{}",guard,uninstall_autostart_preview());return 0}
    let task=crate::boot::inspect(root,exe);
    if !task.can_register(){println!("无法确认任务或快捷方式归属，请在原安装根核对后操作");return 1}
    let rc=print_or_apply(true,String::new,||remove_for_root(&guard));
    if rc==0 {
        let path=crate::boot::gui(root,"boot-install.json");
        if let Err(e)=std::fs::remove_file(path) {
            if e.kind()!=std::io::ErrorKind::NotFound {println!("任务已删除，但清理本地策略失败：{e}");return 1}
        }
    }
    rc
}

fn remove_for_root(guard:&str) -> Outcome {
    let script = guard.to_string()+&uninstall_autostart_script();
    let o = match windows_powershell_command(&script).output() {
        Ok(o) => o,
        Err(e) => return Outcome::Manual { reason: format!("起不了 PowerShell：{e}"), command: script },
    };
    let said = token::decode_console(&o.stdout).trim().to_string();
    match o.status.code() {
        Some(0) => Outcome::Done(said),
        Some(TASK_NEEDS_ELEVATION) => {
            let elevated = guard.to_string()+&unregister_task_script();
            match run_elevated(REMOVING_TASK, &elevated) {
                Ok((code, lines, launcher_out)) => elevated_uninstall_outcome(code, &said, &lines, &launcher_out, &elevated),
                Err(e) => elevated_uninstall_outcome(None, &said, &format!("起不了 PowerShell：{e}"), "", &elevated),
            }
        }
        code => Outcome::Manual {
            reason: format!(
                "没删成（退出码 {}）：{said}{}",
                code.map_or_else(|| "没有".to_string(), |c| c.to_string()),
                token::decode_console(&o.stderr).trim()
            ),
            command: script,
        },
    }
}

/// 提权删任务计划以后的结论（`code`、`lines`、`launcher_out` 同 [`boot_start_outcome`]）；`already` 是不提权那一步已经做了的。
fn elevated_uninstall_outcome(code: Option<i32>, already: &str, lines: &str, launcher_out: &str, script: &str) -> Outcome {
    let already = if already.is_empty() { String::new() } else { format!("{already}\n") };
    let manual = |why: String| Outcome::Manual {
        reason: format!("{already}{why}。可以在「以管理员身份运行」的 Windows PowerShell 窗口里跑下面这段"),
        command: script.to_string(),
    };
    let said: Vec<&str> = lines.lines().chain(launcher_out.lines()).map(str::trim).filter(|l| !l.is_empty()).collect();
    match code {
        Some(0) => Outcome::Done(format!("{already}{}", said.join("\n"))),
        Some(1223) => manual("任务计划是提权建的，删它要管理员；UAC 里选了「否」，它还在".into()),
        code => {
            let code = code.map_or_else(|| "没有".to_string(), |c| c.to_string());
            let what = if said.is_empty() { "提权那边什么也没写回".to_string() } else { said.join("；") };
            manual(format!("提权删任务计划没成（退出码 {code}）：{what}"))
        }
    }
}

/// `install-boot-start` 子命令：缺省打印，`apply` 时执行。退出码同上。账户名、启动文件夹在这里（提权之前）取。
pub fn install_boot_start(cfg: &AgentConfig, program: &Path, listen_explicit: bool, store_password: bool, apply: bool) -> i32 {
    #[cfg(windows)]
    if apply && !crate::boot::inspect(&cfg.root,program).can_register() {
        println!("原任务或登录快捷方式的归属无法确认，未更改自启动");
        return 1;
    }
    let user = crate::sys::current_user().unwrap_or_else(|| if cfg!(windows) { String::new() } else { "root".into() });
    if user.is_empty() {
        println!("取不到当前账户名，开机自启没法装");
        return 1;
    }
    #[cfg(not(windows))]
    {
        let _ = store_password;
        let args = agent_args(cfg, listen_explicit);
        let agent_unit = systemd_agent_unit(&user, program, &args, &cfg.root);
        let stack_unit = systemd_stack_unit_template(&user, &cfg.root);
        return print_or_apply(
            apply,
            || linux_install_boot_start_preview(&agent_unit, &stack_unit, &user),
            || execute_linux_install_boot_start(&agent_unit),
        );
    }
    #[cfg(windows)]
    {
        let stack_toml = std::fs::read_to_string(cfg.stack_toml_path()).ok();
        let warnings = boot_path_warnings(&cfg.root, stack_toml.as_deref(), &crate::sys::is_network_drive);
        let xml = task_xml(TaskKind::Boot { store_password }, &user, program, &task_args(cfg, listen_explicit), &cfg.root);
        let script = guard_task(&cfg.root)+&boot_start_script(&xml, &user, store_password, startup_shortcut().as_deref());
        print_or_apply(
            apply,
            || install_boot_start_preview(&script, &user, store_password, &warnings),
            || {
                for w in &warnings {
                    println!("路径检查：{w}");
                }
                execute_install_boot_start(&script)
            },
        )
    }
}

/// systemd `ExecStart=` / `WorkingDirectory=` 参数转义：含空白、引号或反斜杠时加双引号并转义。
pub fn systemd_quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| c.is_whitespace() || matches!(c, '"' | '\\' | '$')) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    for c in arg.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '$' => out.push_str("$$"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Linux 上监控面板代理的 `systemd` 服务单元全文（`Type=simple`，异常退出 5 秒自动拉起）。
pub fn systemd_agent_unit(user: &str, program: &Path, args: &[String], workdir: &Path) -> String {
    let mut cmd_parts = vec![systemd_quote(&program.display().to_string())];
    cmd_parts.extend(args.iter().map(|a| systemd_quote(a)));
    format!(
        "[Unit]\n\
         Description=AIOS 部署监控面板代理 ({TASK_NAME})\n\
         After=network-online.target\n\
         Wants=network-online.target\n\n\
         [Service]\n\
         Type=simple\n\
         User={user}\n\
         WorkingDirectory={wd}\n\
         ExecStart={exec}\n\
         Restart=always\n\
         RestartSec=5\n\n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        user = user.trim(),
        wd = systemd_quote(&workdir.display().to_string()),
        exec = cmd_parts.join(" "),
    )
}

/// 站点服务开机自动运行 `stack.sh up -NoInit` 的配套 `systemd` 单元模板（预览供管理员按需启用）。
pub fn systemd_stack_unit_template(user: &str, root: &Path) -> String {
    let r = root.display().to_string().replace('\\', "/");
    let r_trimmed = r.trim_end_matches('/');
    let base = if r_trimmed.is_empty() { "/" } else { r_trimmed };
    let script = format!("{base}/stack.sh");
    let cfg = format!("{base}/stack.toml");
    format!(
        "[Unit]\n\
         Description=AIOS 离线部署栈服务 ({r})\n\
         After=network-online.target\n\
         Wants=network-online.target\n\n\
         [Service]\n\
         Type=oneshot\n\
         RemainAfterExit=yes\n\
         User={user}\n\
         WorkingDirectory={wd}\n\
         ExecStart=/bin/bash {script} up -NoInit -Config {cfg}\n\
         ExecStop=/bin/bash {script} down -Config {cfg}\n\
         TimeoutStartSec=600\n\
         TimeoutStopSec=120\n\n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        r = r,
        user = user.trim(),
        wd = systemd_quote(&r),
        script = systemd_quote(&script),
        cfg = systemd_quote(&cfg),
    )
}

pub fn linux_install_boot_start_preview(agent_unit: &str, stack_unit: &str, user: &str) -> String {
    format!(
        "（只打印，没执行）Linux 开机自启：写入 /etc/systemd/system/{SYSTEMD_AGENT_UNIT} 并启用，开机自动以账户 {user} 启动面板代理（异常退出 5 秒自动重启）。\n\n\
         ─── /etc/systemd/system/{SYSTEMD_AGENT_UNIT} ───\n\
         {agent_unit}\n\
         将执行：\n\
         sudo systemctl daemon-reload && sudo systemctl enable --now {SYSTEMD_AGENT_UNIT}\n\n\
         ─── 可选：若还需站点三件套随开机自动拉起，可另存 /etc/systemd/system/{SYSTEMD_STACK_UNIT} ───\n\
         {stack_unit}\n\
         {APPLY_HINT}（需 root 权限写入 /etc/systemd/system）。"
    )
}

pub fn linux_uninstall_autostart_preview() -> String {
    format!(
        "（只打印，没执行）卸载 Linux 开机自启单元 /etc/systemd/system/{SYSTEMD_AGENT_UNIT}：\n\
         sudo systemctl disable --now {SYSTEMD_AGENT_UNIT}\n\
         sudo rm -f /etc/systemd/system/{SYSTEMD_AGENT_UNIT}\n\
         sudo systemctl daemon-reload\n\n\
         {APPLY_HINT}（需 root 权限）。"
    )
}

#[cfg(not(windows))]
fn linux_systemd_unit_dir() -> PathBuf {
    std::env::var_os("DEPLOY_AGENT_SYSTEMD_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/etc/systemd/system"))
}

#[cfg(not(windows))]
pub fn execute_linux_install_boot_start(agent_unit: &str) -> Outcome {
    let unit_dir = linux_systemd_unit_dir();
    let unit_path = unit_dir.join(SYSTEMD_AGENT_UNIT);
    let manual_cmd = format!(
        "sudo tee {} >/dev/null <<'UNIT'\n{agent_unit}UNIT\nsudo systemctl daemon-reload && sudo systemctl enable --now {SYSTEMD_AGENT_UNIT}",
        unit_path.display()
    );
    if let Err(e) = std::fs::create_dir_all(&unit_dir).and_then(|()| std::fs::write(&unit_path, agent_unit)) {
        return Outcome::Manual {
            reason: format!("写不了 {}（{e}）。请用 root 或 sudo 执行下面这段命令", unit_path.display()),
            command: manual_cmd,
        };
    }
    if std::env::var_os("DEPLOY_AGENT_SYSTEMD_NO_SYSTEMCTL").is_some() {
        return Outcome::Done(format!("已写入单元文件 {}（测试模式跳过 systemctl）", unit_path.display()));
    }
    for args in [&["daemon-reload"][..], &["enable", "--now", SYSTEMD_AGENT_UNIT][..]] {
        match Command::new("systemctl").args(args).output() {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                return Outcome::Manual {
                    reason: format!(
                        "单元已写入 {}，但 systemctl {} 退出码 {:?}：{}",
                        unit_path.display(),
                        args.join(" "),
                        o.status.code(),
                        String::from_utf8_lossy(&o.stderr).trim()
                    ),
                    command: manual_cmd,
                };
            }
            Err(e) => {
                return Outcome::Manual {
                    reason: format!("单元已写入 {}，但调不了 systemctl（{e}）", unit_path.display()),
                    command: manual_cmd,
                };
            }
        }
    }
    Outcome::Done(format!("已安装并启用 systemd 开机自启单元：{}", unit_path.display()))
}

#[cfg(not(windows))]
pub fn execute_linux_uninstall_autostart() -> Outcome {
    let unit_dir = linux_systemd_unit_dir();
    let unit_path = unit_dir.join(SYSTEMD_AGENT_UNIT);
    let manual_cmd = format!(
        "sudo systemctl disable --now {SYSTEMD_AGENT_UNIT}\nsudo rm -f {}\nsudo systemctl daemon-reload",
        unit_path.display()
    );
    if !unit_path.exists() {
        return Outcome::Failed(format!("没有找到已安装的开机自启单元：{}", unit_path.display()));
    }
    if std::env::var_os("DEPLOY_AGENT_SYSTEMD_NO_SYSTEMCTL").is_none() {
        let _ = Command::new("systemctl").args(["disable", "--now", SYSTEMD_AGENT_UNIT]).output();
    }
    if let Err(e) = std::fs::remove_file(&unit_path) {
        return Outcome::Manual {
            reason: format!("删不掉 {}（{e}）。请用 root 或 sudo 执行下面这段命令", unit_path.display()),
            command: manual_cmd,
        };
    }
    if std::env::var_os("DEPLOY_AGENT_SYSTEMD_NO_SYSTEMCTL").is_none() {
        let _ = Command::new("systemctl").arg("daemon-reload").output();
    }
    Outcome::Done(format!("已停用并移除 systemd 开机自启单元：{}", unit_path.display()))
}

/// 真去装开机自启：提权跑 `script`（会弹 UAC），结论见 [`boot_start_outcome`]。
pub fn execute_install_boot_start(script: &str) -> Outcome {
    match run_elevated(INSTALLING_BOOT_START, script) {
        Ok((code, lines, launcher_out)) => boot_start_outcome(code, &lines, &launcher_out, script),
        Err(e) => Outcome::Manual { reason: format!("起不了 PowerShell：{e}"), command: script.to_string() },
    }
}

/// 提权窗口里先说的那句。
const INSTALLING_BOOT_START: &str = "正在装开机自启：注册任务计划、试跑一次，最多十几秒……";
const REMOVING_TASK: &str = "正在删任务计划（开机自启是提权建的，普通账户删不了）……";

/// 提权跑 `script`（会弹 UAC），输出经临时文件读回：启动脚本的退出码、提权那边写回的输出、启动脚本自己的输出。
fn run_elevated(doing: &str, script: &str) -> std::io::Result<(Option<i32>, String, String)> {
    let result = std::env::temp_dir().join(format!("deploy-agent-elevated-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&result);
    let out = windows_powershell_command(&elevated_launcher(doing, script, &result)).output();
    let lines = std::fs::read(&result).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let _ = std::fs::remove_file(&result);
    out.map(|o| (o.status.code(), lines, token::decode_console(&o.stdout)))
}

fn print_or_apply(apply: bool, preview: impl FnOnce() -> String, execute: impl FnOnce() -> Outcome) -> i32 {
    if !apply {
        println!("{}", preview());
        return 0;
    }
    match execute() {
        Outcome::Done(msg) => {
            println!("{msg}");
            0
        }
        Outcome::Manual { reason, command } => {
            println!("{reason}\n\n{command}");
            1
        }
        Outcome::Failed(msg) => {
            println!("{msg}");
            1
        }
    }
}

// ───────────────────────── 令牌 ─────────────────────────

/// `show-token`：在服务器本机显示一次给管理员抄。没有令牌文件就生成一个。
pub fn show_token(cfg: &AgentConfig) -> anyhow::Result<Token> {
    let (t, _, _) = token::ensure(&cfg.token_path(), cfg.protect_token_file)?;
    Ok(t)
}

/// `rotate-token`：换一个；在跑的代理看到文件变了马上用新的，旧令牌的客户端会收到 401。
pub fn rotate_token(cfg: &AgentConfig) -> anyhow::Result<Token> {
    token::rotate(&cfg.token_path(), cfg.protect_token_file)
}

// ───────────────────────── 站点分享链接编解码（Spec 040，与 Web 端同构） ─────────────────────────

const B64URL_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SiteShareItem {
    pub base: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub token: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SiteSharePayload {
    pub v: u32,
    pub sites: Vec<SiteShareItem>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub active: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalShareOutput {
    pub base: String,
    pub name: String,
    pub with_token: bool,
    pub code: String,
    pub client_link: String,
    pub loopback_listen_warn: Option<String>,
}

pub fn b64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i];
        let b1 = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
        let b2 = if i + 2 < bytes.len() { bytes[i + 2] } else { 0 };
        out.push(B64URL_ALPHABET[(b0 >> 2) as usize] as char);
        out.push(B64URL_ALPHABET[(((b0 & 3) << 4) | (b1 >> 4)) as usize] as char);
        if i + 1 < bytes.len() {
            out.push(B64URL_ALPHABET[(((b1 & 15) << 2) | (b2 >> 6)) as usize] as char);
        }
        if i + 2 < bytes.len() {
            out.push(B64URL_ALPHABET[(b2 & 63) as usize] as char);
        }
        i += 3;
    }
    out
}

pub fn b64url_decode(raw: &str) -> Result<Vec<u8>, String> {
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            _ => c,
        })
        .collect::<String>()
        .trim_end_matches('=')
        .to_string();
    if clean.is_empty() || clean.len() % 4 == 1 {
        return Err("编码长度无效".into());
    }
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for ch in clean.bytes() {
        let val = B64URL_ALPHABET
            .iter()
            .position(|&b| b == ch)
            .ok_or_else(|| "包含非法 Base64URL 字符".to_string())? as u32;
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 将任意合法站点地址规范化为 `(origin, store_address, port)`。
/// `store_address` 对齐 `deploy-dash` 的 `client_store::ServerEntry.address`（http 存裸 host，https 保留 `https://host`）。
pub fn normalize_share_endpoint(raw: &str) -> Result<(String, String, u16), String> {
    let s = raw.trim().trim_end_matches('/');
    if s.is_empty() || s.starts_with("//") || s.contains('\\') {
        return Err(format!("无效或不安全的服务器地址：{raw}"));
    }
    let lower = s.to_ascii_lowercase();
    let (scheme, rest, had_scheme) = if let Some( idx ) = lower.find("://") {
        let sch = &lower[..idx];
        if sch != "http" && sch != "https" {
            return Err(format!("不支持的协议 {sch}://（仅允许 http / https）"));
        }
        (sch, &s[idx + 3..], true)
    } else if s.contains(':') && !s.starts_with('[') && s.split_once(':').is_some_and(|(_, r)| r.parse::<u16>().is_err()) {
        return Err(format!("不支持的地址协议或格式：{raw}"));
    } else {
        ("http", s, false)
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(format!("无效的主机地址：{raw}"));
    }
    let (host, port_opt) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((ipv6, rem)) = after_bracket.split_once(']') else {
            return Err(format!("IPv6 地址缺少右括号：{raw}"));
        };
        if ipv6.is_empty() {
            return Err(format!("空 IPv6 地址：{raw}"));
        }
        let port = if let Some(p_str) = rem.strip_prefix(':') {
            let p: u16 = p_str.parse().map_err(|_| format!("端口号无效：{p_str}"))?;
            if p == 0 {
                return Err("端口号不能为 0".into());
            }
            Some(p)
        } else if rem.is_empty() {
            None
        } else {
            return Err(format!("IPv6 地址后缀无效：{raw}"));
        };
        (format!("[{ipv6}]"), port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let p: u16 = p_str.parse().map_err(|_| format!("端口号无效：{p_str}"))?;
        if p == 0 || h.is_empty() {
            return Err(format!("主机或端口无效：{raw}"));
        }
        (h.to_ascii_lowercase(), Some(p))
    } else {
        (authority.to_ascii_lowercase(), None)
    };
    if host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("主机名包含空白或控制字符：{raw}"));
    }
    let default_scheme_port = if scheme == "https" { 443 } else { 80 };
    let port = match port_opt {
        Some(p) => p,
        None if !had_scheme => 8600,
        None => default_scheme_port,
    };
    let origin = if port == default_scheme_port {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}:{port}")
    };
    let bare_host = host.trim_start_matches('[').trim_end_matches(']');
    let store_address = if scheme == "https" {
        format!("https://{bare_host}")
    } else {
        bare_host.to_string()
    };
    Ok((origin, store_address, port))
}

pub fn encode_share_bundle(sites: &[SiteShareItem], with_token: bool, client_origin: &str) -> Result<(String, String), String> {
    let (client_orig, _, _) = normalize_share_endpoint(if client_origin.trim().is_empty() { "http://127.0.0.1:8600" } else { client_origin })?;
    let mut clean = Vec::new();
    for s in sites {
        let (origin, _, _) = normalize_share_endpoint(&s.base)?;
        if clean.iter().any(|x: &SiteShareItem| x.base == origin) {
            continue;
        }
        clean.push(SiteShareItem {
            base: origin,
            name: s.name.trim().chars().take(64).collect(),
            note: s.note.trim().chars().take(120).collect(),
            token: if with_token { s.token.trim().to_string() } else { String::new() },
        });
        if clean.len() >= 50 {
            break;
        }
    }
    if clean.is_empty() {
        return Err("至少需要 1 台有效站点".into());
    }
    let active = clean[0].base.clone();
    let payload = SiteSharePayload { v: 1, sites: clean, active };
    let json_bytes = serde_json::to_vec(&payload).map_err(|e| format!("序列化分享配置失败：{e}"))?;
    let b64 = b64url_encode(&json_bytes);
    Ok((format!("aios-site://{b64}"), format!("{client_orig}/#import={b64}")))
}

fn normalize_parsed_items(raw_items: Vec<SiteShareItem>) -> Result<Vec<SiteShareItem>, String> {
    let mut out = Vec::new();
    for it in raw_items {
        let (origin, _, _) = normalize_share_endpoint(&it.base)?;
        if out.iter().any(|x: &SiteShareItem| x.base == origin) {
            continue;
        }
        out.push(SiteShareItem {
            base: origin,
            name: it.name.trim().chars().take(64).collect(),
            note: it.note.trim().chars().take(120).collect(),
            token: it.token.trim().to_string(),
        });
        if out.len() >= 50 {
            break;
        }
    }
    if out.is_empty() {
        return Err("未解析到任何有效服务器站点".into());
    }
    Ok(out)
}

fn decode_share_json(json_str: &str) -> Result<Vec<SiteShareItem>, String> {
    let trimmed = json_str.trim();
    if trimmed.starts_with('[') {
        let arr: Vec<SiteShareItem> = serde_json::from_str(trimmed).map_err(|e| format!("解析站点数组失败：{e}"))?;
        return normalize_parsed_items(arr);
    }
    let bundle: SiteSharePayload = serde_json::from_str(trimmed).map_err(|e| format!("解析分享载荷失败：{e}"))?;
    if bundle.v != 0 && bundle.v != 1 {
        return Err(format!("不支持的分享协议版本 v={}（当前支持 1）", bundle.v));
    }
    normalize_parsed_items(bundle.sites)
}

pub fn parse_share_input(raw: &str) -> Result<Vec<SiteShareItem>, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("分享链接或口令为空".into());
    }
    if text.len() > 65536 {
        return Err("分享内容超过 64 KB 上限".into());
    }
    if let Some(rest) = text.strip_prefix("aios-site://").or_else(|| text.strip_prefix("AIOS-SITE://")) {
        let b64 = rest.strip_prefix("import/").or_else(|| rest.strip_prefix("import")).unwrap_or(rest).trim();
        let bytes = b64url_decode(b64)?;
        let s = std::str::from_utf8(&bytes).map_err(|_| "分享口令不是合法的 UTF-8 文本".to_string())?;
        return decode_share_json(s);
    }
    if !text.contains('\n')
        && let Some((before_hash, hash_body)) = text.split_once('#')
    {
        let mut import_val = None;
        let mut token_val = None;
        let mut name_val = String::new();
        for pair in hash_body.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            match k {
                "import" => import_val = Some(percent_decode(v)),
                "token" => token_val = Some(percent_decode(v)),
                "name" => name_val = percent_decode(v),
                _ => {}
            }
        }
        if let Some(b64) = import_val {
            let bytes = b64url_decode(b64.trim())?;
            let s = std::str::from_utf8(&bytes).map_err(|_| "分享链接载荷不是合法 UTF-8".to_string())?;
            return decode_share_json(s);
        }
        if let Some(tok) = token_val
            && !tok.trim().is_empty()
        {
            let (origin, _, _) = normalize_share_endpoint(before_hash)?;
            return Ok(vec![SiteShareItem {
                base: origin,
                name: name_val.trim().chars().take(64).collect(),
                note: String::new(),
                token: tok.trim().to_string(),
            }]);
        }
    }
    if text.starts_with('{') || text.starts_with('[') {
        return decode_share_json(text);
    }
    let mut items = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let (origin, _, _) = normalize_share_endpoint(parts[0])?;
        let tok = parts.get(1).copied().unwrap_or("").trim().to_string();
        let name = if parts.len() > 2 { parts[2..].join(" ") } else { String::new() };
        items.push(SiteShareItem { base: origin, name, note: String::new(), token: tok });
    }
    normalize_parsed_items(items)
}

fn read_stack_site_name(root: &Path) -> String {
    if let Ok(text) = std::fs::read_to_string(root.join("stack.toml")) {
        let mut in_stack = false;
        for raw in text.lines() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                in_stack = line == "[stack]";
                continue;
            }
            if in_stack
                && let Some((k, v)) = line.split_once('=')
                && k.trim() == "name"
            {
                let val = v.trim().trim_matches('"').trim_matches('\'').trim();
                if !val.is_empty() {
                    return val.to_string();
                }
            }
        }
    }
    root.file_name().and_then(|n| n.to_str()).unwrap_or("remote-site").to_string()
}

pub fn build_local_share_output(cfg: &AgentConfig, explicit_listen: Option<&str>, include_token: bool) -> anyhow::Result<LocalShareOutput> {
    let port = cfg.listen.port();
    let host_port = if let Some(exp) = explicit_listen.map(str::trim).filter(|s| !s.is_empty()) {
        let (orig, store_addr, p) = normalize_share_endpoint(exp).map_err(anyhow::Error::msg)?;
        if store_addr == "127.0.0.1" || store_addr == "0.0.0.0" || store_addr == "localhost" || store_addr == "::1" {
            anyhow::bail!("分享给客户机的地址不能是回环或未指定地址（{orig}），请传真实局域网地址如 --listen 192.168.1.20:{p}");
        }
        orig
    } else if !cfg.listen.ip().is_loopback() && !cfg.listen.ip().is_unspecified() {
        format!("http://{}", cfg.listen)
    } else {
        let ips = crate::server::detect_local_lan_ipv4s(cfg.listen);
        let Some(first_ip) = ips.first() else {
            anyhow::bail!("未能自动探测到本机局域网 IPv4，请通过 --listen <局域网IP:{port}> 指定客户机可达地址");
        };
        format!("http://{first_ip}:{port}")
    };
    let name = read_stack_site_name(&cfg.root);
    let tok = if include_token {
        show_token(cfg)?.expose().to_string()
    } else {
        String::new()
    };
    let item = SiteShareItem { base: host_port.clone(), name: name.clone(), note: String::new(), token: tok };
    let (code, client_link) = encode_share_bundle(&[item], include_token, "http://127.0.0.1:8600").map_err(anyhow::Error::msg)?;
    let loopback_listen_warn = cfg.listen.ip().is_loopback().then(|| {
        format!(
            "注意：当前代理配置监听为 {}（仅本机回环），客户机跨机访问前请以 --listen 0.0.0.0:{} 启动并放行防火墙。",
            cfg.listen, port
        )
    });
    Ok(LocalShareOutput {
        base: host_port,
        name,
        with_token: include_token,
        code,
        client_link,
        loopback_listen_warn,
    })
}

// ───────────────────────── 小工具 ─────────────────────────

/// PowerShell 单引号字符串（里面的 `'` 写两遍）。
pub fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Windows 命令行的一个参数（照 CommandLineToArgvW 的规矩：有空格、引号就加双引号，引号前的反斜杠加倍）。
pub fn win_quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

/// XML 里的文字（元素内容、属性值）：`&`、`<`、`>`、`"`、`'` 换成实体。
pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

fn windows_powershell() -> std::path::PathBuf {
    std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("C:\\Windows"))
        .join("System32\\WindowsPowerShell\\v1.0\\powershell.exe")
}

/// Windows PowerShell 5.1 跑一段脚本。去掉继承来的 PSModulePath：代理若是从 pwsh 7 里起的，
/// 5.1 会去加载 7 的模块（ScheduledTasks、Microsoft.PowerShell.Security…）而失败。
pub fn windows_powershell_command(script: &str) -> Command {
    let mut c = Command::new(windows_powershell());
    c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script]).env_remove("PSModulePath");
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn netsh_args_only_open_the_agent_port_for_domain_and_private() {
        let exe = PathBuf::from("D:\\<根>\\deploy dash\\deploy-dash.exe");
        let a = netsh_add_rule_args(8600, &exe);
        assert_eq!(a[..4], ["advfirewall", "firewall", "add", "rule"]);
        assert!(a.contains(&"dir=in".to_string()));
        assert!(a.contains(&"protocol=TCP".to_string()));
        assert!(a.contains(&"localport=8600".to_string()));
        assert!(a.contains(&"profile=domain,private".to_string()));
        assert!(a.contains(&"remoteip=localsubnet".to_string()), "缺省只放本网段");
        assert!(!a.iter().any(|x| x.contains("public") || x.contains("any")));
        let line = netsh_command_line(8600, &exe);
        assert_eq!(
            line,
            "netsh advfirewall firewall add rule name=\"AIOS 部署代理\" dir=in action=allow protocol=TCP localport=8600 program=\"D:\\<根>\\deploy dash\\deploy-dash.exe\" profile=domain,private remoteip=localsubnet enable=yes"
        );
        let lan = RemoteIp::parse("192.0.2.0/24, 198.51.100.7").unwrap();
        assert!(netsh_command_line_scoped(8600, &exe, &lan).ends_with(" profile=domain,private remoteip=192.0.2.0/24,198.51.100.7 enable=yes"));
    }

    #[test]
    fn elevation_script_quotes_for_powershell() {
        let s = elevated_netsh_script(8600, Path::new("D:\\it's\\deploy-dash.exe"));
        assert!(s.contains("-Verb RunAs"));
        assert!(s.contains("delete rule name=\"AIOS 部署代理\""), "重建前先删旧规则：{s}");
        assert!(s.contains("program=\"D:\\it''s\\deploy-dash.exe\""), "{s}");
        assert!(s.contains("remoteip=localsubnet"), "{s}");
        assert!(s.contains("exit 1223"));
    }

    #[test]
    fn startup_shortcut_script_quotes_paths_and_sets_minimized() {
        let cfg = AgentConfig::new("D:\\<根> 1");
        let args = agent_args(&cfg, false);
        let s = startup_shortcut_script(Path::new("D:\\it's\\deploy-dash.exe"), &args, &cfg.root);
        assert!(s.contains("GetFolderPath('Startup')"), "{s}");
        assert!(s.contains("AIOS 部署代理.lnk"), "{s}");
        assert!(s.contains("$sc.TargetPath = 'D:\\it''s\\deploy-dash.exe'"), "{s}");
        assert!(s.contains("$sc.WindowStyle = 7"), "{s}");
    }

    #[test]
    fn remote_ip_is_the_local_subnet_by_default_and_never_unlimited() {
        assert_eq!(RemoteIp::default().as_str(), "localsubnet");
        assert!(RemoteIp::default().is_local_subnet());
        let ok = |s: &str| RemoteIp::parse(s).unwrap_or_else(|e| panic!("{s}：{e}")).to_string();
        assert_eq!(ok(" LocalSubnet "), "localsubnet");
        assert_eq!(ok("192.0.2.0/24"), "192.0.2.0/24");
        assert_eq!(ok("192.0.2.10"), "192.0.2.10");
        assert_eq!(ok("192.0.2.10-192.0.2.20"), "192.0.2.10-192.0.2.20");
        assert_eq!(ok("10.0.0.0/8,localsubnet"), "10.0.0.0/8,localsubnet");
        assert_eq!(ok("2001:db8::/32"), "2001:db8::/32");
        assert_eq!(ok("fe80::/10"), "fe80::/10");
        let err = |s: &str| RemoteIp::parse(s).expect_err(s);
        for unlimited in ["any", "ANY", "*", "0.0.0.0/0", "::/0", "localsubnet,any"] {
            assert!(err(unlimited).contains("不限地址"), "{unlimited}");
        }
        for too_wide in ["10.0.0.0/7", "0.0.0.0-255.255.255.255", "10.0.0.0-11.0.0.0", "2000::/3"] {
            assert!(err(too_wide).contains("太宽"), "{too_wide}");
        }
        assert!(RemoteIp::parse("10.0.0.0-10.255.255.255").is_ok(), "正好一个 /8 的范围可以");
        for bad in ["", " ", "dns", "defaultgateway", "192.0.2.0/33", "192.0.2.0/255.255.255.0", "192.0.2.20-192.0.2.10", "192.0.2.1-2001:db8::1", "a.b", "192.0.2.0/24;calc", "192.0.2.0/24,"] {
            assert!(RemoteIp::parse(bad).is_err(), "{bad:?} 应当不收");
        }
    }

    #[test]
    fn nothing_runs_without_apply() {
        assert_eq!(wants_apply(false, false), Ok(false), "缺省只打印");
        assert_eq!(wants_apply(false, true), Ok(false), "--dry-run 是同义词");
        assert_eq!(wants_apply(true, false), Ok(true));
        assert!(wants_apply(true, true).is_err());
        assert_eq!(print_or_apply(false, || "预览".into(), || panic!("不带 --apply 不该执行")), 0);
        assert_eq!(print_or_apply(true, || panic!("--apply 不打预览"), || Outcome::Done("做成了".into())), 0);
        assert_eq!(print_or_apply(true, String::new, || Outcome::Manual { reason: "没做成".into(), command: "netsh …".into() }), 1);
        assert_eq!(print_or_apply(true, String::new, || Outcome::Failed("装上了，试跑不对".into())), 1);
        #[cfg(windows)]
        assert_eq!(
            install_boot_start(&AgentConfig::new(std::env::temp_dir().join("deploy-agent-boot-preview")), Path::new("D:\\x\\deploy-dash.exe"), false, false, false),
            0,
            "install-boot-start 不带 --apply 只打印"
        );
    }

    #[test]
    fn previews_print_the_command_and_the_apply_hint() {
        let exe = PathBuf::from("D:\\<面板目录>\\deploy-dash.exe");
        let fw = open_firewall_preview(8600, &exe, &RemoteIp::default());
        assert!(fw.contains(&netsh_command_line(8600, &exe)), "{fw}");
        assert!(fw.contains("本网段（localsubnet）") && fw.contains("--remote-ip") && fw.contains(APPLY_HINT), "{fw}");
        let lan = open_firewall_preview(8600, &exe, &RemoteIp::parse("192.0.2.0/24").unwrap());
        assert!(lan.contains("remoteip=192.0.2.0/24") && lan.contains("对方地址只放 192.0.2.0/24"), "{lan}");
        let cfg = AgentConfig::new("D:\\<根>");
        let auto = install_autostart_preview(&cfg, &exe, false, "PC\\ops");
        for want in [
            "PC\\ops 登录时起代理，之后每 5 分钟看一次",
            "不提权",
            "Register-ScheduledTask -TaskName $name -Xml",
            "<LogonTrigger>",
            "<RunLevel>LeastPrivilege</RunLevel>",
            "没有每 5 分钟的检查",
            "uninstall-autostart --apply",
            APPLY_HINT,
        ] {
            assert!(auto.contains(want), "缺 {want}：\n{auto}");
        }
        let un = uninstall_autostart_preview();
        assert!(un.contains("DeleteTask($name, 0)") && un.contains("UAC") && un.contains(APPLY_HINT), "{un}");
    }

    #[test]
    fn autostart_is_current_user_at_logon_without_elevation() {
        let cfg = AgentConfig::new("D:\\<根> 1");
        let args = agent_args(&cfg, false);
        assert_eq!(args, vec!["--agent", "--root", "D:\\<根> 1"]);
        let xml = task_xml(TaskKind::Logon, "PC\\ops", Path::new("D:\\<根> 1\\deploy-dash.exe"), &task_args(&cfg, false), &cfg.root);
        let s = autostart_script(&xml);
        for want in [
            "<LogonTrigger>",
            "<UserId>PC\\ops</UserId>",
            "<LogonType>InteractiveToken</LogonType>",
            "<RunLevel>LeastPrivilege</RunLevel>",
            "<Arguments>--agent --root &quot;D:\\&lt;根&gt; 1&quot; --quiet-if-running</Arguments>",
            "<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>",
            "$name = 'AIOS 部署代理'",
            "Register-ScheduledTask -TaskName $name -Xml '",
        ] {
            assert!(s.contains(want), "缺 {want}：\n{s}");
        }
        assert!(!s.contains("Highest") && !s.contains("runas") && !s.contains("<BootTrigger>"), "{s}");
        assert!(s.contains("$_.Type -eq 8") && s.contains(&format!("exit {BOOT_TASK_IN_THE_WAY}")), "提权建的开机型任务挡着时不动它：\n{s}");
        let u = uninstall_autostart_script();
        assert!(u.contains("$name = 'AIOS 部署代理'") && u.contains("DeleteTask($name, 0)") && u.contains("Remove-Item -LiteralPath $lnk"), "{u}");
        assert!(u.contains(&format!("if ($denied) {{ exit {TASK_NEEDS_ELEVATION} }}")), "{u}");
        let mut cfg2 = AgentConfig::new("D:\\r");
        cfg2.listen = "0.0.0.0:8600".parse().unwrap();
        assert_eq!(agent_args(&cfg2, true)[3..], ["--listen".to_string(), "0.0.0.0:8600".to_string()]);
    }

    #[test]
    fn task_xml_for_boot_with_and_without_password_and_for_logon() {
        let cfg = AgentConfig::new("D:\\<根> 1");
        let exe = Path::new("D:\\<根> 1\\deploy-dash.exe");
        let args = task_args(&cfg, false);
        assert_eq!(args, ["--agent", "--root", "D:\\<根> 1", "--quiet-if-running"]);
        let cases = [
            (TaskKind::Boot { store_password: false }, "<BootTrigger>", "<LogonType>S4U</LogonType>"),
            (TaskKind::Boot { store_password: true }, "<BootTrigger>", "<LogonType>Password</LogonType>"),
            (TaskKind::Logon, "<LogonTrigger>", "<LogonType>InteractiveToken</LogonType>"),
        ];
        for (kind, trigger, logon_type) in cases {
            let x = task_xml(kind, "PC\\ops", exe, &args, &cfg.root);
            for want in [
                "<Task version=\"1.2\" ",
                trigger,
                "<RegistrationTrigger>",
                "<Interval>PT5M</Interval>",
                "<StopAtDurationEnd>false</StopAtDurationEnd>",
                "<UserId>PC\\ops</UserId>",
                logon_type,
                "<RunLevel>LeastPrivilege</RunLevel>",
                "<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>",
                "<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>",
                "<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>",
                "<StartWhenAvailable>true</StartWhenAvailable>",
                "<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
                "<Priority>4</Priority>",
                "<Command>D:\\&lt;根&gt; 1\\deploy-dash.exe</Command>",
                "<Arguments>--agent --root &quot;D:\\&lt;根&gt; 1&quot; --quiet-if-running</Arguments>",
                "<WorkingDirectory>D:\\&lt;根&gt; 1</WorkingDirectory>",
            ] {
                assert!(x.contains(want), "{kind:?} 里没有 {want}：\n{x}");
            }
            assert_eq!(x.matches("<Interval>PT5M</Interval>").count(), 2, "两个触发器都每 5 分钟：\n{x}");
            assert!(!x.contains("<Duration>"), "重复不写时长就是不限：\n{x}");
            assert!(!x.contains("HighestAvailable"), "不提权：\n{x}");
        }
        let boot = task_xml(TaskKind::Boot { store_password: false }, "PC\\ops", exe, &args, &cfg.root);
        assert!(!boot.contains("LogonTrigger"), "{boot}");
        let logon = task_xml(TaskKind::Logon, "PC\\ops", exe, &args, &cfg.root);
        assert!(!logon.contains("BootTrigger"), "{logon}");
        assert!(logon.contains("<Enabled>true</Enabled>\r\n      <UserId>PC\\ops</UserId>\r\n    </LogonTrigger>"), "只在这个账户登录时：\n{logon}");
        let mut cfg2 = AgentConfig::new("D:\\r");
        cfg2.listen = "0.0.0.0:8600".parse().unwrap();
        assert_eq!(task_args(&cfg2, true)[3..], ["--listen", "0.0.0.0:8600", "--quiet-if-running"]);
    }

    #[test]
    fn task_xml_escapes_and_holds_no_password() {
        let args: Vec<String> = vec!["--root".into(), "D:\\say \"hi\" & 'bye'".into()];
        let x = task_xml(TaskKind::Boot { store_password: true }, "R&D\\o'neil", Path::new("D:\\a&b <c>\\deploy-dash.exe"), &args, Path::new("D:\\a&b <c>"));
        assert!(x.contains("<UserId>R&amp;D\\o&apos;neil</UserId>"), "{x}");
        assert!(x.contains("<Command>D:\\a&amp;b &lt;c&gt;\\deploy-dash.exe</Command>"), "{x}");
        assert!(x.contains("<Arguments>--root &quot;D:\\say \\&quot;hi\\&quot; &amp; &apos;bye&apos;&quot;</Arguments>"), "{x}");
        assert!(x.contains("<WorkingDirectory>D:\\a&amp;b &lt;c&gt;</WorkingDirectory>"), "{x}");
        let bare = ["&amp;", "&lt;", "&gt;", "&quot;", "&apos;"].iter().fold(x.clone(), |s, e| s.replace(e, ""));
        assert!(!bare.contains('&'), "每个 & 都是实体的开头：\n{x}");
        assert!(x.contains("<LogonType>Password</LogonType>") && !x.to_lowercase().contains("<password"), "XML 里没有密码：\n{x}");
        assert_eq!(xml_escape("a&b<c>\"d'"), "a&amp;b&lt;c&gt;&quot;d&apos;");
    }

    /// 交给任务计划程序自己的解析器（`ITaskDefinition.XmlText`，只解析、不注册）读一遍：元素名、顺序、取值写错了这里报错；
    /// 转义过的账户名、路径、参数读回来要和原文一样。
    #[cfg(windows)]
    #[test]
    fn task_scheduler_parses_the_xml_back() {
        let user = "R&D\\o'neil";
        let dir = Path::new("D:\\a&b <c> 'd'");
        let exe = dir.join("deploy-dash.exe");
        let args: Vec<String> = vec!["--agent".into(), "--root".into(), dir.display().to_string(), "--quiet-if-running".into()];
        let kinds = [TaskKind::Boot { store_password: false }, TaskKind::Boot { store_password: true }, TaskKind::Logon];
        let xmls = kinds.iter().map(|k| ps_quote(&task_xml(*k, user, &exe, &args, dir))).collect::<Vec<_>>().join(",\r\n");
        let script = format!(
            "$ErrorActionPreference = 'Stop'\r\n\
             $svc = New-Object -ComObject Schedule.Service\r\n\
             $svc.Connect()\r\n\
             $got = foreach ($x in @({xmls})) {{\r\n\
             \x20   $d = $svc.NewTask(0)\r\n\
             \x20   $d.XmlText = $x\r\n\
             \x20   $t = $d.Triggers.Item(1)\r\n\
             \x20   $s = $d.Settings\r\n\
             \x20   $a = $d.Actions.Item(1)\r\n\
             \x20   [pscustomobject]@{{ triggers = (@($d.Triggers | ForEach-Object {{ \"$($_.Type) $($_.Repetition.Interval) $($_.Repetition.Duration)\".Trim() }}) -join ','); trigger_user = $t.UserId; \
                     user = $d.Principal.UserId; logon = $d.Principal.LogonType; run_level = $d.Principal.RunLevel; \
                     instances = $s.MultipleInstances; on_battery = -not $s.DisallowStartIfOnBatteries; stop_on_battery = $s.StopIfGoingOnBatteries; \
                     catch_up = $s.StartWhenAvailable; limit = $s.ExecutionTimeLimit; priority = $s.Priority; \
                     exe = $a.Path; args = $a.Arguments; dir = $a.WorkingDirectory }}\r\n\
             }}\r\n\
             ConvertTo-Json -InputObject @($got) -Compress\r\n"
        );
        let out = windows_powershell_command(&script).output().expect("起 PowerShell");
        assert!(out.status.success(), "任务计划程序不认：{}", crate::token::decode_console(&out.stderr));
        let got: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}：{}", crate::token::decode_console(&out.stdout)));
        assert_eq!(got.len(), 3);
        let arg_line = args.iter().map(|a| win_quote(a)).collect::<Vec<_>>().join(" ");
        // 触发器类型 7 注册、8 开机、9 登录，都每 5 分钟、不写时长；登录方式 1 Password、2 S4U、3 交互令牌
        for (g, (kind, trigger_type, logon)) in got.iter().zip([(kinds[0], 8, 2), (kinds[1], 8, 1), (kinds[2], 9, 3)]) {
            assert_eq!(g["triggers"], format!("{trigger_type} PT5M,7 PT5M"), "{kind:?}：{g}");
            assert_eq!(g["logon"].as_i64(), Some(logon), "{kind:?}：{g}");
            assert_eq!(g["trigger_user"].as_str(), (kind == TaskKind::Logon).then_some(user), "{kind:?}：{g}");
            assert_eq!(g["user"], user, "{kind:?}：{g}");
            assert_eq!(g["run_level"], 0, "不提权 {kind:?}：{g}");
            assert_eq!(g["instances"], 2, "IgnoreNew {kind:?}：{g}");
            assert_eq!((&g["on_battery"], &g["stop_on_battery"], &g["catch_up"]), (&true.into(), &false.into(), &true.into()), "{kind:?}：{g}");
            assert_eq!((&g["limit"], &g["priority"]), (&"PT0S".into(), &4.into()), "{kind:?}：{g}");
            assert_eq!(g["exe"].as_str(), Some(exe.display().to_string().as_str()), "{kind:?}：{g}");
            assert_eq!(g["args"].as_str(), Some(arg_line.as_str()), "{kind:?}：{g}");
            assert_eq!(g["dir"].as_str(), Some("D:\\a&b <c> 'd'"), "{kind:?}：{g}");
        }
    }

    #[test]
    fn boot_start_script_registers_removes_the_shortcut_and_tries_once() {
        let s = boot_start_script("<Task/>", "R&D\\o'neil", false, Some(Path::new("C:\\it's\\AIOS 部署代理.lnk")));
        for want in [
            "$name = 'AIOS 部署代理'",
            "$xml = '<Task/>'",
            "Register-ScheduledTask -TaskName $name -Xml $xml -Force",
            "$lnk = 'C:\\it''s\\AIOS 部署代理.lnk'",
            "Remove-Item -LiteralPath $lnk",
            "Get-ScheduledTaskInfo -TaskName $name",
            "Start-ScheduledTask -TaskName $name",
            "试跑结果：",
        ] {
            assert!(s.contains(want), "缺 {want}：\n{s}");
        }
        assert!(!s.contains("Get-Credential") && !s.contains("-Password"), "不存密码：\n{s}");
        let p = boot_start_script("<Task/>", "R&D\\o'neil", true, None);
        assert!(p.contains("Get-Credential -UserName 'R&D\\o''neil'"), "{p}");
        assert!(p.contains("-User $cred.UserName -Password $cred.GetNetworkCredential().Password"), "密码只在提权的进程里交给注册：\n{p}");
        assert!(p.contains("GetFolderPath('Startup')"), "取不到 APPDATA 时退回提权那边的启动文件夹：\n{p}");
    }

    #[cfg(windows)]
    #[test]
    fn install_scripts_parse_in_windows_powershell() {
        let dir = Path::new("D:\\a&b <c> 'd'");
        let args = task_args(&AgentConfig::new(dir), false);
        let xml = |kind| task_xml(kind, "R&D\\o'neil", &dir.join("deploy-dash.exe"), &args, dir);
        let [plain, with_password] = [false, true].map(|store_password| {
            boot_start_script(&xml(TaskKind::Boot { store_password }), "R&D\\o'neil", store_password, Some(Path::new("C:\\it's\\x.lnk")))
        });
        let result = Path::new("C:\\Temp\\it's\\boot.txt");
        let scripts = [
            elevated_body("在做 'x'", &with_password, result),
            elevated_launcher(INSTALLING_BOOT_START, &plain, result),
            plain,
            with_password,
            autostart_script(&xml(TaskKind::Logon)),
            uninstall_autostart_script(),
            unregister_task_script(),
        ];
        let tmp = std::env::temp_dir().join(format!("deploy-agent-parse-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let files = scripts
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let f = tmp.join(format!("{i}.ps1"));
                std::fs::write(&f, [b"\xEF\xBB\xBF".as_slice(), s.as_bytes()].concat()).unwrap();
                ps_quote(&f.display().to_string())
            })
            .collect::<Vec<_>>()
            .join(", ");
        let check = format!(
            "$ErrorActionPreference = 'Stop'\r\n\
             foreach ($f in @({files})) {{\r\n\
             \x20   $errs = $null\r\n\
             \x20   [void][System.Management.Automation.Language.Parser]::ParseFile($f, [ref]$null, [ref]$errs)\r\n\
             \x20   if ($errs) {{ $errs | ForEach-Object {{ $_.Message }} }} else {{ 'ok' }}\r\n\
             }}\r\n"
        );
        let out = windows_powershell_command(&check).output().expect("起 PowerShell");
        let _ = std::fs::remove_dir_all(&tmp);
        let stdout = crate::token::decode_console(&out.stdout);
        assert!(out.status.success(), "解析本身没跑成：{stdout}{}", crate::token::decode_console(&out.stderr));
        assert_eq!(stdout.split_whitespace().collect::<Vec<_>>(), ["ok"; 7], "{stdout}");
    }

    #[test]
    fn boot_start_preview_says_what_it_needs() {
        let cfg = AgentConfig::new("D:\\<根>");
        let exe = Path::new("D:\\<根>\\deploy-dash.exe");
        let preview = |store_password: bool, warnings: &[String]| {
            let xml = task_xml(TaskKind::Boot { store_password }, "PC\\ops", exe, &task_args(&cfg, false), &cfg.root);
            install_boot_start_preview(&boot_start_script(&xml, "PC\\ops", store_password, None), "PC\\ops", store_password, warnings)
        };
        let s4u = preview(false, &[]);
        for want in [
            "（只打印，没执行）",
            "不用登录",
            "每 5 分钟",
            "账户：PC\\ops，不存密码",
            "以管理员身份运行",
            "UAC",
            "换掉登录自启",
            "启动文件夹",
            "作为批处理作业登录",
            "--store-password",
            "267009",
            "<LogonType>S4U</LogonType>",
            APPLY_HINT,
        ] {
            assert!(s4u.contains(want), "缺 {want}：\n{s4u}");
        }
        assert!(!s4u.contains("路径检查"), "没有要提示的路径：\n{s4u}");
        let pw = preview(true, &["安装根 在网络共享上：\\\\srv\\share\\pkg".into()]);
        assert!(pw.contains("账户：PC\\ops，存密码") && pw.contains("Get-Credential") && pw.contains("改了密码"), "{pw}");
        assert!(!pw.contains("作为批处理作业登录"), "{pw}");
        assert!(pw.contains("路径检查") && pw.contains("- 安装根 在网络共享上：\\\\srv\\share\\pkg"), "{pw}");
    }

    #[test]
    fn boot_path_warnings_flag_shares_and_mapped_drives() {
        let stack_toml = r#"
[project]
e3d_root = "//fs01/projects/E3D"
[database]
exe = "D:/bin/surreal.exe"
data_dir = "z:/data"
[stack]
root = "."
[frontend]
url = "http://127.0.0.1:8009"
dirs = ["\\\\fs02\\web", "C:/web"]
"#;
        let z_is_mapped = |d: char| d == 'Z';
        let w = boot_path_warnings(Path::new("D:\\pkg"), Some(stack_toml), &z_is_mapped);
        assert_eq!(w.len(), 3, "{w:#?}");
        assert!(w.iter().any(|x| x == "stack.toml 的 project.e3d_root 在网络共享上：//fs01/projects/E3D"), "{w:#?}");
        assert!(w.iter().any(|x| x == "stack.toml 的 database.data_dir 在映射的网络盘 Z: 上：z:/data"), "{w:#?}");
        assert!(w.iter().any(|x| x == "stack.toml 的 frontend.dirs[0] 在网络共享上：\\\\fs02\\web"), "{w:#?}");
        let local = |_: char| false;
        for (root, n) in [("\\\\srv\\share\\pkg", 1), ("\\\\?\\UNC\\srv\\share\\pkg", 1), ("UNC\\srv\\share\\pkg", 1), ("\\\\?\\D:\\pkg", 0), ("D:\\pkg", 0)] {
            assert_eq!(boot_path_warnings(Path::new(root), None, &local).len(), n, "{root}");
        }
        assert_eq!(
            boot_path_warnings(Path::new("Z:\\pkg"), Some("not = [valid"), &z_is_mapped),
            ["安装根 在映射的网络盘 Z: 上：Z:\\pkg"],
            "stack.toml 读不懂就只看安装根"
        );
    }

    #[test]
    fn elevated_launcher_hands_the_script_over_encoded() {
        let result = Path::new("C:\\Temp\\it's\\boot.txt");
        let launcher = elevated_launcher("在做 'x'", "Write-Output 'hi'\r\n", result);
        for want in ["$si.Verb = 'runas'", "-EncodedCommand ", "NativeErrorCode -eq 1223) { exit 1223 }", "$p.WaitForExit()", "exit $p.ExitCode"] {
            assert!(launcher.contains(want), "缺 {want}：\n{launcher}");
        }
        let b64 = launcher.split("-EncodedCommand ").nth(1).and_then(|s| s.split('\'').next()).unwrap();
        let units: Vec<u16> = b64url_decode(b64).unwrap().chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let body = String::from_utf16(&units).unwrap();
        assert_eq!(body, elevated_body("在做 'x'", "Write-Output 'hi'\r\n", result));
        for want in ["Write-Host '在做 ''x'''\r\n", "& {\r\nWrite-Output 'hi'\r\n} 2>&1", "WriteAllLines('C:\\Temp\\it''s\\boot.txt', $lines)", "'出错：'", "exit $code"] {
            assert!(body.contains(want), "缺 {want}：\n{body}");
        }
        let cfg = AgentConfig::new(format!("D:\\{}", "很长的安装根目录名字\\".repeat(10)));
        let xml = task_xml(TaskKind::Boot { store_password: true }, "DOMAIN\\someone", &cfg.root.join("deploy-dash.exe"), &task_args(&cfg, true), &cfg.root);
        let real = elevated_launcher(
            INSTALLING_BOOT_START,
            &boot_start_script(&xml, "DOMAIN\\someone", true, None),
            &std::env::temp_dir().join("deploy-agent-elevated-1.txt"),
        );
        let units = real.encode_utf16().count();
        assert!(units < 30_000, "命令行放不下：{units} 个字符");
    }

    #[cfg(windows)]
    #[test]
    fn elevated_body_writes_back_output_and_errors() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-elevated-body-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let result = dir.join("it's result.txt");
        let ps = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from("C:\\Windows"), PathBuf::from).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
        for (script, code, want) in [
            ("$ErrorActionPreference = 'Stop'\r\nWrite-Output '第一行'\r\nWrite-Output ('试跑结果：{0}' -f 267009)\r\n", 0, vec!["第一行", "试跑结果：267009"]),
            ("$ErrorActionPreference = 'Stop'\r\nWrite-Output '第一行'\r\nthrow '没有输入密码，什么都没改'\r\n", 1, vec!["第一行", "出错：没有输入密码，什么都没改"]),
        ] {
            let _ = std::fs::remove_file(&result);
            let out = Command::new(&ps)
                .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &encoded_command(&elevated_body("在做", script, &result))])
                .output()
                .expect("起 PowerShell");
            assert_eq!(out.status.code(), Some(code), "{}", token::decode_console(&out.stderr));
            let got = std::fs::read_to_string(&result).expect("结果文件");
            assert_eq!(got.lines().collect::<Vec<_>>(), want);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn autostart_falls_back_to_the_shortcut_only_when_the_task_cannot_be_made() {
        assert_eq!(autostart_result(Some(0), "已建任务计划：…\r\n", ""), Ok(Outcome::Done("已建任务计划：…".into())));
        assert_eq!(
            autostart_result(Some(BOOT_TASK_IN_THE_WAY), "已经装了开机自启…\r\n", ""),
            Ok(Outcome::Failed("已经装了开机自启…".into())),
            "提权建的开机型任务挡着：照实说，不退到快捷方式"
        );
        let reason = autostart_result(Some(1), "", "Register-ScheduledTask : 拒绝访问。\r\n").unwrap_err();
        assert!(reason.contains("退出码 1") && reason.contains("拒绝访问"), "{reason}");
        match shortcut_fallback(&reason, Outcome::Done("已创建启动目录快捷方式：C:\\x.lnk".into()), "脚本".into()) {
            Outcome::Done(m) => assert!(m.contains("拒绝访问") && m.contains("C:\\x.lnk") && m.contains("没有每 5 分钟的检查"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            shortcut_fallback(&reason, Outcome::Manual { reason: "COM 起不来".into(), command: "快捷方式那段".into() }, "脚本".into()),
            Outcome::Manual { reason: format!("任务计划建不了（{reason}），退到启动文件夹的快捷方式也没成：COM 起不来"), command: "脚本".into() }
        );
    }

    #[test]
    fn uninstall_elevates_only_for_the_task() {
        let script = unregister_task_script();
        assert_eq!(
            elevated_uninstall_outcome(Some(0), "已删掉启动文件夹里的快捷方式", "已删掉任务计划（提权）\r\n", "", &script),
            Outcome::Done("已删掉启动文件夹里的快捷方式\n已删掉任务计划（提权）".into())
        );
        match elevated_uninstall_outcome(Some(1223), "", "", "", &script) {
            Outcome::Manual { reason, command } => assert!(reason.starts_with("任务计划是提权建的") && reason.contains("还在") && command == script, "{reason}"),
            other => panic!("{other:?}"),
        }
        match elevated_uninstall_outcome(Some(1), "已删掉启动文件夹里的快捷方式", "出错：拒绝访问。\r\n", "", &script) {
            Outcome::Manual { reason, .. } => {
                assert!(reason.starts_with("已删掉启动文件夹里的快捷方式\n提权删任务计划没成（退出码 1）：出错：拒绝访问。"), "{reason}")
            }
            other => panic!("{other:?}"),
        }
        match elevated_uninstall_outcome(None, "", "", "", &script) {
            Outcome::Manual { reason, .. } => assert!(reason.contains("退出码 没有") && reason.contains("提权那边什么也没写回"), "{reason}"),
            other => panic!("{other:?}"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn uninstall_script_tells_a_missing_task_by_its_error_code() {
        let name = format!("{TASK_NAME} 测试用 不存在 {}", std::process::id());
        let out = windows_powershell_command(&uninstall_script_for(&name)).output().expect("起 PowerShell");
        let stderr = token::decode_console(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{}{stderr}", token::decode_console(&out.stdout));
        assert!(stderr.contains("没有找到任务计划或启动文件夹里的快捷方式"), "不存在（0x80070002）不该当成别的错：{stderr}");
    }

    #[test]
    fn trial_results_say_what_to_do_next() {
        for (code, ok, want) in [
            (0, true, "装好了"),
            (267009, true, "正在跑"),
            (0x8004_131F, true, "装好了"),
            (2147943785, false, "作为批处理作业登录"),
            (0x8007_052E, false, "--store-password"),
            (0x8007_0005, false, "拒绝访问"),
            (0x8007_0002, false, "找不到"),
            (1, false, "agent-worker.log"),
            (12345, false, "没见过"),
        ] {
            let (got_ok, text) = explain_trial(code);
            assert_eq!(got_ok, ok, "{code}：{text}");
            assert!(text.contains(want) && text.contains(&format!("0x{code:08X}")), "{code}：{text}");
        }
    }

    #[test]
    fn boot_start_outcome_reads_what_came_back() {
        let script = "<脚本>";
        let done = "已建任务计划：开机时起代理，之后每 5 分钟看一次\n已删掉启动文件夹里的快捷方式：C:\\x.lnk\n";
        match boot_start_outcome(Some(0), &format!("{done}试跑结果：267009\n"), "", script) {
            Outcome::Done(msg) => assert!(msg.contains("已建任务计划") && msg.contains("已删掉") && msg.contains("267009（0x00041301）") && msg.contains("装好了"), "{msg}"),
            other => panic!("{other:?}"),
        }
        match boot_start_outcome(Some(0), &format!("{done}试跑结果：2147943785\n"), "", script) {
            Outcome::Failed(msg) => assert!(msg.contains("已建任务计划") && msg.contains("作为批处理作业登录"), "{msg}"),
            other => panic!("{other:?}"),
        }
        let skipped = boot_start_outcome(Some(0), &format!("{done}试跑结果：没试（这个任务起的代理还在跑，新装的下次开机生效）\n"), "", script);
        assert!(matches!(&skipped, Outcome::Done(m) if m.contains("没试")), "{skipped:?}");
        let never = boot_start_outcome(Some(0), "试跑结果：没跑起来\n", "", script);
        assert!(matches!(&never, Outcome::Failed(m) if m.contains("历史")), "{never:?}");
        let silent = boot_start_outcome(Some(0), "", "", script);
        assert!(matches!(&silent, Outcome::Failed(m) if m.contains("没读到试跑结果")), "{silent:?}");
        match boot_start_outcome(Some(1223), "", "", script) {
            Outcome::Manual { reason, command } => assert!(reason.contains("UAC") && reason.contains("什么都没改") && command == script, "{reason}"),
            other => panic!("{other:?}"),
        }
        match boot_start_outcome(Some(1), "出错：没有输入密码，什么都没改\n", "", script) {
            Outcome::Manual { reason, command } => assert!(reason.contains("退出码 1") && reason.contains("没有输入密码") && command == script, "{reason}"),
            other => panic!("{other:?}"),
        }
        let killed = boot_start_outcome(None, "", "", script);
        assert!(matches!(&killed, Outcome::Manual { reason, .. } if reason.contains("什么也没写回")), "{killed:?}");
    }

    #[test]
    fn quoting_rules() {
        assert_eq!(ps_quote("it's"), "'it''s'");
        assert_eq!(win_quote("plain"), "plain");
        assert_eq!(win_quote("a b"), "\"a b\"");
        assert_eq!(win_quote("D:\\a b\\"), "\"D:\\a b\\\\\"");
        assert_eq!(win_quote("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(win_quote(""), "\"\"");
        assert_eq!(xml_escape("plain 根"), "plain 根");
    }

    #[test]
    fn show_and_rotate_token_use_the_token_file() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cfg = AgentConfig::new(&dir);
        cfg.protect_token_file = false;
        let a = show_token(&cfg).unwrap();
        assert_eq!(show_token(&cfg).unwrap(), a, "show-token 不换令牌");
        let b = rotate_token(&cfg).unwrap();
        assert_ne!(a, b);
        assert_eq!(show_token(&cfg).unwrap(), b);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn share_bundle_codec_and_multi_format_parser_match_web_protocol() {
        let items = vec![
            SiteShareItem {
                base: "192.168.1.20".into(),
                name: "二号车间生产服".into(),
                note: "E3D 3.1".into(),
                token: "sec+tok/123=abc".into(),
            },
            SiteShareItem {
                base: "https://plant.example.com:8443/".into(),
                name: "公网网关".into(),
                note: String::new(),
                token: "gw_tok".into(),
            },
        ];
        let (code, link) = encode_share_bundle(&items, true, "http://127.0.0.1:8600").unwrap();
        assert!(code.starts_with("aios-site://"));
        assert!(link.starts_with("http://127.0.0.1:8600/#import="));

        let from_code = parse_share_input(&code).unwrap();
        assert_eq!(from_code.len(), 2);
        assert_eq!(from_code[0].base, "http://192.168.1.20:8600");
        assert_eq!(from_code[0].name, "二号车间生产服");
        assert_eq!(from_code[0].token, "sec+tok/123=abc");
        assert_eq!(from_code[1].base, "https://plant.example.com:8443");

        let from_link = parse_share_input(&link).unwrap();
        assert_eq!(from_link, from_code);

        let (_, no_tok_link) = encode_share_bundle(&items, false, "http://127.0.0.1:8600").unwrap();
        let no_tok = parse_share_input(&no_tok_link).unwrap();
        assert!(no_tok[0].token.is_empty());

        let single_hash = parse_share_input("http://10.0.0.12:8600/#token=tok%2B99&name=%E6%B5%8B%E8%AF%95").unwrap();
        assert_eq!(single_hash.len(), 1);
        assert_eq!(single_hash[0].base, "http://10.0.0.12:8600");
        assert_eq!(single_hash[0].token, "tok+99");
        assert_eq!(single_hash[0].name, "测试");

        assert!(parse_share_input("javascript:alert(1)").is_err());
        assert!(parse_share_input("//evil.com/#token=1").is_err());

        let (_, store_http, p_http) = normalize_share_endpoint("http://192.168.1.20:8600").unwrap();
        assert_eq!((store_http.as_str(), p_http), ("192.168.1.20", 8600));
        let (_, store_https, p_https) = normalize_share_endpoint("https://plant.example.com").unwrap();
        assert_eq!((store_https.as_str(), p_https), ("https://plant.example.com", 443));
    }

    #[test]
    fn systemd_unit_and_preview_quote_paths_and_include_stack_template() {
        let root = Path::new("/opt/plant stack");
        let prog = Path::new("/opt/plant stack/deploy-dash-agent");
        let args = vec!["--root".to_string(), "/opt/plant stack".to_string(), "--listen".to_string(), "0.0.0.0:8600".to_string()];
        let unit = systemd_agent_unit("ubuntu", prog, &args, root);
        assert!(unit.contains("User=ubuntu"), "{unit}");
        assert!(unit.contains("WorkingDirectory=\"/opt/plant stack\""), "{unit}");
        assert!(unit.contains("ExecStart=\"/opt/plant stack/deploy-dash-agent\" --root \"/opt/plant stack\" --listen 0.0.0.0:8600"), "{unit}");
        assert!(!unit.contains("--quiet-if-running"), "systemd Type=simple 常驻监管不带 --quiet-if-running");
        assert!(unit.contains("Restart=always\nRestartSec=5"), "{unit}");

        let stack_tpl = systemd_stack_unit_template("ubuntu", root);
        assert!(stack_tpl.contains("ExecStart=/bin/bash \"/opt/plant stack/stack.sh\" up -NoInit -Config \"/opt/plant stack/stack.toml\""), "{stack_tpl}");
        let preview = linux_install_boot_start_preview(&unit, &stack_tpl, "ubuntu");
        assert!(preview.contains(SYSTEMD_AGENT_UNIT) && preview.contains(SYSTEMD_STACK_UNIT) && preview.contains("--apply"), "{preview}");
    }
}
