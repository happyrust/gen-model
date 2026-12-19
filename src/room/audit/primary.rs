//! 复核直接归属时以房间标识区分同号房间。每个面板只取生产的最强实例。
use super::AuditReport;
use crate::room::strength::RoomStrength;
use aios_core::RefnoEnum;
use std::{cmp::Ordering, collections::BTreeMap};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Choice {
    pub room: String,
    pub panel: String,
    pub number: String,
    pub fraction: Option<f64>,
    pub corners: Option<u8>,
    pub distance: Option<f32>,
}

impl Choice {
    fn strength(&self) -> RoomStrength {
        RoomStrength {
            overlap_fraction: self.fraction,
            inside_count: self.corners,
            center_dist: self.distance,
        }
    }

    pub fn compare(&self, other: &Self) -> Ordering {
        let id = |s: &str| RefnoEnum::from(s).refno().0;
        self.strength()
            .strongest_first(other.strength())
            .then_with(|| self.number.cmp(&other.number))
            .then_with(|| id(&self.room).cmp(&id(&other.room)))
            .then_with(|| id(&self.panel).cmp(&id(&other.panel)))
    }
}

/// 先按面板去重，确保复核和展示使用同一批直接边。保留不同房间的全部排名依据。
pub(crate) fn ranked(report: &AuditReport) -> BTreeMap<String, Vec<Choice>> {
    let mut panels = BTreeMap::new();
    for row in &report.rows {
        let Some(edge) = row.production else { continue };
        let item = Choice {
            room: row.room.clone(),
            panel: row.panel.clone(),
            number: row.room_num.clone(),
            fraction: edge.overlap_fraction,
            corners: Some(edge.inside_count),
            distance: Some(edge.center_dist),
        };
        panels
            .entry((&row.element, &row.panel))
            .and_modify(|current: &mut Choice| {
                if item.compare(current).is_lt() {
                    *current = item.clone();
                }
            })
            .or_insert(item);
    }
    let mut by_element = BTreeMap::<String, Vec<Choice>>::new();
    for ((element, _), item) in panels {
        by_element.entry(element.clone()).or_default().push(item);
    }
    for items in by_element.values_mut() {
        items.sort_by(Choice::compare);
    }
    by_element
}

#[derive(Default)]
pub(crate) struct Owners(BTreeMap<String, BTreeMap<String, String>>);

impl Owners {
    pub fn add(&mut self, panel: String, room: String, number: String) {
        self.0.entry(panel).or_default().insert(room, number);
    }

    pub fn resolve(&self, panel: &str, number: &str) -> Option<&str> {
        let rooms = self.0.get(panel)?;
        let mut matches = rooms
            .iter()
            .filter(|(_, n)| rooms.len() == 1 || *n == number);
        let (id, _) = matches.next()?;
        matches.next().is_none().then_some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_shared_panel_requires_one_matching_room() {
        let mut map = Owners::default();
        map.add("7_3".into(), "7_1".into(), "A".into());
        map.add("7_3".into(), "7_2".into(), "B".into());
        assert_eq!(map.resolve("7_3", "A"), Some("7_1"));
        assert_eq!(map.resolve("7_3", "C"), None);
        map.add("7_3".into(), "7_4".into(), "A".into());
        assert_eq!(map.resolve("7_3", "A"), None);
    }
}
