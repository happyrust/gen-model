use std::collections::BTreeMap;

use serde::Serialize;

use crate::data_face::DataFace;
use crate::dbnum_state::DbnumState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotJudgedReason {
    ReadThrough,
    DataWatermarkUnestablished,
}

impl NotJudgedReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadThrough => "read-through",
            Self::DataWatermarkUnestablished => "data_watermark_unestablished",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootQuadrants {
    caught_up: u32,
    chasing: u32,
    abandoned: u32,
    lazy: Option<u32>,
    observed_at: Option<i32>,
}

impl RootQuadrants {
    pub fn new(
        caught_up: u32,
        chasing: u32,
        abandoned: u32,
        lazy: Option<u32>,
        observed_at: Option<i32>,
    ) -> Self {
        Self {
            caught_up,
            chasing,
            abandoned,
            lazy,
            observed_at,
        }
    }

    pub fn caught_up(&self) -> u32 {
        self.caught_up
    }

    pub fn chasing(&self) -> u32 {
        self.chasing
    }

    pub fn abandoned(&self) -> u32 {
        self.abandoned
    }

    pub fn lazy(&self) -> Option<u32> {
        self.lazy
    }

    pub fn observed_at(&self) -> Option<i32> {
        self.observed_at
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootCensus {
    settled: u32,
    chasing: u32,
    abandoned: u32,
}

impl RootCensus {
    pub fn new(settled: u32, chasing: u32, abandoned: u32) -> Self {
        Self {
            settled,
            chasing,
            abandoned,
        }
    }

    pub fn settled(&self) -> u32 {
        self.settled
    }

    pub fn chasing(&self) -> u32 {
        self.chasing
    }

    pub fn abandoned(&self) -> u32 {
        self.abandoned
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsistencyVerdict {
    InSync {
        sesno: i32,
        time: Option<String>,
        caught_up_at: Option<String>,
        roots: RootQuadrants,
    },
    Lagging {
        applied: i32,
        model: i32,
        time: Option<String>,
        roots: RootQuadrants,
    },
    NotJudged {
        reason: NotJudgedReason,
        model: i32,
        time: Option<String>,
        lazy: Option<u32>,
        dead: u32,
    },
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct VerdictColumns {
    pub model_sesno: i32,
    pub model_sesno_time: Option<String>,
    pub model_caught_up_at: Option<String>,
    pub model_verdict: &'static str,
    pub model_verdict_reason: Option<&'static str>,
    pub model_caught_up_roots: u32,
    pub model_chasing_roots: u32,
    pub model_dead_roots: u32,
    pub model_lazy_roots: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct ConsistencySummary {
    pub judged: u32,
    pub in_sync: u32,
    pub lagging: u32,
    pub not_judged: u32,
    pub chasing_roots: u32,
    pub dead_roots: u32,
    pub lazy_roots: u32,
    pub lagging_samples: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct ConsistencyObservation {
    pub applied_sesno: i32,
    pub initialized: bool,
    pub verdict: ConsistencyVerdict,
}

pub fn verdict(row: &DbnumState, census: &RootCensus, data_face: DataFace) -> ConsistencyVerdict {
    if data_face.is_read_through() {
        return ConsistencyVerdict::NotJudged {
            reason: NotJudgedReason::ReadThrough,
            model: row.model_sesno,
            time: row.model_sesno_time.clone(),
            lazy: row.model_lazy_roots,
            dead: census.abandoned,
        };
    }
    if row.applied_sesno <= 0 {
        return ConsistencyVerdict::NotJudged {
            reason: NotJudgedReason::DataWatermarkUnestablished,
            model: row.model_sesno,
            time: row.model_sesno_time.clone(),
            lazy: row.model_lazy_roots,
            dead: census.abandoned,
        };
    }
    let roots = RootQuadrants {
        caught_up: census.settled,
        chasing: census.chasing,
        abandoned: census.abandoned,
        lazy: row.model_lazy_roots,
        observed_at: row.model_roots_observed_at,
    };
    if row.model_sesno == row.applied_sesno && census.chasing == 0 && census.abandoned == 0 {
        ConsistencyVerdict::InSync {
            sesno: row.model_sesno,
            time: row.model_sesno_time.clone(),
            caught_up_at: row.model_settled_at.clone(),
            roots,
        }
    } else {
        ConsistencyVerdict::Lagging {
            applied: row.applied_sesno,
            model: row.model_sesno,
            time: row.model_sesno_time.clone(),
            roots,
        }
    }
}

impl ConsistencyVerdict {
    pub fn is_in_sync(&self) -> bool {
        matches!(self, Self::InSync { .. })
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::InSync { .. } => "in_sync",
            Self::Lagging { .. } => "lagging",
            Self::NotJudged { .. } => "not_judged",
        }
    }

    pub fn caught_up_at(&self) -> Option<&str> {
        match self {
            Self::InSync { caught_up_at, .. } => caught_up_at.as_deref(),
            Self::Lagging { .. } | Self::NotJudged { .. } => None,
        }
    }

    pub fn roots(&self) -> Option<&RootQuadrants> {
        match self {
            Self::InSync { roots, .. } | Self::Lagging { roots, .. } => Some(roots),
            Self::NotJudged { .. } => None,
        }
    }

    pub fn describe(&self, dbnum: u32) -> String {
        match self {
            Self::InSync { sesno, roots, .. } => format!(
                "dbnum={dbnum} 数据与模型一致到 {sesno}（已追平 {}，已放弃 {}，懒生成 {}）",
                roots.caught_up,
                roots.abandoned,
                roots
                    .lazy
                    .map_or_else(|| "未观察".to_owned(), |n| n.to_string())
            ),
            Self::Lagging {
                applied,
                model,
                roots,
                ..
            } => format!(
                "dbnum={dbnum} 模型在追赶：数据水位 {applied}，模型水位 {model}，还在赶 {}，已放弃 {}",
                roots.chasing, roots.abandoned
            ),
            Self::NotJudged {
                reason: NotJudgedReason::ReadThrough,
                ..
            } => {
                format!("dbnum={dbnum} 双水位不判：read-through 不建立数据水位")
            }
            Self::NotJudged {
                reason: NotJudgedReason::DataWatermarkUnestablished,
                ..
            } => {
                format!("dbnum={dbnum} 双水位不判：数据水位未建立")
            }
        }
    }

    pub fn columns(&self) -> VerdictColumns {
        let model_caught_up_at = self.caught_up_at().map(str::to_owned);
        let (state, reason, model, time, roots, lazy, dead) = match self {
            Self::InSync {
                sesno, time, roots, ..
            } => (
                "in_sync",
                None,
                *sesno,
                time.clone(),
                Some(roots),
                roots.lazy,
                roots.abandoned,
            ),
            Self::Lagging {
                model, time, roots, ..
            } => (
                "lagging",
                None,
                *model,
                time.clone(),
                Some(roots),
                roots.lazy,
                roots.abandoned,
            ),
            Self::NotJudged {
                reason,
                model,
                time,
                lazy,
                dead,
            } => (
                "not_judged",
                Some(reason.as_str()),
                *model,
                time.clone(),
                None,
                *lazy,
                *dead,
            ),
        };
        VerdictColumns {
            model_sesno: model,
            model_sesno_time: time,
            model_caught_up_at,
            model_verdict: state,
            model_verdict_reason: reason,
            model_caught_up_roots: roots.map_or(0, |r| r.caught_up),
            model_chasing_roots: roots.map_or(0, |r| r.chasing),
            model_dead_roots: roots.map_or(dead, |r| r.abandoned),
            model_lazy_roots: roots.and_then(|r| r.lazy).or(lazy),
        }
    }
}

pub fn summarize(verdicts: &BTreeMap<u32, ConsistencyVerdict>) -> ConsistencySummary {
    let mut summary = ConsistencySummary::default();
    for (&dbnum, verdict) in verdicts {
        match verdict {
            ConsistencyVerdict::InSync { roots, .. } => {
                summary.judged += 1;
                summary.in_sync += 1;
                summary.chasing_roots += roots.chasing;
                summary.dead_roots += roots.abandoned;
                summary.lazy_roots += roots.lazy.unwrap_or_default();
            }
            ConsistencyVerdict::Lagging { roots, .. } => {
                summary.judged += 1;
                summary.lagging += 1;
                summary.chasing_roots += roots.chasing;
                summary.dead_roots += roots.abandoned;
                summary.lazy_roots += roots.lazy.unwrap_or_default();
                if summary.lagging_samples.len() < 5 {
                    summary.lagging_samples.push(dbnum);
                }
            }
            ConsistencyVerdict::NotJudged { dead, lazy, .. } => {
                summary.not_judged += 1;
                summary.dead_roots += *dead;
                summary.lazy_roots += lazy.unwrap_or_default();
            }
        }
    }
    summary
}

pub fn summarize_states(
    states: &BTreeMap<u32, DbnumState>,
    census: &BTreeMap<u32, RootCensus>,
    face: DataFace,
    admits: impl Fn(u32) -> bool,
) -> ConsistencySummary {
    let verdicts = states
        .iter()
        .filter(|(dbnum, row)| row.db_type.eq_ignore_ascii_case("DESI") && admits(**dbnum))
        .map(|(&dbnum, row)| {
            (
                dbnum,
                verdict(row, census.get(&dbnum).unwrap_or(&RootCensus::default()), face),
            )
        })
        .collect();
    summarize(&verdicts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(applied: i32, model: i32) -> DbnumState {
        DbnumState {
            dbnum: 8000,
            applied_sesno: applied,
            model_sesno: model,
            ..Default::default()
        }
    }

    #[test]
    fn pure_verdict_has_three_states_and_failed_roots_block_in_sync() {
        assert!(matches!(
            verdict(&row(26, 26), &RootCensus::new(10, 0, 2), DataFace::Ingest),
            ConsistencyVerdict::Lagging { .. }
        ));
        assert!(matches!(
            verdict(&row(26, 26), &RootCensus::new(10, 0, 0), DataFace::Ingest),
            ConsistencyVerdict::InSync { .. }
        ));
        assert!(matches!(
            verdict(&row(26, 20), &RootCensus::new(9, 1, 0), DataFace::Ingest),
            ConsistencyVerdict::Lagging { .. }
        ));
        assert!(matches!(
            verdict(&row(0, 0), &RootCensus::default(), DataFace::Ingest),
            ConsistencyVerdict::NotJudged {
                reason: NotJudgedReason::DataWatermarkUnestablished,
                ..
            }
        ));
        assert!(matches!(
            verdict(&row(26, 0), &RootCensus::default(), DataFace::ReadThrough),
            ConsistencyVerdict::NotJudged {
                reason: NotJudgedReason::ReadThrough,
                ..
            }
        ));
        let never_stamped = verdict(&row(4, 0), &RootCensus::default(), DataFace::Ingest);
        assert!(matches!(never_stamped, ConsistencyVerdict::Lagging { .. }));
        assert_eq!(never_stamped.as_str(), "lagging");
        assert_eq!(never_stamped.columns().model_verdict_reason, None);
        assert!(never_stamped.describe(5522).contains("模型在追赶"));
        assert!(
            matches!(
                verdict(&row(4, 0), &RootCensus::new(0, 0, 1), DataFace::Ingest),
                ConsistencyVerdict::Lagging { .. }
            ),
            "有过根（哪怕全放弃了）就还是模型面的事，照旧 lagging"
        );
        let mut caught_up = row(26, 26);
        caught_up.model_settled_at = Some("2026-09-05T17:01:43Z".into());
        let completed_empty = RootCensus::default();
        let caught_up = verdict(&caught_up, &completed_empty, DataFace::Ingest);
        assert_eq!(caught_up.caught_up_at(), Some("2026-09-05T17:01:43Z"));
        assert_eq!(caught_up.as_str(), "in_sync");
        assert_eq!(
            verdict(&row(26, 25), &RootCensus::default(), DataFace::Ingest).caught_up_at(),
            None
        );
    }
}
