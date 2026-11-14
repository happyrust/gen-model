//! `deploy-dash.exe upgrade`（设计 7.5、7.6）：给脚本用，也是自动模式的底子。
//!
//! ```text
//! deploy-dash.exe upgrade --source <目录> (--all | --servers <名字,名字>)
//!                         [--canary] [--yes] [--json] [--no-agent]
//!                         [--allow-storage-rebuild] [--ignore-unhealthy]
//!                         [--watch] [--store <存档目录>] [--wait-idle <秒>]
//! ```
//!
//! 退出码（设计 7.5）：0 都成功或没有要升的；1 有没成功的（已换回或失败）；
//! 2 用法不对或来源包读不了；3 没有失败，但有跳过的（在忙、没开升级等）。
//!
//! 这个文件不碰 GPUI，能在控制台里独立跑（`main.rs` 在开窗口之前就分派过来）。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use deploy_dash_proto as proto;

use crate::client_store::{ClientStore, ServerEntry, StoredToken};
use crate::data::upgrade::{self, ApplyOptions, AutoWatchState, Event, Source, Target, WatchTick};

const CANARY_SOAK_SECS: u64 = 60;

/// 解析出来的参数。
#[derive(Debug, Default)]
pub struct Args {
    pub source: Option<PathBuf>,
    pub all: bool,
    pub servers: Vec<String>,
    pub canary: bool,
    pub yes: bool,
    pub json: bool,
    pub no_agent: bool,
    pub allow_storage_rebuild: bool,
    pub ignore_unhealthy: bool,
    pub watch: bool,
    pub store: Option<PathBuf>,
    pub wait_idle_secs: Option<u32>,
    pub help: bool,
}

impl Args {
    /// 从命令行参数里挑出 `upgrade` 那一段（`main.rs` 先看第一个位置参数是不是 `upgrade`）。
    pub fn parse(rest: &[String]) -> Result<Args, String> {
        let mut a = Args::default();
        let mut it = rest.iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--source" => {
                    let Some(v) = it.next() else { return Err("--source 后面要给目录".into()) };
                    a.source = Some(PathBuf::from(v));
                }
                "--all" => a.all = true,
                "--servers" => {
                    let Some(list) = it.next() else { return Err("--servers 后面要给名字，逗号隔开".into()) };
                    a.servers = list.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                }
                "--canary" => a.canary = true,
                "--yes" | "-y" => a.yes = true,
                "--json" => a.json = true,
                "--no-agent" => a.no_agent = true,
                "--allow-storage-rebuild" => a.allow_storage_rebuild = true,
                "--ignore-unhealthy" => a.ignore_unhealthy = true,
                "--watch" => a.watch = true,
                "--store" => {
                    let Some(v) = it.next() else { return Err("--store 后面要给目录".into()) };
                    a.store = Some(PathBuf::from(v));
                }
                "--wait-idle" => {
                    let Some(v) = it.next() else { return Err("--wait-idle 后面要给整数秒".into()) };
                    a.wait_idle_secs = Some(v.parse().map_err(|_| format!("--wait-idle 要是正整数秒，收到 {v:?}"))?);
                }
                "-h" | "--help" => a.help = true,
                other => return Err(format!("不认识的参数：{other}")),
            }
        }
        Ok(a)
    }

    pub fn usage() -> &'static str {
        "用法：
  deploy-dash.exe upgrade --source <目录> (--all | --servers <名字,名字>)
                          [--canary] [--yes] [--json] [--no-agent]
                          [--allow-storage-rebuild] [--ignore-unhealthy]
                          [--watch] [--store <存档目录>] [--wait-idle <秒>]

  --source                 来源包目录（里面有 release.json）
  --all                    服务器列表里的每一台（--watch 时只处理勾选 auto_upgrade 的）
  --servers a,b            只升这几台（名字）
  --canary                 第一台成功后等 60 秒并二次探活健康后再继续其余服务器
  --yes                    不问，直接开始
  --json                   只往标准输出写一份 JSON（每台一项）
  --no-agent               不升代理 exe（只升包）
  --allow-storage-rebuild  新版要重建库也照装
  --ignore-unhealthy       升级前有服务不正常也照升
  --watch                  持续监听来源包：稳定 30 秒后自动升级，失败不重推，忙时延后重试
  --store <目录>           用另一个存档目录（测试用，不碰用户自己的存档）
  --wait-idle <秒>         等后端空下来最多等多久（缺省 300）

