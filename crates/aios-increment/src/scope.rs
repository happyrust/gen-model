use std::collections::VecDeque;

use serde_json::{Value, json};

pub const WATCH_SWITCH: &str = "--watch-dbnum";
pub const WATCH_CONFIG_KEY: &str = "watch_dbnums";

const TRACE_CAPACITY: usize = 4096;
pub const TRACE_PREFIX: &str = "AIOS-TRACE";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Config,
    Cli,
}

impl Origin {
    pub fn describe(self) -> String {
        match self {
            Origin::Config => format!("DbOption.toml 的 {WATCH_CONFIG_KEY}"),
            Origin::Cli => format!("命令行 {WATCH_SWITCH}"),
        }
    }
}

pub fn parse_dbnum_list(raw: &str, switch: &str) -> Result<Vec<u32>, String> {
    let mut parsed = Vec::new();
    for token in raw.split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let dbnum = token
            .parse::<u32>()
            .map_err(|_| format!("{switch} 里的 `{token}` 不是合法的 dbnum"))?;
        if !parsed.contains(&dbnum) {
            parsed.push(dbnum);
        }
    }
    if parsed.is_empty() {
        return Err(format!("{switch} 至少要给一个 dbnum"));
    }
    Ok(parsed)
}

pub fn parse_watch_dbnums(raw: &str) -> Result<Vec<u32>, String> {
    parse_dbnum_list(raw, WATCH_SWITCH)
}

pub fn parse_debug_dbnums(raw: &str) -> Result<Vec<u32>, String> {
    parse_dbnum_list(raw, "--debug-dbnum")
}

