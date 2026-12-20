//! Coverage is independent of the number of retained rows and the task lifecycle.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Passed,
    Violated,
    Partial,
    #[default]
    Uncheckable,
    NotApplicable,
    ManualRequired,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Coverage {
    pub unit: String,
    pub applicable: usize,
    pub checked: usize,
    /// 空间规则中实际测过距离的源物项数。
    #[serde(default)]
    pub measured: usize,
    /// 最小净距规则中由空间索引排除所有危险候选的源物项数。
    #[serde(default)]
    pub proven_safe: usize,
    #[serde(default)]
    pub from_baseline: usize,
    /// Local fire checks select trays but evaluate whole rooms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_items: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unchecked_rooms: Vec<String>,
    pub unchecked: usize,
    pub not_applicable: usize,
    pub pending: usize,
    pub reasons: BTreeMap<String, usize>,
}

impl Coverage {
    pub fn checked(unit: &str, checked: usize) -> Self {
        Self {
            unit: unit.into(),
            applicable: checked,
            checked,
            ..Self::default()
        }
    }

    pub fn reason(&mut self, code: &str, count: usize) {
        if count > 0 {
            *self.reasons.entry(code.into()).or_default() += count;
        }
    }

    pub fn miss(&mut self, code: &str, count: usize) {
        self.unchecked += count;
        self.applicable += count;
        self.reason(code, count);
    }

    pub fn incomplete(&self) -> bool {
        self.applicable != self.checked + self.unchecked
            || self.unchecked > 0
            || self.pending > 0
            || !self.reasons.is_empty()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Assessment {
    pub coverage: Coverage,
    pub verdict: Verdict,
    pub reason_codes: Vec<String>,
    pub effective_requirement: String,
    pub retained_count: usize,
    /// 截断前的检出分级，待复核对象另计。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub severity_counts: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
}

impl Assessment {
    pub fn new(coverage: Coverage, requirement: &str, violations: usize, retained: usize) -> Self {
        let mut result = Self {
            coverage,
            effective_requirement: requirement.into(),
            retained_count: retained,
            ..Self::default()
        };
        result.refresh(violations);
        result
    }

    pub fn apply_severity(&mut self, severity: Option<&str>, total: usize) {
        self.severity = severity.map(str::to_owned);
        if severity.is_some() || self.severity_counts.is_empty() {
            self.severity_counts.clear();
            if total > 0 {
                self.severity_counts
                    .insert(severity.unwrap_or("error").to_owned(), total);
            }
        }
    }

    pub fn refresh(&mut self, violations: usize) {
        let c = &self.coverage;
        self.reason_codes = c.reasons.keys().cloned().collect();
        self.verdict = if violations != 0 {
            Verdict::Violated
        } else if c.pending > 0 || (c.incomplete() && c.checked > 0) {
            Verdict::Partial
        } else if c.incomplete() {
            Verdict::Uncheckable
        } else if c.checked > 0 {
            Verdict::Passed
        } else {
            Verdict::NotApplicable
        };
    }

    pub(crate) fn mark_opening_gaps(&mut self, gaps: &BTreeMap<&'static str, usize>, violations: usize) {
        if gaps.is_empty() { return; }
        let c = &mut self.coverage;
        for (&code, &count) in gaps {
            c.reason(code, count);
        }
        // The missing reference may be closer than any measured neighbour.
        // Keep witnessed violations but never advertise a clean checked set.
        c.unchecked += c.checked;
        c.checked = 0;
        c.measured = 0;
        c.proven_safe = 0;
        c.from_baseline = 0;
        self.refresh(violations);
    }

    pub fn unavailable(&mut self, code: &str, violations: usize) {
        self.coverage.reason(code, 1);
        self.refresh(violations);
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuleReport {
    pub engine: String,
    pub rule_id: String,
    pub title: String,
    pub discipline: String,
    pub violation_total: usize,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precise: Option<crate::PreciseStatsJson>,
    #[serde(flatten)]
    pub assessment: Assessment,
}

pub fn overall(rows: &[RuleReport], degraded: bool) -> Verdict {
    use Verdict::*;
    if rows.iter().any(|r| r.violation_total > 0) {
        return Violated;
    }
    let checked = rows.iter().any(|r| r.assessment.coverage.checked > 0);
    if rows.is_empty()
        || degraded
        || rows.iter().any(|r| {
            r.assessment.coverage.incomplete()
                || matches!(r.assessment.verdict, Partial | Uncheckable)
        })
    {
        return if checked || rows.iter().any(|r| r.assessment.coverage.pending > 0) {
            Partial
        } else {
            Uncheckable
        };
    }
    if checked {
        Passed
    } else if rows.iter().all(|r| r.assessment.verdict == ManualRequired) {
        ManualRequired
    } else {
        NotApplicable
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingReview {
    pub source_refno: String,
    pub target_refno: String,
    pub measured_mm: f32,
    pub reason: &'static str,
}
