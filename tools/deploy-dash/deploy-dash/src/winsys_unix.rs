//! `winsys` 的 Unix 实现：只做不带界面库的代理用到的几样——监听端口表、进程采样、磁盘和内存余量、
//! 本地时间、子进程输出解码。macOS 的系统采样见 winsys_macos.rs。
//! 函数名和返回值的含义与 Windows 那份（`winsys.rs`）一样，调用的地方不用分系统。
//! 窗口、控制台、Job 这些只有桌面面板用的东西这里没有：桌面面板只在 Windows 上编。

#[cfg(not(target_os = "macos"))]
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;
#[cfg(not(target_os = "macos"))]
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(target_os = "macos")]
#[path = "winsys_macos.rs"]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{listening_port_owners, memory_status_gb, proc_sample};

/// 起子进程用的几个标志只对 Windows 有意义，这里都是 0。
pub const CREATE_NO_WINDOW: u32 = 0;
pub const CREATE_BREAKAWAY_FROM_JOB: u32 = 0;
pub const CREATE_NEW_PROCESS_GROUP: u32 = 0;

/// `std::os::windows::process::CommandExt::creation_flags` 的替身：什么都不做。
pub trait CommandExt {
    fn creation_flags(&mut self, flags: u32) -> &mut Self;
}

impl CommandExt for std::process::Command {
    fn creation_flags(&mut self, _flags: u32) -> &mut Self {
        self
    }
}

/// Linux 在 x86-64 和 arm64 上每秒的时钟滴答数（`getconf CLK_TCK`）和内存页大小。
const CLK_TCK: u64 = 100;
const PAGE_BYTES: u64 = 4096;
const GB: f64 = 1_073_741_824.0;

/// 跑一个很快结束的系统命令，拿回标准输出。起不来、或退出码不是 0，回 None。
fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program).args(args).stdin(std::process::Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `+0800`、`-0330` 这样的写法 → 秒。
fn parse_utc_offset(text: &str) -> Option<i64> {
    let (sign, digits) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i64 = digits[..2].parse().ok()?;
    let minutes: i64 = digits[2..].parse().ok()?;
    Some(sign * (hours * 3600 + minutes * 60))
}

/// 本地时区相对 UTC 的秒数。第一次用的时候问一次 `date +%z`，之后一直用这个值：
/// 代理运行期间时区换了（包括夏令时切换）要重起代理才跟上。问不到时当 UTC。
pub fn local_utc_offset_secs() -> i64 {
    static OFFSET: OnceLock<i64> = OnceLock::new();
    *OFFSET.get_or_init(|| command_output("date", &["+%z"]).and_then(|text| parse_utc_offset(text.trim())).unwrap_or(0))
}

pub fn local_time_hms() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let second_of_day = (now.as_secs() as i64 + local_utc_offset_secs()).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}.{:03}", second_of_day / 3600, second_of_day % 3600 / 60, second_of_day % 60, now.subsec_millis())
}

/// `/proc/<pid>/stat` 里进程名括号后面的各项。第 0 项是状态，第 1 项父进程号，第 11、12 项用户态和内核态的
/// CPU 滴答数，第 19 项启动时刻（开机以来的滴答数），第 21 项常驻内存页数。进程名里可以有空格和括号，所以从最后一个右括号切。
fn stat_fields(pid: u32) -> Option<Vec<String>> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    Some(rest.split_whitespace().map(str::to_string).collect())
}

fn parent_of(pid: u32) -> Option<u32> {
    stat_fields(pid)?.get(1)?.parse().ok()
}

/// 开机时刻（Unix 秒）。和 stack.sh 算进程启动时间用的是同一个数：`/proc/stat` 的 btime。
fn boot_time_secs() -> Option<u64> {
    static BOOT: OnceLock<Option<u64>> = OnceLock::new();
    *BOOT.get_or_init(|| std::fs::read_to_string("/proc/stat").ok()?.lines().find_map(|line| line.strip_prefix("btime ")?.trim().parse().ok()))
}

/// 查 TCP 监听表。`ss` 读不到时（没装 iproute2）退到内核的表，那里只有端口、没有进程号。
pub fn listening_ports() -> HashSet<u16> {
    let mut ports: HashSet<u16> = listening_port_owners().into_keys().collect();
    if ports.is_empty() && !cfg!(target_os = "macos") {
        for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
            let Ok(text) = std::fs::read_to_string(table) else { continue };
            for line in text.lines().skip(1) {
                let fields: Vec<&str> = line.split_whitespace().collect();
                // 第 1 项「本地地址:端口」（十六进制），第 3 项状态，0A 是 LISTEN
                if fields.len() > 3 && fields[3] == "0A" {
                    if let Some(port) = fields[1].rsplit(':').next().and_then(|hex| u16::from_str_radix(hex, 16).ok()) {
                        ports.insert(port);
                    }
                }
            }
        }
    }
    ports
}

/// 监听表：端口 → 监听它的进程号。读 `ss -H -ltnp`。
/// 同一个端口有几个进程在听时（nginx 的主进程和工作进程）取它们共同的父进程，也就是 stack 记着的那一个；
/// 分不出来就取进程号最小的。看不到是谁在听（别的账户的进程、自己又不是 root）时进程号记 0，端口照样算被占着。
#[cfg(not(target_os = "macos"))]
pub fn listening_port_owners() -> HashMap<u16, u32> {
    let mut ports = HashMap::new();
    let Some(text) = command_output("ss", &["-H", "-ltnp"]) else { return ports };
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() != Some("LISTEN") {
            continue;
        }
        // LISTEN <收队列> <发队列> <本地地址:端口> <对端> users:(("名字",pid=N,fd=M),…)
        let Some(port) = fields.nth(2).and_then(|local| local.rsplit(':').next()).and_then(|p| p.parse::<u16>().ok()) else { continue };
        let pids: Vec<u32> = line.split("pid=").skip(1).filter_map(|rest| rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()).collect();
        let owner = match pids.as_slice() {
            [] => 0,
            [only] => *only,
            many => many.iter().copied().find(|&candidate| many.iter().all(|&p| p == candidate || parent_of(p) == Some(candidate))).unwrap_or_else(|| many.iter().copied().min().unwrap_or(0)),
        };
        ports.entry(port).or_insert(owner);
    }
    ports
}