退出码：0 都成功或没有要升的；1 有没成功的；2 用法不对或来源包读不了；3 有跳过的"
    }
}

/// 跑一次（或 `--watch` 持续监听）。返回退出码。
pub fn run(rest: &[String]) -> i32 {
    let args = match Args::parse(rest) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}\n\n{}", Args::usage());
            return 2;
        }
    };
    if args.help {
        println!("{}", Args::usage());
        return 0;
    }
    let Some(source_dir) = args.source.clone() else {
        eprintln!("要给 --source <目录>\n\n{}", Args::usage());
        return 2;
    };
    if !args.all && args.servers.is_empty() {
        eprintln!("要给 --all 或 --servers <名字,名字>\n\n{}", Args::usage());
        return 2;
    }
    if args.watch && args.json {
        eprintln!("--watch 与 --json 不能同时使用");
        return 2;
    }

    // 服务器列表存档
    let store = match &args.store {
        Some(d) => ClientStore::at(d.clone()),
        None => match ClientStore::user_default() {
            Some(s) => s,
            None => {
                eprintln!("找不到存档目录（%LOCALAPPDATA%），用 --store 指定一个");
                return 2;
            }
        },
    };

    if args.watch {
        return run_watch(&args, &source_dir, &store);
    }

    let src = match Source::load(&source_dir) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("来源包读不了：{e}");
            return 2;
        }
    };
    if let Err(e) = check_source(&src) {
        eprintln!("{e}");
        return 2;
    }

    let targets = match load_targets(&store, &args, false) {
        Ok(t) => t,
        Err(code) => return code,
    };

    let agent = if args.no_agent { None } else { upgrade::agent_exe_beside_panel() };
    let opts = ApplyOptions {
        wait_idle_secs: args.wait_idle_secs.unwrap_or(300),
        allow_storage_rebuild: args.allow_storage_rebuild,
        ignore_unhealthy: args.ignore_unhealthy,
        overwrite_modified: Vec::new(),
        no_agent: args.no_agent,
        canary: args.canary,
        parallel_uploads: 2,
    };

    if !args.json {
        println!("来源包：{} / {}（{} 个文件）", src.release.name, src.release.version, src.files.len());
    }
    let mut previews = Vec::new();
    for t in &targets {
        let p = upgrade::preview(t, &src, agent.as_ref());
        if !args.json {
            print_preview(&p);
        }
        previews.push(p);
    }

    let upgradable: Vec<Target> = previews.iter().filter(|p| p.can_upgrade()).map(|p| p.target.clone()).collect();
    let mut skipped_previews: Vec<upgrade::Applied> = previews
        .iter()
        .filter(|p| !p.can_upgrade())
        .map(|p| upgrade::Applied {
            name: p.target.name.clone(),
            outcome: p.blocked.join("；"),
            report: None,
            skipped: true,
            agent_note: p.agent_note.clone(),
        })
        .collect();

    if upgradable.is_empty() {
        if !args.json {
            println!("没有可以升的服务器");
        } else {
            println!("{}", upgrade::Summary { previews, results: skipped_previews }.to_json());
        }
        return 3;
    }
    if !args.yes {
        print!("要升级 {} 台，开始吗？[y/N] ", upgradable.len());
        if !read_yes() {
            println!("没开始");
            return 0;
        }
    }

    let quiet = args.json;
    let mut first_done = false;
    let first_summary = upgrade::run_round(&src, &upgradable, agent.as_ref(), &opts, |ev| {
        log_event(&ev, quiet, &mut first_done);
    });

    let mut combined = upgrade::Summary {
        previews: previews.clone(),
        results: Vec::new(),
    };
    combined.results.append(&mut skipped_previews);
    combined.results.extend(first_summary.results.clone());

    if args.canary && first_done && !first_summary.any_failed() && upgradable.len() > 1 {
        let canary_target = &upgradable[0];
        let rest_targets = &upgradable[1..];
        let expect_running = previews
            .iter()
            .find(|p| p.target.name == canary_target.name)
            .is_some_and(|p| p.inventory.services_running);
        if !quiet {
            println!("  {}：灰度观察中，等待 {CANARY_SOAK_SECS} 秒后二次探活确认健康…", canary_target.name);
        }
        std::thread::sleep(Duration::from_secs(CANARY_SOAK_SECS));
        if let Err(err) = upgrade::probe_canary_health(canary_target, expect_running) {
            if !quiet {
                eprintln!("  {}：{err}，中止其余 {} 台升级", canary_target.name, rest_targets.len());
            }
            if let Some(first_res) = combined.results.iter_mut().find(|r| r.name == canary_target.name && !r.skipped) {
                first_res.outcome = err;
            }
            for t in rest_targets {
                combined.results.push(upgrade::Applied {
                    name: t.name.clone(),
                    outcome: "跳过：首台灰度健康检查未通过".into(),
                    report: None,
                    skipped: true,
                    agent_note: None,
                });
            }
            return finish_summary(&combined, args.json);
        }
        if !quiet {
            println!("  {}：灰度观察健康，准备升级其余 {} 台", canary_target.name, rest_targets.len());
        }
        if !args.yes {
            print!("首台健康复查通过，继续升级其余 {} 台吗？[y/N] ", rest_targets.len());
            if !read_yes() {
                for t in rest_targets {
                    combined.results.push(upgrade::Applied {
                        name: t.name.clone(),
                        outcome: "跳过：用户取消继续其余服务器".into(),
                        report: None,
                        skipped: true,
                        agent_note: None,
                    });
                }
                return finish_summary(&combined, args.json);
            }
        }
        let mut rest_opts = opts.clone();
        rest_opts.canary = false;
        let mut dummy = false;
        let rest_summary = upgrade::run_round(&src, rest_targets, agent.as_ref(), &rest_opts, |ev| {
            log_event(&ev, quiet, &mut dummy);
        });
        combined.results.extend(rest_summary.results);
    }

    finish_summary(&combined, args.json)
}

