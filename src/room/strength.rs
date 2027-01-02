//! V2 的强度先于房号。缺失字段始终排在有效值之后，包括距离。
use std::cmp::Ordering;

#[derive(Debug, Copy, Clone, Default)]
pub struct RoomStrength {
    pub overlap_fraction: Option<f64>,
    pub inside_count: Option<u8>,
    pub center_dist: Option<f32>,
}

impl RoomStrength {
    pub fn strongest_first(self, other: Self) -> Ordering {
        let fraction = |s: Self| s.overlap_fraction.filter(|n| (0.0..=1.0).contains(n));
        let distance = |s: Self| s.center_dist.filter(|n| n.is_finite() && *n >= 0.);
        fraction(other)
            .partial_cmp(&fraction(self))
            .unwrap_or(Ordering::Equal)
            .then_with(|| other.inside_count.cmp(&self.inside_count))
            .then_with(|| match (distance(self), distance(other)) {
                (Some(a), Some(b)) => a.total_cmp(&b),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                _ => Ordering::Equal,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn absent_is_weaker_than_zero_and_fraction_wins_over_corners() {
        let edge = |overlap_fraction, inside_count, center_dist| RoomStrength {
            overlap_fraction,
            inside_count,
            center_dist,
        };
        let order = [
            edge(Some(0.7), Some(3), Some(99.)),
            edge(Some(0.2), Some(8), Some(0.)),
            edge(Some(0.), None, None),
            edge(None, Some(0), Some(12.)),
            edge(None, Some(0), None),
            edge(None, None, None),
        ];
        for (i, a) in order.iter().enumerate() {
            for (j, b) in order.iter().enumerate() {
                assert_eq!(a.strongest_first(*b), i.cmp(&j));
            }
        }
    }
}
