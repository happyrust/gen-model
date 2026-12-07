use std::ops::RangeInclusive;

pub const COLD_START_DB_TYPES: &[&str] = &["SYST", "DICT", "COMM", "MISC", "GLB", "GLOB"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Skip,
    Open { cold_start: bool },
}

#[inline]
pub fn allows_cold_start(db_type: &str) -> bool {
    COLD_START_DB_TYPES.contains(&db_type)
}

pub fn admission(
    watermark: u32,
    file_latest_sesno: i32,
    db_type: &str,
    skip_cata: bool,
) -> Admission {
    if skip_cata && db_type == "CATA" {
        return Admission::Skip;
    }
    if watermark == 0 {
        if !allows_cold_start(db_type) || file_latest_sesno <= 0 {
            return Admission::Skip;
        }
        return Admission::Open { cold_start: true };
    }
    if (file_latest_sesno as u32) <= watermark {
        return Admission::Skip;
    }
    Admission::Open { cold_start: false }
}

pub fn seek_from(watermark: u32, cold_start: bool) -> i32 {
    if cold_start { 1 } else { watermark as i32 + 1 }
}

pub fn window(nearest: i32, file_latest_sesno: i32) -> Option<RangeInclusive<i32>> {
    (nearest <= file_latest_sesno).then(|| nearest..=file_latest_sesno)
}

pub fn sessions_in_window(
    chain_sesnos: &[u32],
    start: i32,
    end: i32,
    limit: usize,
) -> Vec<i32> {
    let mut sessions: Vec<i32> = chain_sesnos
        .iter()
        .filter_map(|&sesno| i32::try_from(sesno).ok())
        .filter(|sesno| (start..=end).contains(sesno))
        .collect();
    sessions.sort_unstable();
    sessions.dedup();
    sessions.truncate(limit + 1);
    sessions
}

pub fn nearest_large_sesno(chain_sesnos: &[u32], seek: i32) -> Option<i32> {
    chain_sesnos
        .iter()
        .filter_map(|&sesno| i32::try_from(sesno).ok())
        .filter(|sesno| *sesno >= seek)
        .min()
}

pub fn budget_end(sessions: &[i32], full_end: i32, max_sessions: Option<usize>) -> i32 {
    let Some(limit) = max_sessions.filter(|limit| *limit > 0) else {
        return full_end;
    };
    if sessions.len() <= limit {
        return full_end;
    }
    sessions[limit - 1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_budget_cuts_only_on_real_session_boundaries() {
        assert_eq!(budget_end(&[10, 20, 30], 30, None), 30);
        assert_eq!(budget_end(&[10, 20, 30], 30, Some(0)), 30);
        assert_eq!(budget_end(&[10, 20], 20, Some(2)), 20);
        assert_eq!(budget_end(&[10, 20], 20, Some(5)), 20);

        assert_eq!(budget_end(&[10, 200, 3000], 3000, Some(1)), 10);
        assert_eq!(budget_end(&[10, 200, 3000], 3000, Some(2)), 200);

        assert_eq!(budget_end(&[7, 9], 9, Some(1)), 7);
    }

    #[test]
    fn admission_truth_table() {
        use Admission::{Open, Skip};

        assert_eq!(admission(101, 101, "DESI", false), Skip);
        assert_eq!(admission(101, 100, "DESI", false), Skip);
        assert_eq!(admission(100, 101, "DESI", false), Open { cold_start: false });

        assert_eq!(admission(100, 101, "CATA", true), Skip);
        assert_eq!(admission(100, 101, "CATA", false), Open { cold_start: false });
        assert_eq!(admission(100, 101, "DESI", true), Open { cold_start: false });

        for db_type in ["DESI", "CATA"] {
            assert_eq!(admission(0, 50, db_type, false), Skip, "{db_type} 不许冷启动");
        }
        for db_type in COLD_START_DB_TYPES {
            assert_eq!(
                admission(0, 50, db_type, false),
                Open { cold_start: true },
                "{db_type} 应可冷启动"
            );
            assert_eq!(admission(0, 0, db_type, false), Skip, "{db_type} 空文件");
            assert_eq!(admission(0, -1, db_type, false), Skip, "{db_type} 负号哨兵");
        }
        assert!(!COLD_START_DB_TYPES.is_empty());
    }

    #[test]
    fn window_and_seek_arithmetic() {
        assert_eq!(seek_from(0, true), 1);
        assert_eq!(seek_from(100, false), 101);

        assert_eq!(window(101, 105), Some(101..=105));
        assert_eq!(window(105, 105), Some(105..=105));
        assert_eq!(window(106, 105), None);
        assert_eq!(window(2, 1), None);
    }
}