fn finish_summary(summary: &upgrade::Summary, json: bool) -> i32 {
    if json {
        println!("{}", summary.to_json());
    } else {
        println!();
        println!("{}", summarize(summary));
    }
    summary.exit_code()
}

fn log_event(ev: &Event, quiet: bool, first_done: &mut bool) {
    match ev {
        Event::Preview(_) => {}
        Event::Note { name, text } => {
            if !quiet {
                println!("  {name}：{text}");
            }
        }
        Event::Uploading { name, sent, total } => {
            if !quiet {
                println!("  {name}：传 {}/{}", mb(*sent), mb(*total));
            }
        }
        Event::Applying { name, step } => {
            if !quiet {
                println!("  {name}：{step}");
            }
        }
        Event::Applied(r) => {
            if !quiet {
                if r.outcome.is_empty() {
                    let is_noop = r.report.as_ref().is_some_and(|rep| rep.outcome == proto::UpgradeOutcome::NothingToDo);
                    println!("  {}：{}", r.name, if is_noop { "无需更新（已和来源包一致）" } else { "成功" });
                } else {
                    println!("  {}：{}", r.name, r.outcome);
                }
            }
        }
        Event::CanaryReached { name } => {
            if !quiet {
                println!("  {name}：第一台升完了（--canary）");
            }
            *first_done = true;
        }
    }
}

