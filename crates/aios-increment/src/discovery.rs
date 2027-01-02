use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use crate::dbnum_state::{DbnumState, FileAnomaly, ScanVerdict};
use crate::effects::ReinitCause;
use crate::phase::{DataPhase, collapse_extract_families};

pub const PROJECT_RUNTIME_SYS_TYPES: [&str; 5] = ["SYST", "COMM", "MISC", "GLB", "GLOB"];
pub const DEFAULT_WATCH_SETTLE_MS: u64 = 350;
pub const MAX_WATCH_SETTLE_MS: u64 = 2000;
pub const DEFAULT_WATCH_HEADER_PROBE_FALLBACK_SECS: u64 = 5;

pub fn is_project_runtime_db_file_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() > 3
        && bytes[..3].iter().all(u8::is_ascii_alphabetic)
        && matches!(
            name[3..].to_ascii_lowercase().as_str(),
            "sys" | "com" | "mis" | "glb"
        )
}

pub fn is_pdms_db_file_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() <= 3 || !bytes[..3].iter().all(u8::is_ascii_alphabetic) {
        return false;
    }
    let rest = &name[3..];
    if is_project_runtime_db_file_name(name) {
        return true;
    }
    let (dbnum, seq) = match rest.split_once('_') {
        Some((dbnum, seq)) => (dbnum, Some(seq)),
        None => (rest, None),
    };
    if dbnum.is_empty() || !dbnum.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    seq.is_none_or(|seq| seq.len() == 4 && seq.bytes().all(|b| b.is_ascii_digit()))
}

pub fn should_exclude_file(file_path: &Path) -> bool {
    if let Some(ext_str) = file_path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext_str.to_lowercase();
        let excluded_extensions = [
            "com", "exe", "dll", "sys", "tmp", "temp", "log", "bak", "backup", "old", "cache",
            "lock", "pid", "swp", "swo", "~",
        ];
        if excluded_extensions.contains(&ext_lower.as_str()) {
            log::debug!("排除文件（扩展名）: {:?}", file_path);
            return true;
        }
    }

    if let Some(name_str) = file_path.file_name().and_then(|n| n.to_str()) {
        let name_lower = name_str.to_lowercase();
        let excluded_patterns = ["thumbs.db", "desktop.ini", ".ds_store", "~$"];
        for pattern in &excluded_patterns {
            if pattern.starts_with("~$") && name_lower.starts_with("~$") {
                log::debug!("排除文件（临时文件）: {:?}", file_path);
                return true;
            } else if name_lower == *pattern {
                log::debug!("排除文件（系统文件）: {:?}", file_path);
                return true;
            }
        }
        if name_lower.ends_with(".incoming")
            || name_lower.ends_with(".bak")
            || name_lower.contains(".bak.")
        {
            log::debug!("排除文件（中继落盘临时文件）: {:?}", file_path);
            return true;
        }
        if name_str.starts_with('.') && name_str.len() > 1 {
            log::debug!("排除文件（隐藏文件）: {:?}", file_path);
            return true;
        }
    }

    false
}

pub fn is_candidate_db_file(path: &Path) -> bool {
    if should_exclude_file(path) {
        return false;
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        log::debug!("跳过文件名无法解析为 UTF-8 的条目: {}", path.display());
        return false;
    };
    if !is_pdms_db_file_name(name) {
        log::debug!("跳过不合 AVEVA 库命名的文件（副本 / 备份 / 杂项）: {name}");
        return false;
    }
    true
}

pub fn is_foreign_runtime_sys_for(main_project: &str, project: &str, db_type: &str) -> bool {
    PROJECT_RUNTIME_SYS_TYPES.contains(&db_type)
        && !project.trim().eq_ignore_ascii_case(main_project.trim())
}

pub fn is_foreign_design_data_for(main_project: &str, project: &str, db_type: &str) -> bool {
    (db_type.eq_ignore_ascii_case("DESI") || db_type.eq_ignore_ascii_case("ISOD"))
        && !project.trim().eq_ignore_ascii_case(main_project.trim())
}

pub fn duplicate_dbnums(
    entries: impl IntoIterator<Item = (String, u32, PathBuf)>,
) -> HashSet<(String, u32)> {
    collapse_extract_families(entries).duplicate_keys
}

pub fn subset_selects(
    selection: Option<&BTreeSet<u32>>,
    db_type: &str,
    dbnum: u32,
) -> bool {
    let Some(selection) = selection else {
        return true;
    };
    if DataPhase::of_db_type(db_type) != DataPhase::Design {
        return true;
    }
    selection.contains(&dbnum)
}

