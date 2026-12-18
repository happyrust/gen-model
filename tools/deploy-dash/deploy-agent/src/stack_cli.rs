//! 跑 `stack.ps1`（设计 5.4 的第 4、6 步：`down` / `up`）。
//! 别的系统上入口是 `stack.sh`，用 bash 跑；子命令、参数、退出码和 Windows 的一样。
//!
//! 为什么代理要自己起进程：升级要「停 → 换文件 → 起 → 检查」，其中「换文件」只有代理能写
//! （它管着 `<根>` 下的 journal 和备份），而真正起停服务的入口是包里的 `stack.ps1`。
//! 面板那边的 `deploy-dash\src\data\stack.rs` 跑同一个脚本，但代理不能反向依赖面板，
//! 所以这里照它那一段的写法抄一份（参数、`PSModulePath`、`CREATE_NO_WINDOW`、输出解码都一样）。
//!
//! 同步阻塞：调用方在专门的后台线程里跑它，不要在 tokio 任务里直接调。

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::token::decode_console;

pub const DEFAULT_STACK_TIMEOUT: Duration = Duration::from_secs(300);
pub const START_STACK_TIMEOUT: Duration = Duration::from_secs(900);
pub const UP_STACK_TIMEOUT: Duration = Duration::from_secs(1860);

fn timeout_for_args(args: &[&str]) -> Duration {
    match args.first().copied() {
        Some("up") => UP_STACK_TIMEOUT,
        Some("start" | "restart") => START_STACK_TIMEOUT,
        _ => DEFAULT_STACK_TIMEOUT,
    }
}

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// 代理若在某个 Job 里，stack 起的服务默认也会在里面；申请脱离（不许就照常起）。
#[cfg(windows)]
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
/// 别的系统上没有 Job，这个标志不起作用。
#[cfg(not(windows))]
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0;

/// 入口脚本的文件名：Windows 上是 `stack.ps1`，别的系统上是 `stack.sh`。
pub const ENTRY_SCRIPT: &str = if cfg!(windows) { "stack.ps1" } else { "stack.sh" };

/// 入口脚本在包里的位置。
pub fn script_of(root: &Path) -> PathBuf {
    root.join(ENTRY_SCRIPT)
}

/// 配置在包里的位置（`stack.toml` 是用户自己的，升级永远不碰它）。
pub fn config_of(root: &Path) -> PathBuf {
    root.join("stack.toml")
}

/// 跑入口脚本的程序，和它后面、脚本路径前面的固定参数。Windows 上是系统自带的 PowerShell 5.1。
#[cfg(windows)]
fn runner() -> (PathBuf, &'static [&'static str]) {
    let ps = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows")).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    (ps, &["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
}

/// 别的系统上是 bash（按名字从 PATH 里找），脚本路径直接跟在后面。
#[cfg(not(windows))]
fn runner() -> (PathBuf, &'static [&'static str]) {
    (PathBuf::from("bash"), &[])
}

/// 起不了的时候怎么称呼它。
const RUNNER_NAME: &str = if cfg!(windows) { "PowerShell" } else { "bash" };

/// 一次 `stack.ps1` 调用的结果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StackRun {
    pub code: i32,
    /// 全部输出行（已经解码、去过首尾空白、去掉空行）。
    pub lines: Vec<String>,
}

impl StackRun {
    pub fn ok(&self) -> bool {
        self.code == 0
    }

    /// 最后一行。
    pub fn last(&self) -> String {
        self.lines.iter().rev().find(|l| !l.trim().is_empty()).cloned().unwrap_or_default()
    }

    /// 失败时当原因用的话：脚本自己说的最后一句「✗ …」，连着它下面列的「· …」各项（`down` 拒停时列的是后端手上的活）。
    /// 没有「✗」那一句才用最后一行——`down` 拒停时最后一行是教人双击「停止」后输入 Y 的提示，不是原因。
    pub fn reason(&self) -> String {
        let Some(at) = self.lines.iter().rposition(|l| l.starts_with('✗')) else { return self.last() };
        let head = self.lines[at].trim_start_matches('✗').trim();
        let items: Vec<&str> = self.lines[at + 1..].iter().map_while(|l| l.strip_prefix('·').map(str::trim)).collect();
        if items.is_empty() { head.to_string() } else { format!("{head}{}", items.join("；")) }
    }
}

