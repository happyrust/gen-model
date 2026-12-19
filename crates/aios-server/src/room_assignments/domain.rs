//! 人工记录只描述构件自身，不改变 OWNER、几何边或后代构件。
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub type Rooms = BTreeSet<String>;
pub type Overrides = BTreeMap<String, Correction>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Correction {
    pub baseline: Rooms,
    pub rooms: Rooms,
    pub primary: Option<String>,
    pub batch: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Automatic,
    Confirmed,
    Pending,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assignment {
    pub refno: String,
    pub automatic: Rooms,
    pub effective: Rooms,
    pub primary: Option<String>,
    pub status: Status,
    pub correction: Option<Correction>,
}

impl Assignment {
    pub fn resolve(
        refno: String,
        automatic: Rooms,
        primary: Option<String>,
        correction: Option<Correction>,
        valid: &Rooms,
    ) -> Self {
        let (effective, primary, status) = match &correction {
            None => (automatic.clone(), primary, Status::Automatic),
            Some(c) => {
                let status = if !c.rooms.is_subset(valid)
                    || c.primary.as_ref().is_some_and(|r| !c.rooms.contains(r))
                {
                    Status::Invalid
                } else if automatic != c.baseline {
                    Status::Pending
                } else {
                    Status::Confirmed
                };
                (
                    c.rooms.intersection(valid).cloned().collect(),
                    c.primary.clone(),
                    status,
                )
            }
        };
        Self {
            refno,
            automatic,
            effective,
            primary,
            status,
            correction,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Add,
    Remove,
    Replace,
    SetPrimary,
    Reset,
    Confirm,
    Undo,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub action: Action,
    #[serde(default)]
    pub refnos: Rooms,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub primary: Option<String>,
    #[serde(default)]
    pub allow_empty: bool,
    #[serde(default)]
    pub undo_batch: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Change {
    pub before: Assignment,
    pub after: Assignment,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct History {
    pub batch: String,
    pub actor: String,
    pub time: String,
    pub reason: String,
    pub edit: Edit,
    pub changes: Vec<Change>,
    pub revision: String,
    pub previous_revision: String,
}

impl Change {
    pub fn affected(&self) -> Rooms {
        let mut ids: Rooms = self
            .before
            .effective
            .symmetric_difference(&self.after.effective)
            .cloned()
            .collect();
        ids.insert(self.before.refno.clone());
        if self.before.primary != self.after.primary {
            ids.extend(self.before.primary.clone());
            ids.extend(self.after.primary.clone());
        }
        // 复核与恢复即使集合未变也会改变可否提资。
        if self.before.status != Status::Automatic
            && (self.before.status != Status::Confirmed || self.after.status == Status::Automatic)
        {
            ids.extend(self.before.effective.clone());
            ids.extend(self.after.effective.clone());
        }
        ids
    }
}

pub fn plan(
    edit: &Edit,
    current: &BTreeMap<String, Assignment>,
    valid: &Rooms,
    automatic_primary: &BTreeMap<String, String>,
    original: Option<&History>,
    batch: &str,
) -> Result<Vec<Change>, String> {
    use Action::*;
    let mut changes = Vec::new();
    let restored: BTreeMap<_, _> = original
        .into_iter()
        .flat_map(|b| b.changes.iter())
        .map(|c| (c.before.refno.as_str(), c))
        .collect();
    if edit.action == Undo
        && (restored.len() != edit.refnos.len()
            || original.map(|b| &b.batch) != edit.undo_batch.as_ref())
    {
        return Err("只能完整撤销原批次".into());
    }
    if edit.refnos.is_empty() {
        return Err("请选择实际构件".into());
    }
    if matches!(edit.action, Add | Replace | SetPrimary)
        && !edit.to.as_ref().is_some_and(|r| valid.contains(r))
    {
        return Err("请选择有效的目标房间".into());
    }
    if edit.action == Replace && edit.from == edit.to {
        return Err("移入和移出房间相同".into());
    }
    for id in &edit.refnos {
        let before = current
            .get(id)
            .ok_or_else(|| format!("构件 {id} 不存在"))?
            .clone();
        let auto = automatic_primary.get(id).cloned();
        let c = match edit.action {
            Reset => {
                if before.correction.is_none() {
                    return Err(format!("{id} 没有人工记录"));
                }
                None
            }
            Undo => {
                let old = restored.get(id.as_str()).ok_or("批次构件不一致")?;
                if old.after.correction != before.correction {
                    return Err(format!("{id} 已有后续修改，不能撤销该批次"));
                }
                old.before.correction.clone().map(|mut c| {
                    c.batch = batch.to_string();
                    c
                })
            }
            Confirm => {
                if before.status != Status::Pending {
                    return Err(format!("{id} 当前不属于待复核状态"));
                }
                Some(Correction {
                    baseline: before.automatic.clone(),
                    rooms: before.effective.clone(),
                    primary: before.primary.clone(),
                    batch: batch.into(),
                })
            }
            Add | Replace | Remove | SetPrimary => {
                let mut rooms = before
                    .correction
                    .as_ref()
                    .map(|c| c.rooms.clone())
                    .unwrap_or_else(|| before.effective.clone());
                if matches!(edit.action, Remove | Replace) {
                    let from = edit.from.as_ref().ok_or("请选择移出房间")?;
                    if !rooms.remove(from) {
                        return Err(format!("{id} 原归属不包含所选房间"));
                    }
                }
                if matches!(edit.action, Add | Replace) {
                    let target = edit.to.clone().ok_or("请选择目标房间")?;
                    if !rooms.insert(target) && edit.action == Add {
                        return Err(format!("{id} 已属于目标房间"));
                    }
                }
                if !rooms.is_subset(valid) {
                    return Err(format!("{id} 仍有失效房间，请移除或恢复自动计算"));
                }
                if rooms.is_empty() && !edit.allow_empty {
                    return Err(format!("{id} 将没有所属房间，需明确确认"));
                }
                let selected = if edit.action == SetPrimary {
                    edit.to.clone()
                } else {
                    edit.primary.clone()
                };
                let primary = match (rooms.len(), selected) {
                    (_, Some(r)) if !rooms.contains(&r) => {
                        return Err(format!("{id} 主房间必须在生效集合内"));
                    }
                    (_, Some(r)) => Some(r),
                    (0, _) => None,
                    (1, _) => rooms.first().cloned(),
                    _ => return Err(format!("{id} 存在多个房间，请指定主房间")),
                };
                if before.effective == rooms
                    && before.primary == primary
                    && before.status != Status::Invalid
                {
                    return Err(format!("{id} 未发生变更"));
                }
                Some(Correction {
                    baseline: before.automatic.clone(),
                    rooms,
                    primary,
                    batch: batch.into(),
                })
            }
        };
        let after = Assignment::resolve(id.clone(), before.automatic.clone(), auto, c, valid);
        changes.push(Change { before, after });
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rooms(ids: &[&str]) -> Rooms {
        ids.iter().map(|v| v.to_string()).collect()
    }
    fn sample() -> (Edit, BTreeMap<String, Assignment>, Rooms) {
        let valid = rooms(&["a", "b", "c"]);
        let edit = Edit {
            action: Action::Replace,
            refnos: rooms(&["x", "y"]),
            from: Some("a".into()),
            to: Some("b".into()),
            primary: Some("b".into()),
            allow_empty: false,
            undo_batch: None,
        };
        let map = edit
            .refnos
            .iter()
            .map(|id| {
                (
                    id.clone(),
                    Assignment::resolve(
                        id.clone(),
                        rooms(&["a", "c"]),
                        Some("a".into()),
                        None,
                        &valid,
                    ),
                )
            })
            .collect();
        (edit, map, valid)
    }
    #[test]
    fn cross_room_batch_and_conflict() {
        let (edit, map, valid) = sample();
        let changes = plan(&edit, &map, &valid, &BTreeMap::new(), None, "batch").unwrap();
        assert_eq!(changes.len(), 2);
        let c = &changes[0];
        assert_eq!(c.affected(), rooms(&["a", "b", "x"]));
        assert_eq!(c.after.effective, rooms(&["b", "c"]));
        let pending = Assignment::resolve(
            "x".into(),
            rooms(&["c"]),
            None,
            c.after.correction.clone(),
            &valid,
        );
        assert_eq!(pending.status, Status::Pending);
        assert_eq!(pending.effective, c.after.effective);
        let invalid = Assignment::resolve(
            "x".into(),
            rooms(&["c"]),
            None,
            c.after.correction.clone(),
            &rooms(&["c"]),
        );
        assert_eq!(invalid.status, Status::Invalid);
        assert_eq!(invalid.effective, rooms(&["c"]));
    }
    #[test]
    fn batches_fail_closed() {
        let (mut edit, mut map, valid) = sample();
        edit.primary = None;
        assert!(plan(&edit, &map, &valid, &BTreeMap::new(), None, "batch").is_err());
        edit.primary = Some("b".into());
        map.get_mut("y").unwrap().effective.remove("a");
        assert!(plan(&edit, &map, &valid, &BTreeMap::new(), None, "batch").is_err());
        assert!(map["x"].correction.is_none());
    }
    #[test]
    fn empty_needs_consent() {
        let (mut edit, mut map, valid) = sample();
        for m in map.values_mut() {
            m.effective = rooms(&["a"]);
        }
        edit.action = Action::Remove;
        edit.primary = None;
        edit.to = None;
        assert!(plan(&edit, &map, &valid, &BTreeMap::new(), None, "batch").is_err());
        edit.allow_empty = true;
        assert!(
            plan(&edit, &map, &valid, &BTreeMap::new(), None, "batch")
                .unwrap()
                .iter()
                .all(|c| c.after.effective.is_empty() && c.after.correction.is_some())
        );
    }

    #[test]
    fn confirm_then_reset_uses_latest_automatic() {
        let (mut edit, map, valid) = sample();
        let delta = plan(&edit, &map, &valid, &BTreeMap::new(), None, "first").unwrap();
        let mut current = BTreeMap::new();
        for c in delta {
            let id = c.after.refno.clone();
            current.insert(
                id.clone(),
                Assignment::resolve(
                    id,
                    rooms(&["c"]),
                    Some("c".into()),
                    c.after.correction,
                    &valid,
                ),
            );
        }
        edit.action = Action::Confirm;
        let primary = edit
            .refnos
            .iter()
            .map(|k| (k.clone(), "c".to_owned()))
            .collect();
        let review = plan(&edit, &current, &valid, &primary, None, "review").unwrap();
        for c in review {
            assert_eq!(c.before.status, Status::Pending);
            assert_eq!(c.after.status, Status::Confirmed);
            assert_eq!(c.after.primary.as_deref(), Some("b"));
            assert!(c.affected().is_superset(&rooms(&["b", "c"])));
            current.insert(c.after.refno.clone(), c.after);
        }
        edit.action = Action::Reset;
        for c in plan(&edit, &current, &valid, &primary, None, "restore").unwrap() {
            assert!(c.after.correction.is_none());
            assert_eq!(c.after.effective, rooms(&["c"]));
            assert_eq!(c.after.primary.as_deref(), Some("c"));
        }
    }
    #[test]
    fn batch_undo_never_overwrites_newer_assignment() {
        let (mut edit, map, valid) = sample();
        let changes = plan(&edit, &map, &valid, &BTreeMap::new(), None, "batch").unwrap();
        let mut current: BTreeMap<_, _> = changes
            .iter()
            .map(|c| (c.after.refno.clone(), c.after.clone()))
            .collect();
        let log = History {
            edit: edit.clone(),
            changes,
            batch: "batch".into(),
            actor: "test".into(),
            reason: "test".into(),
            time: "test".into(),
            revision: "2".into(),
            previous_revision: "1".into(),
        };
        edit.action = Action::Undo;
        edit.undo_batch = Some("batch".into());
        let undo = plan(
            &edit,
            &current,
            &valid,
            &BTreeMap::new(),
            Some(&log),
            "undo",
        )
        .unwrap();
        assert!(
            undo.iter()
                .all(|c| c.after.correction.is_none() && c.after.effective == rooms(&["a", "c"]))
        );
        current
            .get_mut("x")
            .unwrap()
            .correction
            .as_mut()
            .unwrap()
            .batch = "later".into();
        assert!(
            plan(
                &edit,
                &current,
                &valid,
                &BTreeMap::new(),
                Some(&log),
                "undo"
            )
            .is_err()
        );
    }
}