pub fn parse_native_events_flag(raw: Option<&str>) -> bool {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    match trimmed.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => {
            log::warn!(
                "[watch] 无法识别 AIOS_WATCH_NATIVE_EVENTS={trimmed:?}，禁用原生通知"
            );
            false
        }
    }
}

pub fn parse_watch_settle_ms(raw: Option<&str>) -> u64 {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u64>().ok())
        .map(|ms| ms.min(MAX_WATCH_SETTLE_MS))
        .unwrap_or(DEFAULT_WATCH_SETTLE_MS)
}

pub fn parse_header_probe_secs(
    raw: Option<&str>,
    native_failed: bool,
    has_watch_dbnums: bool,
) -> u64 {
    if let Some(secs) = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u64>().ok())
    {
        return secs;
    }
    if native_failed && has_watch_dbnums {
        DEFAULT_WATCH_HEADER_PROBE_FALLBACK_SECS
    } else {
        0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanGate {
    Proceed,
    Blocked,
    Reinit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanCheck {
    pub gate: ScanGate,
    pub previous_observed_sesno: i32,
}

pub fn scan_gate_for(verdict: &ScanVerdict) -> ScanGate {
    match &verdict.anomaly {
        None | Some(FileAnomaly::PathMigrated { .. }) => ScanGate::Proceed,
        Some(FileAnomaly::Rollback { .. }) => ScanGate::Reinit,
        Some(
            FileAnomaly::TypeChanged { .. }
            | FileAnomaly::Duplicate { .. }
            | FileAnomaly::Missing { .. }
            | FileAnomaly::ForeignProject { .. }
            | FileAnomaly::NameChanged { .. },
        ) => ScanGate::Blocked,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepSurface {
    Full,
    RemountedSubset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangedFileDisposition {
    DesignInScope,
    CatalogueObserve,
    SkipForeignOrOutOfScope,
    WatchExcluded,
    DebugExcluded,
    OutOfScope,
    InScopeSysMeta,
}

pub fn is_unchanged_sys_meta_state_with(
    state: &DbnumState,
    same_path: bool,
    project: &str,
    db_type: &str,
    file_size: u64,
    file_latest_sesno: u32,
) -> bool {
    let same_project = state.owner_project.trim().is_empty()
        || state.owner_project.trim().eq_ignore_ascii_case(project.trim());
    same_path
        && same_project
        && state.db_type.eq_ignore_ascii_case(db_type)
        && state.file_size == file_size
        && state.file_latest_sesno == file_latest_sesno as i32
        && state.applied_sesno == file_latest_sesno as i32
}

pub fn is_runtime_sys_append_without_sesno_change_with(
    state: &DbnumState,
    same_path: bool,
    project: &str,
    db_type: &str,
    file_size: u64,
    file_latest_sesno: u32,
) -> bool {
    if !matches!(
        db_type.to_ascii_uppercase().as_str(),
        "COMM" | "MISC" | "GLB" | "GLOB"
    ) {
        return false;
    }
    let same_project = state.owner_project.trim().is_empty()
        || state.owner_project.trim().eq_ignore_ascii_case(project.trim());
    same_path
        && same_project
        && state.db_type.eq_ignore_ascii_case(db_type)
        && file_size >= state.file_size
        && state.applied_sesno > 0
        && state.file_latest_sesno == file_latest_sesno as i32
        && state.applied_sesno == file_latest_sesno as i32
}

pub fn is_unchanged_caught_up_desi_state(
    state: &DbnumState,
    project: &str,
    path: &Path,
    db_type: &str,
    file_size: u64,
    file_latest_sesno: u32,
) -> bool {
    let same_path = state.file_path == path.display().to_string();
    let same_project = !state.owner_project.trim().is_empty()
        && state.owner_project.trim().eq_ignore_ascii_case(project.trim());
    let same_type = state.db_type.eq_ignore_ascii_case(db_type);
    let same_size = state.file_size == file_size;
    let same_sesno = state.file_latest_sesno == file_latest_sesno as i32;
    let caught_up = state.initialized
        && state.applied_sesno > 0
        && file_latest_sesno as i32 == state.applied_sesno;
    same_path && same_project && same_type && same_size && same_sesno && caught_up
}

pub fn has_data_backing(
    applied_sesno: i32,
    has_any_data: bool,
    confirmed_empty_baseline_sesno: Option<i32>,
) -> bool {
    has_any_data || confirmed_empty_baseline_sesno == Some(applied_sesno)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReinitWipeDecision {
    Skip(String),
    Wipe(String),
    Proceed,
}

pub fn reinit_wipe_decision(
    cause: Option<ReinitCause>,
    block_reason: Option<String>,
    requires_reinit: bool,
) -> ReinitWipeDecision {
    match block_reason {
        Some(reason) if requires_reinit => {
            ReinitWipeDecision::Wipe(format!("检测到回退（{reason}）"))
        }
        Some(reason) => ReinitWipeDecision::Skip(reason),
        None => match cause {
            Some(ReinitCause::Manual) => ReinitWipeDecision::Wipe("人工重新解析".to_owned()),
            Some(ReinitCause::InterruptedWrite) => {
                ReinitWipeDecision::Wipe("上次写入未完成".to_owned())
            }
            Some(ReinitCause::SourceReplacement) => {
                ReinitWipeDecision::Wipe("旧冻结源已被替代".to_owned())
            }
            Some(ReinitCause::Rollback) | None => ReinitWipeDecision::Proceed,
        },
    }
}

pub fn merged_watermark_wipe_reason(
    chain_sesnos: &[u32],
    applied_sesno: i64,
    model_floor: Option<i64>,
    file_latest_sesno: i64,
) -> Option<String> {
    if applied_sesno <= 0 || file_latest_sesno <= applied_sesno {
        return None;
    }
    let retained = |sesno: i64| chain_sesnos.iter().any(|n| i64::from(*n) == sesno);
    if !retained(applied_sesno) {
        return Some(format!(
            "数据水位 {applied_sesno} 已被 MERGE CHANGES 并掉，不在文件会话链上"
        ));
    }
    match model_floor {
        Some(floor) if floor > 0 && floor < applied_sesno && !retained(floor) => Some(format!(
            "模型水位 {floor} 已被 MERGE CHANGES 并掉，不在文件会话链上"
        )),
        _ => None,
    }
}

pub fn needs_initial_load(
    applied_sesno: i32,
    file_latest_sesno: i32,
    has_any_data: bool,
    confirmed_empty_baseline_sesno: Option<i32>,
) -> bool {
    file_latest_sesno > 0
        && (applied_sesno == 0
            || !has_data_backing(applied_sesno, has_any_data, confirmed_empty_baseline_sesno))
}

pub fn baseline_needs_full_parse(pe_count: usize, applied_sesno: i32) -> bool {
    pe_count == 0 || applied_sesno == 0
}

pub fn baseline_has_uncommitted_rows(pe_count: usize, applied_sesno: i32) -> bool {
    pe_count > 0 && applied_sesno == 0
}

pub fn baseline_parse_matches(
    pe_count: usize,
    root_count: usize,
    parsed_count: usize,
) -> bool {
    pe_count.checked_sub(root_count) == Some(parsed_count)
}

pub fn baseline_parse_confirmed_empty(
    parsed_count: Option<usize>,
    pe_count: usize,
    root_count: usize,
) -> bool {
    parsed_count == Some(0) && baseline_parse_matches(pe_count, root_count, 0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupRoomDbnumSkip {
    OutOfWatchScope,
    OutOfDebugScope,
    Parked { cause: String },
}

pub fn startup_room_dbnum_skip_with<W, D, P>(
    dbnum: u32,
    file_latest_sesno: i32,
    watch_admits: W,
    debug_admits: D,
    parked_cause: P,
) -> Option<StartupRoomDbnumSkip>
where
    W: FnOnce(u32) -> bool,
    D: FnOnce(u32) -> bool,
    P: FnOnce(u32, i32) -> Option<String>,
{
    if !watch_admits(dbnum) {
        return Some(StartupRoomDbnumSkip::OutOfWatchScope);
    }
    if !debug_admits(dbnum) {
        return Some(StartupRoomDbnumSkip::OutOfDebugScope);
    }
    if let Some(cause) = parked_cause(dbnum, file_latest_sesno) {
        return Some(StartupRoomDbnumSkip::Parked { cause });
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupRoomDbnumAction {
    SkipUpToDate,
    ApplyWindow { applied_sesno: i32 },
    ModelOnly { model_start_sesno: i32 },
}

pub fn startup_room_dbnum_action(
    initialized: bool,
    applied_sesno: i32,
    model_sesno: i32,
    file_latest_sesno: i32,
    has_any_pe_row: bool,
    confirmed_empty_baseline_sesno: Option<i32>,
) -> StartupRoomDbnumAction {
    if file_latest_sesno <= 0 {
        return StartupRoomDbnumAction::SkipUpToDate;
    }
    if !initialized || applied_sesno < file_latest_sesno {
        return StartupRoomDbnumAction::ApplyWindow {
            applied_sesno: if initialized { applied_sesno.max(0) } else { 0 },
        };
    }
    if applied_sesno > 0
        && !has_any_pe_row
        && confirmed_empty_baseline_sesno != Some(applied_sesno)
    {
        return StartupRoomDbnumAction::ApplyWindow { applied_sesno: 0 };
    }
    if model_sesno < file_latest_sesno {
        return StartupRoomDbnumAction::ModelOnly {
            model_start_sesno: model_sesno.max(0),
        };
    }
    StartupRoomDbnumAction::SkipUpToDate
}

pub fn sessions_merged_after(range_sesnos: &[u32], previous_observed: i32) -> Vec<u32> {
    range_sesnos
        .iter()
        .copied()
        .filter(|&s| (s as i64) > previous_observed as i64)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_file_candidate_and_exclusion_filters() {
        for name in [
            "ams1112_0001",
            "acp250705_0001",
            "TES1000_0001",
            "ams3001",
            "zdj7209",
            "amssys",
            "amscom",
            "amsmis",
            "jeuglb",
            "TESsys",
            "TESglb",
        ] {
            assert!(is_candidate_db_file(Path::new(name)), "{name}");
        }
        for name in [
            "ams1112_0001 copy",
            "ams1112_0001_old",
            "ams7334_0001.incoming",
            "ams7334_0001.bak.s12",
            "debug.log",
            "thumbs.db",
            ".gitignore",
            "ams000.7z",
            "_0001",
        ] {
            assert!(!is_candidate_db_file(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn discovery_scan_gate_and_reinit_wipe_decisions() {
        let gate = |anomaly| scan_gate_for(&ScanVerdict { prior: None, anomaly });
        assert_eq!(gate(None), ScanGate::Proceed);
        assert_eq!(
            gate(Some(FileAnomaly::PathMigrated {
                old_path: "/a".into(),
                new_path: "/b".into(),
            })),
            ScanGate::Proceed
        );
        assert_eq!(
            gate(Some(FileAnomaly::Rollback {
                file_latest_sesno: 1,
                applied_sesno: 2,
                file_latest_sesno_time: None,
                applied_sesno_time: None,
            })),
            ScanGate::Reinit
        );
        assert_eq!(
            gate(Some(FileAnomaly::Missing {
                path: "/gone".into()
            })),
            ScanGate::Blocked
        );

        assert_eq!(
            reinit_wipe_decision(Some(ReinitCause::Manual), None, false),
            ReinitWipeDecision::Wipe("人工重新解析".to_owned())
        );
        assert_eq!(
            reinit_wipe_decision(None, None, false),
            ReinitWipeDecision::Proceed
        );
        assert_eq!(
            reinit_wipe_decision(Some(ReinitCause::Manual), Some("类型变更".into()), false),
            ReinitWipeDecision::Skip("类型变更".into())
        );
    }

    #[test]
    fn discovery_startup_room_baseline_and_backing_predicates() {
        assert_eq!(
            startup_room_dbnum_action(false, 0, 0, 50, false, None),
            StartupRoomDbnumAction::ApplyWindow { applied_sesno: 0 }
        );
        assert_eq!(
            startup_room_dbnum_action(true, 50, 50, 50, false, Some(50)),
            StartupRoomDbnumAction::SkipUpToDate
        );
        assert_eq!(
            startup_room_dbnum_action(true, 50, 30, 50, true, None),
            StartupRoomDbnumAction::ModelOnly {
                model_start_sesno: 30
            }
        );
        assert!(needs_initial_load(10, 12, false, None));
        assert!(!needs_initial_load(10, 12, false, Some(10)));
        assert_eq!(sessions_merged_after(&[4, 5, 6, 7], 5), vec![6, 7]);
        assert!(baseline_parse_confirmed_empty(Some(0), 1, 1));
        assert!(!baseline_parse_confirmed_empty(Some(0), 2, 1));
    }

    #[test]
    fn discovery_watch_parsers_and_subset_filter() {
        assert!(parse_native_events_flag(Some("ON")));
        assert!(!parse_native_events_flag(None));
        assert_eq!(parse_watch_settle_ms(Some("99999")), MAX_WATCH_SETTLE_MS);
        assert_eq!(
            parse_header_probe_secs(None, true, true),
            DEFAULT_WATCH_HEADER_PROBE_FALLBACK_SECS
        );
        let sel = BTreeSet::from([8000u32]);
        assert!(subset_selects(Some(&sel), "SYST", 8191));
        assert!(subset_selects(Some(&sel), "CATA", 7000));
        assert!(subset_selects(Some(&sel), "DESI", 8000));
        assert!(!subset_selects(Some(&sel), "DESI", 7997));
    }
}