fn read_yes() -> bool {
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).is_ok() && matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// `--watch`（U6）：每 5 秒检查 `release.json`，变化且稳定 30 秒后对启用自动升级的目标升级；
/// 记住失败包指纹不死推；忙时跳过 2 分钟后自动重试。
fn run_watch(args: &Args, source_dir: &Path, store: &ClientStore) -> i32 {
    println!("开始自动监听来源包：{}（稳定 {} 秒后自动触发，按 Ctrl+C 退出）", source_dir.display(), upgrade::WATCH_STABLE_SECS);
    let mut watcher = AutoWatchState::new();
    let mut active_pkg: Option<(String, Source)> = None;
    let mut last_notice_wait = String::new();
    let opts = ApplyOptions {
        wait_idle_secs: args.wait_idle_secs.unwrap_or(300),
        allow_storage_rebuild: args.allow_storage_rebuild,
        ignore_unhealthy: args.ignore_unhealthy,
        overwrite_modified: Vec::new(),
        no_agent: args.no_agent,
        canary: false,
        parallel_uploads: 2,
    };

    loop {
        let now = Instant::now();
        match watcher.poll_source(source_dir, now) {
            WatchTick::Idle => {}
            WatchTick::WaitingStability { secs_left } => {
                let msg = format!("检测到 release.json 变化，等待 {secs_left} 秒稳定期…");
                if msg != last_notice_wait {
                    println!("{msg}");
                    last_notice_wait = msg;
                }
            }
            WatchTick::InvalidSource(e) => {
                eprintln!("来源包暂不可用：{e}");
                active_pkg = None;
            }
            WatchTick::Ready { pkg_sha, source } => {
                if active_pkg.as_ref().map(|(s, _)| s) != Some(&pkg_sha) {
                    println!("来源包已稳定：{} / {}（指纹 {}）", source.release.name, source.release.version, &pkg_sha[..8.min(pkg_sha.len())]);
                    last_notice_wait.clear();
                }
                active_pkg = Some((pkg_sha, source));
            }
        }

        if let Some((pkg_sha, src)) = active_pkg.clone()
            && let Ok(candidates) = load_targets(store, args, true)
        {
            let due = watcher.eligible_targets(&pkg_sha, &candidates, now);
            if !due.is_empty() {
                let agent = if args.no_agent { None } else { upgrade::agent_exe_beside_panel() };
                println!("自动升级触发（{} 台）：{}", due.len(), due.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join("、"));
                let mut dummy = false;
                let summary = upgrade::run_round(&src, &due, agent.as_ref(), &opts, |ev| {
                    log_event(&ev, false, &mut dummy);
                });
                for n in watcher.record_round(&pkg_sha, &summary, Instant::now()) {
                    println!("  [watch] {n}");
                }
            }
        }

        std::thread::sleep(Duration::from_secs(upgrade::WATCH_POLL_SECS));
    }
}

fn load_targets(store: &ClientStore, args: &Args, watch_mode: bool) -> Result<Vec<Target>, i32> {
    let loaded = store.load_servers();
    for n in &loaded.notes {
        eprintln!("（{n}）");
    }
    let entries: Vec<ServerEntry> = loaded.value.servers.clone();
    if entries.is_empty() {
        if !watch_mode {
            eprintln!("服务器列表是空的：先在面板里添加服务器");
        }
        return Err(2);
    }
    let picked: Vec<&ServerEntry> = if args.all {
        if watch_mode {
            entries.iter().filter(|e| e.auto_upgrade).collect()
        } else {
            entries.iter().collect()
        }
    } else {
        let mut out = Vec::new();
        for name in &args.servers {
            match entries.iter().find(|e| &e.name == name) {
                Some(e) => out.push(e),
                None => {
                    if !watch_mode {
                        eprintln!("服务器列表里没有「{name}」");
                    }
                    return Err(2);
                }
            }
        }
        out
    };

    let mut targets = Vec::new();
    for e in &picked {
        let token = match e.token.secret() {
            Some(s) => s.expose().to_string(),
            None => {
                if watch_mode {
                    continue;
                }
                eprintln!("「{}」没有可用的令牌（没填或解不开）：先在面板里填", e.name);
                return Err(2);
            }
        };
        let key = match &e.upgrade_key {
            StoredToken::Present(s) => s.expose().to_string(),
            StoredToken::Unreadable(_) => {
                if watch_mode {
                    continue;
                }
                eprintln!("「{}」的升级密钥解不开：先在面板里重填", e.name);
                return Err(2);
            }
            StoredToken::None => {
                if args.all {
                    // `--all` 下缺升级密钥的交由 preview 标记跳过（退出码 3）
                    String::new()
                } else {
                    if watch_mode {
                        continue;
                    }
                    eprintln!("「{}」没配升级密钥：在服务器上跑 `upgrade-key` 生成，再填进面板", e.name);
                    return Err(2);
                }
            }
        };
        targets.push(Target {
            name: e.name.clone(),
            host: e.address.clone(),
            port: e.port,
            token,
            upgrade_key: key,
            auto_upgrade: e.auto_upgrade,
        });
    }
    Ok(targets)
}