/// 一个进程此刻的采样：活着没有、累计 CPU 时间（100 纳秒）、内存、创建时刻。
/// Linux 上没有和 Windows「私有提交」对应的现成数字，`private_bytes` 和 `working_set` 都是常驻内存。
#[derive(Clone, Copy, Debug)]
pub struct ProcSample {
    pub alive: bool,
    pub cpu_100ns: u64,
    pub working_set: u64,
    pub private_bytes: u64,
    pub created: Option<SystemTime>,
}

/// 按进程号采样。进程不在回 None；已经退出、只是还没被收走的（僵尸）算不活着。
#[cfg(not(target_os = "macos"))]
pub fn proc_sample(pid: u32) -> Option<ProcSample> {
    if pid == 0 {
        return None;
    }
    let fields = stat_fields(pid)?;
    let number = |index: usize| fields.get(index).and_then(|v| v.parse::<u64>().ok());
    let alive = fields.first().is_some_and(|state| state != "Z" && state != "X");
    let cpu_ticks = number(11).unwrap_or(0) + number(12).unwrap_or(0);
    let resident = number(21).unwrap_or(0) * PAGE_BYTES;
    let created = boot_time_secs().zip(number(19)).map(|(boot, start)| UNIX_EPOCH + Duration::from_secs(boot) + Duration::from_millis(start * 1000 / CLK_TCK));
    Some(ProcSample { alive, cpu_100ns: cpu_ticks * (10_000_000 / CLK_TCK), working_set: resident, private_bytes: resident, created })
}

/// 系统盘根路径。
pub const SYS_DISK_ROOT: &str = "/";

/// 某个路径所在文件系统的挂载点（例如 `/`、`/data`）。
pub fn disk_label(path: &Path) -> String {
    command_output("df", &["-Pk", "--", &path.display().to_string()])
        .and_then(|text| text.lines().nth(1)?.split_whitespace().nth(5).map(str::to_string))
        .unwrap_or_else(|| "/".into())
}

/// 某个路径所在文件系统的（可用 GB, 总 GB）。读 `df -Pk`：第二行依次是设备、1K 块总数、已用、可用。
pub fn disk_free_gb(path: &Path) -> Option<(f64, f64)> {
    let text = command_output("df", &["-Pk", "--", &path.display().to_string()])?;
    let mut columns = text.lines().nth(1)?.split_whitespace();
    let total_kb: f64 = columns.nth(1)?.parse().ok()?;
    let available_kb: f64 = columns.nth(1)?.parse().ok()?;
    Some((available_kb * 1024.0 / GB, total_kb * 1024.0 / GB))
}

/// （可用内存 GB, 物理内存总量 GB）。余量和 stack.sh 用的是同一个量：`/proc/meminfo` 的 MemAvailable。
#[cfg(not(target_os = "macos"))]
pub fn memory_status_gb() -> (f64, f64) {
    let Ok(text) = std::fs::read_to_string("/proc/meminfo") else { return (0.0, 0.0) };
    let kb = |key: &str| text.lines().find_map(|line| line.strip_prefix(key)?.split_whitespace().next()?.parse::<f64>().ok()).unwrap_or(0.0);
    (kb("MemAvailable:") * 1024.0 / GB, kb("MemTotal:") * 1024.0 / GB)
}

/// 子进程的输出。Linux 上就是 UTF-8，没有 OEM 代码页这回事。
pub fn decode_oem(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_offsets_parse_with_sign_and_minutes() {
        assert_eq!(parse_utc_offset("+0800"), Some(8 * 3600));
        assert_eq!(parse_utc_offset("-0330"), Some(-(3 * 3600 + 30 * 60)));
        assert_eq!(parse_utc_offset("+0000"), Some(0));
        assert_eq!(parse_utc_offset("0800"), None, "没有正负号不认");
        assert_eq!(parse_utc_offset("+08:00"), None, "只认 date +%z 的写法");
    }

    #[test]
    fn this_process_samples_as_alive_with_a_start_time() {
        let me = proc_sample(std::process::id()).expect("自己总读得到");
        assert!(me.alive);
        assert!(me.working_set > 0);
        let created = me.created.expect("读得到开机时刻就有创建时刻");
        assert!(created <= SystemTime::now(), "创建时刻不会在将来");
        assert!(proc_sample(0).is_none());
    }

    #[test]
    fn a_port_this_test_listens_on_shows_up_with_this_pid() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(listening_ports().contains(&port), "监听表里要有刚开的端口 {port}");
        // 有 ss 的机器上还能读到是谁在听
        if let Some(owner) = listening_port_owners().get(&port) {
            assert_eq!(*owner, std::process::id());
        }
    }

    #[test]
    fn memory_and_disk_report_positive_totals() {
        let (available, total) = memory_status_gb();
        assert!(total > 0.0 && available > 0.0 && available <= total);
        let root = Path::new(SYS_DISK_ROOT);
        let (free, size) = disk_free_gb(root).expect("根目录总问得到");
        assert!(size > 0.0 && free <= size);
        assert_eq!(disk_label(root), "/");
    }
}