fn render_dbnums(dbnums: &[u32]) -> String {
    dbnums
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchPolicy {
    dbnums: Vec<u32>,
    origin: Origin,
}

impl Default for WatchPolicy {
    fn default() -> Self {
        Self {
            dbnums: Vec::new(),
            origin: Origin::Config,
        }
    }
}

impl WatchPolicy {
    pub fn unrestricted() -> Self {
        Self::default()
    }

    pub fn new(dbnums: Vec<u32>, origin: Origin) -> Self {
        Self { dbnums, origin }
    }

    pub fn from_config(dbnums: Vec<u32>) -> Self {
        Self::new(dbnums, Origin::Config)
    }

    pub fn from_cli(dbnums: Vec<u32>) -> Self {
        Self::new(dbnums, Origin::Cli)
    }

    pub fn set_cli_dbnums(&mut self, dbnums: Vec<u32>) {
        self.dbnums = dbnums;
        self.origin = Origin::Cli;
    }

    pub fn set(&mut self, dbnums: Vec<u32>, origin: Origin) {
        self.dbnums = dbnums;
        self.origin = origin;
    }

    pub fn resolved(&self) -> (Vec<u32>, Origin) {
        (self.dbnums.clone(), self.origin)
    }

    pub fn dbnums(&self) -> Vec<u32> {
        self.dbnums.clone()
    }

    pub fn active(&self) -> bool {
        !self.dbnums.is_empty()
    }

    pub fn admits(&self, dbnum: u32) -> bool {
        self.dbnums.is_empty() || self.dbnums.contains(&dbnum)
    }

    pub fn excluded_reason(&self, dbnum: u32) -> String {
        format!(
            "本进程按 {WATCH_CONFIG_KEY} {} 限定监听范围（来自{}），跳过数据库 {dbnum}\
             （这是监听限定，不是 MDB 范围判定）",
            render_dbnums(&self.dbnums),
            self.origin.describe()
        )
    }

    pub fn mode_notice(&self) -> Option<String> {
        (!self.dbnums.is_empty()).then(|| {
            format!(
                "本进程处于监听限定模式：增量数据批次与本进程模型工作单只处理 {WATCH_CONFIG_KEY} {} 里的库，\
                 其余数据批次与本进程模型工作单（DESI、CATA 等非 SYS meta）一律跳过；\
                 SYS meta（SYST/DICT/COMM/MISC/GLB/GLOB）不受限制。限定来自{}——\
                 这是被显式收窄的范围，不是完整运行状态。",
                render_dbnums(&self.dbnums),
                self.origin.describe()
            )
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TracePoint {
    Scan,
    Enqueue,
    Freeze,
    Route,
    Collect,
    Terminal,
}

impl TracePoint {
    pub fn as_str(self) -> &'static str {
        match self {
            TracePoint::Scan => "scan",
            TracePoint::Enqueue => "enqueue",
            TracePoint::Freeze => "freeze",
            TracePoint::Route => "route",
            TracePoint::Collect => "collect",
            TracePoint::Terminal => "terminal",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DebugTraceBuffer {
    dbnums: Vec<u32>,
    records: VecDeque<Value>,
    dropped: u64,
}

impl DebugTraceBuffer {
    pub fn new(dbnums: Vec<u32>) -> Self {
        Self {
            dbnums,
            records: VecDeque::new(),
            dropped: 0,
        }
    }

    pub fn set_dbnums(&mut self, dbnums: Vec<u32>) {
        self.dbnums = dbnums;
    }

    pub fn dbnums(&self) -> Vec<u32> {
        self.dbnums.clone()
    }

    pub fn active(&self) -> bool {
        !self.dbnums.is_empty()
    }

    pub fn admits(&self, dbnum: u32) -> bool {
        self.dbnums.is_empty() || self.dbnums.contains(&dbnum)
    }

    pub fn excluded_reason(&self, dbnum: u32) -> String {
        format!(
            "本进程按 --debug-dbnum {} 限定，跳过数据库 {dbnum}（这是调试限定，不是 MDB 范围判定）",
            render_dbnums(&self.dbnums)
        )
    }

    pub fn mode_notice(&self) -> Option<String> {
        (!self.dbnums.is_empty()).then(|| {
            format!(
                "本进程处于调试限定模式：数据批次只处理 --debug-dbnum {}，其余数据批次\
                 （DESI、CATA 等非 SYS meta）一律跳过；SYS meta（SYST/DICT/COMM/MISC/GLB/GLOB）\
                 不受限制。这不是正常运行状态。",
                render_dbnums(&self.dbnums)
            )
        })
    }

    pub fn trace_at(
        &mut self,
        point: TracePoint,
        dbnum: u32,
        now_rfc3339: &str,
        fields: impl FnOnce() -> Value,
    ) -> Option<Value> {
        if !self.admits_trace(dbnum) {
            return None;
        }
        let record = json!({
            "at": now_rfc3339,
            "point": point.as_str(),
            "dbnum": dbnum,
            "fields": fields(),
        });
        self.push_record(record.clone());
        Some(record)
    }

    pub fn admits_trace(&self, dbnum: u32) -> bool {
        !self.dbnums.is_empty() && self.dbnums.contains(&dbnum)
    }

    pub fn push_record(&mut self, record: Value) {
        if self.records.len() == TRACE_CAPACITY {
            self.records.pop_front();
            self.dropped += 1;
        }
        self.records.push_back(record);
    }

    pub fn snapshot(&self, dbnum: Option<u32>, limit: usize) -> Value {
        let mut records: Vec<&Value> = self
            .records
            .iter()
            .filter(|record| {
                dbnum.is_none_or(|wanted| {
                    record.get("dbnum").and_then(Value::as_u64) == Some(u64::from(wanted))
                })
            })
            .collect();
        if limit > 0 && records.len() > limit {
            records.drain(..records.len() - limit);
        }
        json!({
            "debug_dbnums": self.dbnums,
            "capacity": TRACE_CAPACITY,
            "dropped": self.dropped,
            "returned": records.len(),
            "records": records,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_parser_names_this_switch_in_its_errors() {
        assert_eq!(parse_watch_dbnums(" 7998 , 8000 ").unwrap(), vec![7998, 8000]);
        assert_eq!(parse_watch_dbnums("7998,7998").unwrap(), vec![7998]);
        let error = parse_watch_dbnums("799x").unwrap_err();
        assert!(error.contains(WATCH_SWITCH), "{error}");
        assert!(!error.contains("--debug-dbnum"), "{error}");
        assert!(parse_watch_dbnums("").is_err());
    }

    #[test]
    fn an_empty_watch_scope_admits_everything() {
        let policy = WatchPolicy::from_config(Vec::new());
        for dbnum in [0, 1, 7997, 7998, 8000, u32::MAX] {
            assert!(policy.admits(dbnum));
        }
        assert!(!policy.active());
        assert_eq!(policy.mode_notice(), None);
    }

    #[test]
    fn a_watch_scope_admits_only_its_members() {
        let policy = WatchPolicy::from_config(vec![7998, 8000]);
        assert!(policy.admits(7998) && policy.admits(8000));
        assert!(!policy.admits(7997) && !policy.admits(8191));
        assert!(policy.active());
    }

    #[test]
    fn the_command_line_wins_over_the_configured_list() {
        let mut policy = WatchPolicy::from_config(vec![7998]);
        policy.set_cli_dbnums(vec![8000]);
        assert!(policy.admits(8000) && !policy.admits(7998));
        assert_eq!(policy.resolved().1, Origin::Cli);
    }

    #[test]
    fn every_watch_announcement_names_where_the_narrowing_came_from() {
        for (origin, needle) in [
            (Origin::Config, WATCH_CONFIG_KEY),
            (Origin::Cli, WATCH_SWITCH),
        ] {
            let policy = WatchPolicy::new(vec![7998], origin);
            let notice = policy.mode_notice().expect("notice");
            assert!(notice.contains(needle), "{notice}");
            let excluded = policy.excluded_reason(7997);
            assert!(excluded.contains(needle), "{excluded}");
        }
    }

    #[test]
    fn the_watch_exclusion_has_a_voice_of_its_own() {
        let policy = WatchPolicy::from_config(vec![7998]);
        let reason = policy.excluded_reason(7997);
        assert!(reason.contains(WATCH_CONFIG_KEY), "{reason}");
        assert!(!reason.contains("不在本期执行范围"), "{reason}");
        assert!(!reason.contains("--debug-dbnum"), "{reason}");
    }

    #[test]
    fn debug_dbnum_lists_parse_and_reject_invalid() {
        assert_eq!(parse_debug_dbnums("7998").unwrap(), vec![7998]);
        assert_eq!(parse_debug_dbnums(" 7998 , 8000 ").unwrap(), vec![7998, 8000]);
        assert_eq!(parse_debug_dbnums("7998,7998").unwrap(), vec![7998]);
        assert!(parse_debug_dbnums("799x").is_err());
        assert!(parse_debug_dbnums("").is_err());
        assert!(parse_debug_dbnums(" , ").is_err());
    }

    #[test]
    fn an_empty_debug_scope_admits_everything() {
        let buf = DebugTraceBuffer::default();
        for dbnum in [0, 1, 7997, 7998, 8000, u32::MAX] {
            assert!(buf.admits(dbnum));
        }
        assert!(!buf.active());
        assert_eq!(buf.mode_notice(), None);
    }

    #[test]
    fn a_debug_scope_admits_only_its_members_and_names_switch() {
        let buf = DebugTraceBuffer::new(vec![7998, 8000]);
        assert!(buf.admits(7998) && buf.admits(8000));
        assert!(!buf.admits(7997) && !buf.admits(8191));
        assert!(buf.active());
        assert!(buf.mode_notice().is_some_and(|n| n.contains("7998,8000")));
        let reason = buf.excluded_reason(7997);
        assert!(reason.contains("--debug-dbnum"), "{reason}");
        assert!(reason.contains("不是 MDB 范围判定"), "{reason}");
    }

    #[test]
    fn the_ring_evicts_the_oldest_and_counts_what_it_dropped() {
        let mut buf = DebugTraceBuffer::new(vec![7998]);
        for seq in 0..TRACE_CAPACITY + 5 {
            buf.trace_at(TracePoint::Scan, 7998, "2026-12-06T00:00:00+08:00", || json!({ "seq": seq }));
        }
        let snap = buf.snapshot(Some(7998), 0);
        assert_eq!(snap["dropped"], 5);
        assert_eq!(snap["returned"], TRACE_CAPACITY);
        assert_eq!(snap["records"][0]["fields"]["seq"], 5);
    }

    #[test]
    fn tracing_ignores_dbnums_outside_the_debug_scope_and_when_inactive() {
        let mut inactive = DebugTraceBuffer::default();
        assert!(inactive.trace_at(TracePoint::Scan, 7998, "t", || panic!("inactive")).is_none());
        assert_eq!(inactive.snapshot(None, 0)["returned"], 0);

        let mut scoped = DebugTraceBuffer::new(vec![7998]);
        assert!(scoped.trace_at(TracePoint::Scan, 7997, "t", || panic!("outside")).is_none());
        assert!(scoped.trace_at(TracePoint::Scan, 7998, "t", || json!({})).is_some());
        assert_eq!(scoped.snapshot(None, 0)["returned"], 1);
    }
}