fn check_source(src: &Source) -> Result<(), String> {
    let problems = src.verify();
    if problems.is_empty() {
        return Ok(());
    }
    let mut out = format!("来源包不完整（{} 处）：", problems.len());
    for p in problems.iter().take(5) {
        out += &format!("\n  {p}");
    }
    if problems.len() > 5 {
        out += &format!("\n  ……还有 {} 处", problems.len() - 5);
    }
    Err(out)
}

fn print_preview(p: &upgrade::Preview) {
    let cur = p.inventory.release.as_ref().map(|r| r.version.clone()).unwrap_or_else(|| "（不是发布包）".into());
    if p.can_upgrade() {
        println!(
            "  {:<16} {} → 要换 {} 个部件、传 {}，{}",
            p.target.name,
            cur,
            p.components.len(),
            mb(p.upload_bytes),
            if p.needs_stop { "要停服务约 1 分钟" } else { "不停服务" }
        );
        if let Some(n) = &p.agent_note {
            println!("      提示：{n}");
        }
        if !p.modified.is_empty() {
            println!("      本机改过（不覆盖）：{}", p.modified.join("、"));
        }
    } else {
        println!("  {:<16} 跳过：{}", p.target.name, p.blocked.join("；"));
    }
}

fn summarize(s: &upgrade::Summary) -> String {
    let ok = s.results.iter().filter(|r| !r.skipped && r.outcome.is_empty()).count();
    let rolled = s.results.iter().filter(|r| !r.skipped && r.outcome.contains("换回")).count();
    let failed = s.results.iter().filter(|r| !r.skipped && !r.outcome.is_empty() && !r.outcome.contains("换回")).count();
    let skipped = s.results.iter().filter(|r| r.skipped).count();
    let mut out = format!("成功 {ok} 台");
    if rolled > 0 {
        out += &format!("，已换回 {rolled} 台");
    }
    if failed > 0 {
        out += &format!("，失败 {failed} 台");
    }
    if skipped > 0 {
        out += &format!("，跳过 {skipped} 台");
    }
    for r in &s.results {
        if !r.outcome.is_empty() {
            out += &format!("\n  {}：{}", r.name, r.outcome);
        } else if let Some(note) = &r.agent_note {
            out += &format!("\n  {}：{note}", r.name);
        }
    }
    out
}

fn mb(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", bytes / 1024)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<Args, String> {
        Args::parse(&s.split_whitespace().map(str::to_string).collect::<Vec<_>>())
    }

    #[test]
    fn parses_the_documented_flags() {
        let a = parse("--source D:/pkg --all --canary --yes --json --no-agent --allow-storage-rebuild --ignore-unhealthy --watch --store D:/s --wait-idle 60").unwrap();
        assert_eq!(a.source, Some(PathBuf::from("D:/pkg")));
        assert!(a.all && a.canary && a.yes && a.json && a.no_agent && a.allow_storage_rebuild && a.ignore_unhealthy && a.watch);
        assert_eq!(a.store, Some(PathBuf::from("D:/s")));
        assert_eq!(a.wait_idle_secs, Some(60));
    }

    #[test]
    fn servers_are_split_and_trimmed() {
        // 名字之间可以带空格和空项：`--servers "甲, 乙 ,,丙"`
        let a = Args::parse(&["--servers".to_string(), "甲, 乙 ,,丙".to_string()]).unwrap();
        assert_eq!(a.servers, vec!["甲", "乙", "丙"]);
        assert!(!a.all);
    }

    #[test]
    fn unknown_flag_is_an_error() {
        assert!(parse("--nope").unwrap_err().contains("不认识的参数"));
        assert!(parse("--servers").unwrap_err().contains("--servers"));
        assert!(parse("--source").unwrap_err().contains("--source"));
        assert!(parse("--wait-idle abc").unwrap_err().contains("--wait-idle"));
    }

    #[test]
    fn usage_mentions_exit_codes() {
        let u = Args::usage();
        assert!(u.contains("--source") && u.contains("退出码") && u.contains("--canary") && u.contains("--watch"));
    }
}
