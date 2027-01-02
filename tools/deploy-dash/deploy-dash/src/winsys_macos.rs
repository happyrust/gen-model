//! macOS 没有 Linux 的 /proc。用系统自带的命令取真实的监听进程和资源采样。
use super::{GB, ProcSample, command_output};
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, UNIX_EPOCH};

pub fn listening_port_owners() -> HashMap<u16, u32> {
    deploy_agent::sys::macos::tcp_listeners(None)
        .into_iter()
        .map(|(port, owner)| (port, owner.pid))
        .collect()
}

pub fn proc_sample(pid: u32) -> Option<ProcSample> {
    if pid == 0 {
        return None;
    }
    // lstart 按 UTC 读，避免夏令时和系统语言影响进程身份校验。不读取命令行参数。
    let out = Command::new("/bin/ps").env("LC_ALL", "C").env("TZ", "UTC").args(["-p", &pid.to_string(), "-o", "state=,rss=,time=,lstart="]).stdin(Stdio::null()).output().ok()?;
    parse_sample(std::str::from_utf8(&out.stdout).ok()?)
}

fn parse_sample(s: &str) -> Option<ProcSample> {
    let mut fields = s.split_whitespace();
    let state = fields.next()?;
    let resident = fields.next()?.parse::<u64>().ok()?.checked_mul(1024)?;
    let cpu = fields.next()?.split(':').try_fold(0.0, |n, part| Some(60.0 * n + part.parse::<f64>().ok()?))?;
    let _weekday = fields.next()?;
    let month = fields.next()?;
    let month = "Jan Feb Mar Apr May Jun Jul Aug Sep Oct Nov Dec".split_whitespace().position(|m| m == month)? as u32 + 1;
    let day = fields.next()?.parse().ok()?;
    let mut time = fields.next()?.split(':');
    let hour = time.next()?.parse::<i64>().ok()?;
    let minute = time.next()?.parse::<i64>().ok()?;
    let second = time.next()?.parse::<i64>().ok()?;
    let year = fields.next()?.parse().ok()?;
    let days = deploy_agent::timefmt::days_from_civil(year, month, day);
    let seconds = u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second).ok()?;
    Some(ProcSample {
        alive: !state.starts_with(['Z', 'X']),
        cpu_100ns: (cpu * 10_000_000.0).round() as u64,
        working_set: resident,
        private_bytes: resident,
        created: UNIX_EPOCH.checked_add(Duration::from_secs(seconds)),
    })
}

pub fn memory_status_gb() -> (f64, f64) {
    static TOTAL: OnceLock<f64> = OnceLock::new();
    let total = *TOTAL.get_or_init(|| command_output("/usr/sbin/sysctl", &["-n", "hw.memsize"]).and_then(|n| n.trim().parse::<f64>().ok()).unwrap_or(0.0) / GB);
    let vm = command_output("/usr/bin/vm_stat", &[]).unwrap_or_default();
    let available = available_bytes(&vm).unwrap_or_default() as f64 / GB;
    (available.min(total), total)
}

fn available_bytes(vm: &str) -> Option<u64> {
    let mut lines = vm.lines();
    let size = lines.next()?.split_once("page size of ")?.1.split_whitespace().next()?.parse::<u64>().ok()?;
    // 空闲页和可回收的非活动页。页大小随机器架构而变。
    let mut pages = 0_u64;
    for line in lines {
        if let Some(("Pages free" | "Pages inactive", value)) = line.split_once(':') {
            pages = pages.checked_add(value.trim().trim_end_matches('.').parse().ok()?)?;
        }
    }
    pages.checked_mul(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_include_utc_start_time_and_skip_zombies() {
        let r = parse_sample("Ss 2048 123:45.67  Thu Jan  1 01:02:03 1970").unwrap();
        assert!(r.alive);
        assert_eq!(r.cpu_100ns, 74_256_700_000);
        assert_eq!(r.working_set, 2_097_152);
        assert_eq!(r.created, Some(UNIX_EPOCH + Duration::from_secs(3723)));
        assert!(!parse_sample("Z+ 0 0:00.00 Thu Jan 1 00:00:00 1970").unwrap().alive);
        assert!(parse_sample("").is_none());
    }

    #[test]
    fn available_memory_uses_the_reported_page_size() {
        let vm = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free: 2.\nPages inactive: 7.\nPages active: 8.";
        assert_eq!(available_bytes(vm), Some(9 * 16384));
    }
}