/// `Get-BackendBusy`（`stack down` 停后端之前问的那一句）的回答。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BusyCheck {
    /// 后端应答了、判断得了忙不忙。`false` 时 `stack down` 不带 `-Force` 会拒。
    pub known: bool,
    /// 忙的原因，`stack.ps1` 的原话，一样一条。空 = 不忙（本套的后端没在跑也是空）。
    pub reasons: Vec<String>,
    /// 库里的版本记录还没写上：这时候强停后端，后果比重做一遍重（见 `stack.ps1` 里 `Get-BackendBusy` 上面的说明）。
    pub no_record: bool,
}

/// `Get-BackendBusy` 报「队列里有排着、还没开始跑的行」时那一条的开头。
pub const QUEUED_REASON_PREFIX: &str = "队列里排着、还没跑：";

/// `stack down` 不带 `-Force`、后端在忙（或问不到它忙不忙）时的退出码。它在动任何一个服务之前就拒了：什么都没停。
pub const DOWN_REFUSED_BUSY: i32 = 6;

impl BusyCheck {
    /// 忙的只有队列里排着、还没开始跑的行。队列暂停着的话它们不会开始，这时停后端打断不了任何正在做的事，
    /// 可 `stack down` 把它们也算忙。
    pub fn only_queued(&self) -> bool {
        self.known && !self.no_record && !self.reasons.is_empty() && self.reasons.iter().all(|r| r.starts_with(QUEUED_REASON_PREFIX))
    }
}

/// 跑一次：`powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File <根>\stack.ps1 <args...> -Config <根>\stack.toml`
///
/// 每读到一行就交给 `on_line`（实时流式回调，加互斥保护）；超过缺省超时强杀并返回错误。
/// 起不了 PowerShell 是 `Err`；脚本自己非 0 退出是 `Ok`（`code` 里带着）。
pub fn run(root: &Path, args: &[&str], on_line: impl FnMut(&str)) -> anyhow::Result<StackRun> {
    run_with_timeout(root, args, timeout_for_args(args), on_line)
}

pub fn run_with_timeout(root: &Path, args: &[&str], timeout: Duration, on_line: impl FnMut(&str)) -> anyhow::Result<StackRun> {
    run_inner(root,args,timeout,false,on_line)
}

pub(crate) fn run_maintenance(root:&Path, args:&[&str], on_line:impl FnMut(&str))->anyhow::Result<StackRun>{
    run_inner(root,args,timeout_for_args(args),true,on_line)
}

