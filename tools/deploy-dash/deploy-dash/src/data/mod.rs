//! 数据层接口（DASHBOARD-DESIGN 14.4）。界面只认事件和命令。
//! 两个实现：`mock.rs` 模拟数据（自检、截图用）；`stack.rs` 真实服务——起停、生成都跑离线包里的 stack.ps1，
//! 状态由面板自己看端口、健康接口、进程和日志文件。
pub mod mock;
pub mod mock_rooms;
pub mod stack;
#[cfg(feature = "remote")] pub mod remote;
/// 自动升级的数据层（设计 7.2）：预览、传、逐台应用。和 `remote` 一样只在 `remote` 特性下编。
#[cfg(feature = "remote")] pub mod upgrade;

use std::borrow::Cow;
use std::time::{Duration, SystemTime};

use crate::events::UiEvent;
use crate::model::{ProjectForm, Svc};

/// ISO 8601 带时区（`2026-11-12T19:20:03+08:00`、`…03.120Z`）→ `SystemTime`，认不出是 None。
pub fn parse_iso(s: &str) -> Option<SystemTime> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |from: usize, to: usize| s.get(from..to)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (num(0, 4)?, num(5, 7)?, num(8, 10)?, num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut i = 19;
    let mut nanos = 0u32;
    if b.get(i) == Some(&b'.') {
        let start = i + 1;
        i = start;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let digits: String = s[start..i].chars().take(9).collect();
        nanos = format!("{digits:0<9}").parse().ok()?;
    }
    let tz = &s[i..];
    let offset = match tz {
        "Z" | "z" => 0,
        _ if tz.len() == 6 && (tz.starts_with('+') || tz.starts_with('-')) && tz.as_bytes()[3] == b':' => {
            let v = tz.get(1..3)?.parse::<i64>().ok()? * 3600 + tz.get(4..6)?.parse::<i64>().ok()? * 60;
            if tz.starts_with('-') { -v } else { v }
        }
        _ => return None,
    };
    let secs = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se - offset;
    u64::try_from(secs).ok().map(|v| std::time::UNIX_EPOCH + Duration::new(v, nanos))
}

/// 公历日期 → 1970-01-01 起的天数（Howard Hinnant 的算法）。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub trait StackDriver: Send {
    /// 起后台线程，按节奏推事件：快照、指标、后端任务、日志、任务进度。
    fn start(&mut self, events: async_channel::Sender<UiEvent>);
    /// 发一个命令，立刻返回；结果以事件回来（JobStarted / JobFinished / Notice …）。
    fn send(&self, cmd: Command);
    /// 面板退出时调用。`keep_services` 为真时服务留着（DESIGN-REVIEW 乙15 的缺省）。
    fn shutdown(&mut self, keep_services: bool);
    /// 显示在顶栏和状态栏的数据来源说明，例如「模拟数据」。
    fn source_label(&self) -> Cow<'static, str>;
    /// 真实服务（stack）还是模拟数据。界面据此藏起只有模拟才有的菜单项。
    fn is_real(&self) -> bool {
        false
    }
    /// 是否开放单服务停止/重启控制。
    fn can_stop_single_service(&self) -> bool {
        true
    }
    /// 接管并清零全新部署首次自动暂停队列标记。
    fn take_pending_initial_pause(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug)]
pub enum Command {
    Up,
    UpLowMemoryOnce,
    Down { force: bool },
    StartService(Svc),
    RecoverService(Svc, Option<(u64,u64)>),
    StopService { svc: Svc, force: bool },
    RestartService(Svc),
    /// 生成模型：只给点名的库（= `stack init <库号…> [-AllowDegradedRooms]`：解析进数据库并生成模型）。
    /// `allow_degraded_rooms` 为真时，房间参照有缺口也继续，并给 stack 加上 `-AllowDegradedRooms`。
    Init { dbnums: Vec<u32>, allow_degraded_rooms: bool },
    /// 重新初始化房间参照模型（`POST /api/v1/rooms/rebuild`）。
    RebuildRooms,
    /// 重新初始化必备数据（Meta 库，`POST /api/v1/project/meta/reinitialize`，ADR-108）：`None` = 全部。
    ReinitMeta { dbnums: Option<Vec<u32>> },
    Doctor,
    Configure(ProjectForm),
    ListDbnums,
    /// 模拟代理完成初始化后，同步内存中的库状态。
    MarkDbnumsInitialized(Vec<u32>),
    /// 读一次房间清单：结果以 `UiEvent::Rooms` 回来，读不到也要回（带 `state` 和原因）——每个命令必有一个事件。
    ListRooms,
    /// 读一次 `rs-server` `/forward` 测试人员清单：结果以 `UiEvent::RsForwardUsers` 回来。
    ListRsForwardUsers,
    PreviewUpdate(Vec<u32>),
    IncrementalUpdate(Vec<u32>),
    /// 增量同步开（恢复出队）/ 关（暂停出队）：后端 `POST /api/v1/queue/resume|pause`。
    SetIncrements(bool),
    /// 「自动重启」开关（规范 045）：`PUT /v1/watchdog`。界面只在快照里有守护时发，只有经代理的实现认。
    SetWatchdog(bool),
    /// 恢复一个被守护暂停了的服务：`POST /v1/watchdog/resume`。
    ResumeWatchdog(Svc),
    RefreshNow,
    /// 只有模拟实现认。
    InjectFault(Fault),
    /// 只有模拟实现认：切到一个固定场景（自检截图用，数值可重现）。
    Fixture(Fixture),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// rs-server 进程退出（现在）。
    RsServerExit,
    /// 「现场故障」：rs-server 90 秒前退出、磁盘 15 分钟里从 15 GB 掉到 12 GB、后端有 2 条失败。
    FieldIncident,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fixture {
    Unconfigured,
    Stopped,
    /// 已经稳定运行 2 小时 14 分，带 15 分钟健康历史。
    RunningHealthy,
}
