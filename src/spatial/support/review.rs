//! 复核结果与旧版查询共用几何。只在 review 模式序列化依据和候选。
use super::*;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Confirmed,
    Review,
}

#[derive(Debug, Clone, Serialize)]
pub struct Assessment {
    pub confidence: Confidence,
    pub reason_codes: BTreeSet<&'static str>,
    pub basis: &'static str,
}
impl Assessment {
    pub(super) fn new(basis: &'static str) -> Self {
        Self {
            confidence: Confidence::Confirmed,
            reason_codes: BTreeSet::new(),
            basis,
        }
    }
    pub(super) fn flag(&mut self, reason: &'static str) {
        self.reason_codes.insert(reason);
        self.confidence = Confidence::Review;
    }
    pub(super) fn include(&mut self, other: &Self) {
        for code in &other.reason_codes {
            self.flag(code)
        }
    }
    pub(super) fn pending(&self) -> bool {
        self.confidence == Confidence::Review
    }
}

#[derive(Debug, Serialize)]
pub struct Applied {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suppo_type: Option<SupportType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub radius: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tolerance: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub target_nouns: Vec<String>,
}
impl From<&Params> for Applied {
    fn from(p: &Params) -> Self {
        Self {
            suppo_type: p.support_type,
            radius: (p.support_type == Some(SupportType::S2)).then_some(p.radius),
            tolerance: (p.operation != Operation::Position).then_some(p.tolerance),
            target_nouns: p.target_nouns.clone(),
        }
    }
}
/// 仅表示计算可分辨的零间隙，独立于用户选取近邻的范围。
pub(super) const ZERO_GAP_MM: f64 = 1e-5;
pub(super) fn contact_assessment(method: &'static str, distance: f64, intersects: bool) -> Assessment {
    let mut check = Assessment::new(method);
    if !intersects && distance > ZERO_GAP_MM {
        check.flag("positive_gap")
    }
    check
}
pub(super) trait Assessed {
    fn assessment(&self) -> &Option<Assessment>;
}
macro_rules! impl_assessed {
    ($($name:ty),+) => {$(
        impl Assessed for $name {
            fn assessment(&self)->&Option<Assessment>{&self.review}
        }
    )+}
}
impl_assessed!(Location, Panel, Offset, ClampedComponent, Span);
pub(super) fn pending(value: &Option<Assessment>) -> bool {
    value.as_ref().is_some_and(Assessment::pending)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tolerance_never_proves_contact() {
        assert!(!contact_assessment("mesh", 0., false).pending());
        assert!(!contact_assessment("mesh", 0., true).pending());
        assert!(contact_assessment("mesh", 0.001, false).pending());
    }
}