fn run_inner(root: &Path, args: &[&str], timeout: Duration, maintenance:bool, mut on_line: impl FnMut(&str)) -> anyhow::Result<StackRun> {
    let script = script_of(root);
    if !script.is_file() {
        anyhow::bail!("包里没有 {ENTRY_SCRIPT}（{}）", script.display());
    }
    let cfg = config_of(root);
    let (ps, before_script) = runner();
    let build = |flags: u32| {
        let mut c = Command::new(&ps);
        // 只有升级驱动的维护停机跳过人工取消。用户命令与内存保护不带此标记。
        if maintenance && args.first()==Some(&"down") {
            c.env("AIOS_STACK_MAINTENANCE","1");
        }
        c.args(before_script)
            .arg(&script)
            .args(args)
            .arg("-Config")
            .arg(&cfg)
            .current_dir(root)
            // 代理从 pwsh 7 里起时，5.1 会继承 7 的模块路径，加载 CimCmdlets 这类模块会失败
            .env_remove("PSModulePath")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        c.creation_flags(CREATE_NO_WINDOW | flags);
        #[cfg(not(windows))]
        let _ = flags;
        c
    };
    let mut child = build(CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .or_else(|_| build(0).spawn())
        .map_err(|e| anyhow::anyhow!("起不了 {RUNNER_NAME}（{}）：{e}", ps.display()))?;

    // 输出：stdout 和 stderr 各一个读线程，经 mpsc 实时投递并在互斥保护下同步回调 `on_line`。
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let (tx, rx) = mpsc::channel::<String>();
    let mut readers = Vec::new();
    for (pipe, is_err) in [
        (child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), false),
        (child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>), true),
    ] {
        let Some(pipe) = pipe else { continue };
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            let mut reader = BufReader::new(pipe);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let text = decode_console(&buf).trim_end_matches(['\n', '\r']).trim().to_string();
                        if text.is_empty() {
                            continue;
                        }
                        let text = if is_err { format!("（stderr）{text}") } else { text };
                        if tx.send(text).is_err() {
                            break;
                        }
                    }
                }
            }
        }));
    }
    drop(tx);

    let started = Instant::now();
    let mut exit_code: Option<i32> = None;
    let mut exited_at: Option<Instant> = None;
    let mut timed_out = false;
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => {
                if let Ok(mut guard) = lines.lock() {
                    on_line(&line);
                    guard.push(line);
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if exit_code.is_none() {
            if let Ok(Some(status)) = child.try_wait() {
                exit_code = Some(status.code().unwrap_or(1));
                exited_at = Some(Instant::now());
            } else if started.elapsed() >= timeout {
                timed_out = true;
                let msg = format!("（超时）stack {} 超过 {} 秒未结束，强行终止进程", args.join(" "), timeout.as_secs());
                if let Ok(mut guard) = lines.lock() {
                    on_line(&msg);
                    guard.push(msg);
                }
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        } else if exited_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(500)) {
            // 进程已退出，若子孙继承了管道句柄导致管道久不关闭，不无限卡死读线程
            break;
        }
    }
    while let Ok(line) = rx.try_recv() {
        if let Ok(mut guard) = lines.lock() {
            on_line(&line);
            guard.push(line);
        }
    }
    if exit_code.is_none() && !timed_out {
        exit_code = child.wait().ok().and_then(|s| s.code());
    }
    if exited_at.is_none() || readers.iter().all(|r| r.is_finished()) {
        for r in readers {
            if r.is_finished() {
                let _ = r.join();
            }
        }
    }
    if timed_out {
        anyhow::bail!("stack {} 执行超时（>{} 秒），已强行终止", args.join(" "), timeout.as_secs());
    }
    let all = lines.lock().map(|v| v.clone()).unwrap_or_default();
    Ok(StackRun { code: exit_code.unwrap_or(1), lines: all })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_under_the_root() {
        let root = Path::new("C:\\stack");
        assert_eq!(script_of(root), root.join(ENTRY_SCRIPT));
        assert_eq!(config_of(root), root.join("stack.toml"));
    }

    #[test]
    fn reason_is_the_scripts_own_cross_line_with_its_items_not_the_last_line() {
        // 2026-11-21 腾讯云：`down` 拒停，升级报告里的原因却是最后一行「输入 Y 回车就是它」
        let refused = StackRun {
            code: 6,
            lines: [
                "stack down —— t",
                "✗ 后端正在忙，这一次什么都没有停。它手上的活：",
                "· 队列里排着、还没跑：库 7352（model_only，design）",
                "为什么不停：后端没有「自己退出」的入口，停它只能直接结束进程。",
                "下一步：等它做完再停；确实要现在停：stack down -Force",
                "（双击「停止」的话，窗口最后会用英文问一句要不要照停，输入 Y 回车就是它。）",
            ]
            .map(String::from)
            .to_vec(),
        };
        assert_eq!(refused.reason(), "后端正在忙，这一次什么都没有停。它手上的活：队列里排着、还没跑：库 7352（model_only，design）");
        // 好几句「✗」：用最后那句（入口收尾时说的总结）
        let up = StackRun { code: 4, lines: ["✗ 后端：等了 120 秒还没通过", "日志：x.log", "✗ 后端 在 120 秒内没有起好"].map(String::from).to_vec() };
        assert_eq!(up.reason(), "后端 在 120 秒内没有起好");
        // 没有「✗」那一句：照旧用最后一行
        let plain = StackRun { code: 1, lines: vec!["a".into(), "b".into()] };
        assert_eq!(plain.reason(), "b");
    }

    #[test]
    fn only_queued_rows_are_told_apart_from_real_work() {
        let queued = |r: &str| format!("{QUEUED_REASON_PREFIX}{r}");
        let b = |reasons: Vec<String>, no_record: bool| BusyCheck { known: true, reasons, no_record };
        assert!(b(vec![queued("库 7352（model_only，design）")], false).only_queued());
        assert!(!b(vec![queued("库 7352"), "队列里正在跑：库 1".into()], false).only_queued(), "还有在跑的");
        assert!(!b(vec!["生成好的模型还有 3 个根没写进数据库（写后台没清空）".into()], false).only_queued());
        assert!(!b(vec![queued("库 7352")], true).only_queued(), "版本记录还没写上：不算");
        assert!(!b(vec![], false).only_queued(), "不忙就不用强停");
        assert!(!BusyCheck { known: false, reasons: vec![queued("库 7352")], no_record: false }.only_queued(), "问不到就不算");
    }

    #[test]
    fn missing_script_is_an_error_not_a_silent_zero() {
        let dir = std::env::temp_dir().join(format!("stack-cli-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let e = run(&dir, &["up"], |_| {}).unwrap_err().to_string();
        assert!(e.contains(ENTRY_SCRIPT), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_reports_the_exit_code_and_lines() {
        let dir = std::env::temp_dir().join(format!("stack-cli-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(windows)]
        let body = "param([Parameter(Position=0)][string]$Command = 'help', [string]$Config = '')\r\nWrite-Output \"fake stack: $Command\"\r\nWrite-Output \"config: $Config\"\r\nif ($Command -eq 'down') { exit 6 }\r\nexit 0\r\n";
        #[cfg(not(windows))]
        let body = "#!/usr/bin/env bash\ncmd=\"${1:-help}\"; shift || true\ncfg=''\nwhile (( $# > 0 )); do if [[ \"$1\" == '-Config' ]]; then cfg=\"$2\"; shift 2; else shift; fi; done\necho \"fake stack: $cmd\"\necho \"config: $cfg\"\n[[ \"$cmd\" == 'down' ]] && exit 6\nexit 0\n";
        std::fs::write(dir.join(ENTRY_SCRIPT), body).unwrap();
        let mut seen = Vec::new();
        let r = run(&dir, &["up"], |l| seen.push(l.to_string())).unwrap();
        assert_eq!(r.code, 0, "{:?}", r.lines);
        assert!(r.lines.iter().any(|l| l.contains("fake stack: up")), "{:?}", r.lines);
        assert!(r.lines.iter().any(|l| l.contains("stack.toml")), "要把 -Config 传下去：{:?}", r.lines);
        assert_eq!(seen.len(), r.lines.len(), "回调拿到的行和返回的一致");

        let r = run(&dir, &["down"], |_| {}).unwrap();
        assert_eq!(r.code, 6, "脚本非 0 退出要如实回");
        assert!(!r.ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn streams_lines_in_realtime_and_kills_on_timeout() {
        let dir = std::env::temp_dir().join(format!("stack-cli-stream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 先输出第一行，然后睡 1.2 秒再输出第二行，验证第一行在子进程结束前就已回调
        #[cfg(windows)]
        let stream_body = "param([Parameter(Position=0)][string]$Command = 'help', [string]$Config = '')\r\nWrite-Output 'line-first'\r\nStart-Sleep -Milliseconds 1200\r\nWrite-Output 'line-second'\r\n";
        #[cfg(not(windows))]
        let stream_body = "#!/usr/bin/env bash\necho 'line-first'\nsleep 1.2\necho 'line-second'\n";
        std::fs::write(dir.join(ENTRY_SCRIPT), stream_body).unwrap();
        let mut first_seen_at = None;
        let t0 = Instant::now();
        let r = run_with_timeout(&dir, &["up"], Duration::from_secs(10), |line| {
            if line == "line-first" && first_seen_at.is_none() {
                first_seen_at = Some(t0.elapsed());
            }
        })
        .unwrap();
        let total = t0.elapsed();
        assert_eq!(r.code, 0);
        assert!(first_seen_at.is_some(), "应收到第一行");
        assert!(first_seen_at.unwrap() + Duration::from_millis(400) < total, "第一行应在子进程睡完前实时回调：first={:?}, total={total:?}", first_seen_at);

        // 超时强杀
        #[cfg(windows)]
        let stuck_body = "param([Parameter(Position=0)][string]$Command = 'help', [string]$Config = '')\r\nWrite-Output 'stuck'\r\nStart-Sleep -Seconds 30\r\n";
        #[cfg(not(windows))]
        let stuck_body = "#!/usr/bin/env bash\necho 'stuck'\nsleep 30\n";
        std::fs::write(dir.join(ENTRY_SCRIPT), stuck_body).unwrap();
        let t1 = Instant::now();
        let err = run_with_timeout(&dir, &["up"], Duration::from_millis(500), |_| {}).unwrap_err().to_string();
        assert!(err.contains("超时"), "{err}");
        assert!(t1.elapsed() < Duration::from_secs(5), "超时应很快强杀返回：{:?}", t1.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn up_gets_extended_timeout_while_short_commands_keep_default() {
        assert_eq!(timeout_for_args(&["up", "-NoInit"]), UP_STACK_TIMEOUT);
        assert_eq!(timeout_for_args(&["start", "rs_server"]), START_STACK_TIMEOUT);
        assert_eq!(timeout_for_args(&["start", "backend"]), START_STACK_TIMEOUT);
        assert_eq!(timeout_for_args(&["restart", "rs_server"]), START_STACK_TIMEOUT);
        assert_eq!(timeout_for_args(&["status", "-Json"]), DEFAULT_STACK_TIMEOUT);
        assert_eq!(timeout_for_args(&["stop", "rs_server"]), DEFAULT_STACK_TIMEOUT);
        assert_eq!(timeout_for_args(&[]), DEFAULT_STACK_TIMEOUT);
    }
}
