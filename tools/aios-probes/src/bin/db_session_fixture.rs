//! 通用会话快照夹具管线（阶段一）：`pack` 把「录制产物 + 源 DB 文件」打成便携夹具，
//! `verify` 对夹具目录做零外部依赖的离线复验。
//! 方案：docs/plans/2026-08-12-db8000-session-snapshot-fixture-test-plan.md §1。
//! Issue #19 的专用实现（`db8000_two_delete_fixture`）保持冻结作回归；通用模块
//! db_session_fixture pack --recording <recording.json> --out <夹具目录> [--source <db文件>]
//! db_session_fixture replay-init --fixture <夹具目录> | --source <终稿> --to <sesno> --out <工作文件> [--allow-hardlink]
//! db_session_fixture replay-step --fixture <夹具目录> | --source <终稿> --work <工作文件> --to <sesno> [--half pages|header] [--rollback] [--allow-hardlink]
//! `replay-*` 是 L2 回放夹具的文件半边（计划 2026-10-25 §3.1）：把工作文件就地推到下一个会话，文件身份不变。

#![cfg_attr(windows, feature(windows_by_handle))]

#[path = "db_session_fixture/archive_util.rs"]
mod archive_util;
#[path = "db_session_fixture/format.rs"]
mod format;
#[path = "db_session_fixture/pipeline.rs"]
mod pipeline;
#[path = "db_session_fixture/replay.rs"]
mod replay;
#[path = "db_session_fixture/session_cut.rs"]
mod session_cut;

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(about = "通用 PDMS 会话快照夹具：打包（pack）与离线复验（verify）")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// recording.json + 源 DB 文件 → 夹具目录（zip 只装最终文件）
    Pack {
        /// 源 DB 文件；缺省用 recording.json 的 source 字段
        #[arg(long)]
        source: Option<PathBuf>,
        #[arg(long)]
        recording: PathBuf,
        #[arg(long)]
        out: PathBuf,
        /// 与 recording.dbnum 交叉核对（防拿错文件打进错库的夹具）
        #[arg(long)]
        dbnum: Option<u32>,
        /// 覆盖已存在的夹具目录（仅限带 manifest.json 的目录或空目录）
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    Verify {
        #[arg(long)]
        fixture: PathBuf,
    },
    Inspect {
        #[arg(long)]
        source: PathBuf,
    },
    /// 逐会话核实只读登录仅更新既有 DBMDAT，禁止用后续业务版本冒充原版。
    LoginOnly {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        from: u32,
        #[arg(long)]
        to: u32,
    },
    ReplayInit {
        /// 夹具目录（manifest.json + zip）
        #[arg(long)]
        fixture: Option<PathBuf>,
        #[arg(long)]
        source: Option<PathBuf>,
        #[arg(long)]
        to: u32,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = false)]
        allow_hardlink: bool,
    },
    /// L2 回放：把工作文件就地推到会话 `to`（追加页 + 改头，文件身份不变）
    ReplayStep {
        #[arg(long)]
        fixture: Option<PathBuf>,
        #[arg(long)]
        source: Option<PathBuf>,
        #[arg(long)]
        work: PathBuf,
        #[arg(long)]
        to: u32,
        /// 半截：`pages`（只追加页、头不动）或 `header`（只改头、页不动）
        #[arg(long)]
        half: Option<String>,
        #[arg(long, default_value_t = false)]
        rollback: bool,
        #[arg(long, default_value_t = false)]
        allow_hardlink: bool,
    },
}

fn main() -> anyhow::Result<()> {
    match Args::parse().command {
        Command::Pack {
            source,
            recording,
            out,
            dbnum,
            force,
        } => {
            let report = pipeline::pack(source.as_deref(), &recording, &out, dbnum, force)?;
            report.print(&out);
        }
        Command::Verify { fixture } => {
            let report = pipeline::verify_fixture(&fixture)?;
            report.print(&fixture);
        }
        Command::Inspect { source } => {
            let report = pipeline::inspect(&source)?;
            println!("{}", serde_json::to_string(&report)?);
        }
        Command::LoginOnly { source, from, to } => {
            anyhow::ensure!(from > 0 && from < to, "会话范围无效");
            let ok = aios_database::increment_verification::login_only(&source, from, to)?;
            println!("{}", serde_json::json!({"from": from, "to": to, "login_only": ok}));
        }
        Command::ReplayInit {
            fixture,
            source,
            to,
            out,
            allow_hardlink,
        } => {
            let final_bytes = replay::load_final(fixture.as_deref(), source.as_deref())?;
            let hard_links = replay::HardLinks::from_flag(allow_hardlink);
            replay::replay_init(&final_bytes, to, &out, hard_links)?.print();
        }
        Command::ReplayStep {
            fixture,
            source,
            work,
            to,
            half,
            rollback,
            allow_hardlink,
        } => {
            let final_bytes = replay::load_final(fixture.as_deref(), source.as_deref())?;
            let half = half.as_deref().map(replay::Half::parse).transpose()?;
            let hard_links = replay::HardLinks::from_flag(allow_hardlink);
            replay::replay_step(&final_bytes, &work, to, half, rollback, hard_links)?.print();
        }
    }
    Ok(())
}
