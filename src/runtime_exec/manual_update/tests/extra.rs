#[cfg(test)]
mod preview_session_tests {
    use super::super::super::*;

    #[test]
    fn preview_sessions_come_from_the_frozen_session_page_list() {
        let mut preview = DbnumPreview::default();
        let details = fill_change_summary(&mut preview, &BTreeMap::new(), &[25, 26]);
        assert!(details.is_empty());
        assert_eq!(
            preview
                .sessions
                .iter()
                .map(|session| (
                    session.sesno,
                    session.added,
                    session.modified,
                    session.deleted,
                ))
                .collect::<Vec<_>>(),
            vec![(25, 0, 0, 0), (26, 0, 0, 0)]
        );
    }
}

/// 预览的 `model_affecting` 与 direct 窗口规划器同口径（2026-09-08）。
#[cfg(test)]
mod metadata_gate_caliber_tests {
    use super::super::super::*;
    use crate::e3d_direct::ele_ops::ModifiedElement;
    use aios_core::NamedAttrValue;

    const ELBO: RefU64 = RefU64((24384u64 << 32) | 1);
    const BRAN: RefU64 = RefU64((24384u64 << 32) | 2);

    fn window(attr_names: &[&str]) -> BTreeMap<u32, Vec<EleOperationData>> {
        let mut modified_attrs = HashMap::new();
        for name in attr_names {
            modified_attrs.insert(
                (*name).to_string(),
                (NamedAttrValue::StringType("old".into()), NamedAttrValue::StringType("new".into())),
            );
        }
        BTreeMap::from([(
            25,
            vec![EleOperationData::new(
                ELBO,
                25,
                EleOperationDetail::Modified(ModifiedElement {
                    current_data: Default::default(),
                    added_attrs: Default::default(),
                    deleted_attrs: Default::default(),
                    modified_attrs,
                    added_explicit_attrs: Default::default(),
                    deleted_explicit_attrs: Default::default(),
                    modified_explicit_attrs: Default::default(),
                    added_uda_attrs: Default::default(),
                    deleted_uda_attrs: Default::default(),
                    modified_uda_attrs: Default::default(),
                    noun: "ELBO".into(),
                    children_changed: None,
                }),
            )],
        )])
    }

    fn affecting(attr_names: &[&str], metadata_gate: bool) -> bool {
        let details = merge_net_change_details_with(&window(attr_names), metadata_gate);
        assert_eq!(details.len(), 1);
        details[0].model_affecting
    }

    fn snapshot() -> OwnershipSnapshot {
        let node = |owner: Option<RefU64>, noun: &str| OwnerNode {
            owner: owner.map(RefnoEnum::from),
            noun: noun.to_string(),
            name: String::new(),
        };
        OwnershipSnapshot {
            base: HashMap::from([
                (RefnoEnum::from(ELBO), node(Some(BRAN), "ELBO")),
                (RefnoEnum::from(BRAN), node(None, "BRAN")),
            ]),
            ..Default::default()
        }
    }

    #[test]
    fn with_the_gate_on_only_the_double_voted_names_are_not_model_affecting() {
        for name in [
            "NAME", "DESC", "PURP", "FUNC", "LCHKDA", "DUTY", "SCREF", "CACHID", "SPAMAP",
        ] {
            assert!(!affecting(&[name], true), "{name}");
        }
        for name in ["DIR", "HREF", "UDA:42"] {
            assert!(affecting(&[name], true), "{name}");
        }
        assert!(!affecting(&["NAME", "DESC"], true));
        assert!(!affecting(&["NAME", "DUTY"], true));
        assert!(!affecting(&["NAME", "CACHID"], true));
        assert!(affecting(&["NAME", "DIR"], true));
        assert!(affecting(&["CACHID", "DIR"], true));
        assert!(affecting(&["NAME", "DIAM"], true));
        // 位姿仍算影响模型：direct 上没有便宜路径，POS 变了那个根照样重算；戳跟着位姿一起变也一样。
        assert!(affecting(&["POS"], true));
        assert!(affecting(&["POS", "CACHID"], true));
    }

    /// 第二档没有自己的开关（S6 定稿，2026-09-17 退役了 `model_skip_unread_attribute_changes`）：
    #[test]
    fn the_unread_attribute_tier_needs_no_switch_of_its_own() {
        for name in ["SUPP", "ACDATE"] {
            assert!(!affecting(&[name], true), "{name}: 门开着第二档就该放行");
            assert!(affecting(&[name], false), "{name}: 门关上就没有第二档");
        }
        assert!(affecting(&["DIR"], true));
        assert!(affecting(&["SUPP", "DIR"], true));
        assert!(affecting(&["SUPP", "DIAM"], true));
        assert!(!affecting(&["NAME"], true));
    }

    #[test]
    fn with_the_gate_off_even_a_rename_is_model_affecting() {
        for name in ["NAME", "DESC", "PURP", "FUNC", "LCHKDA", "DUTY", "HREF"] {
            assert!(affecting(&[name], false), "{name}");
        }
    }

    #[test]
    fn the_public_merge_reads_the_same_switch_as_the_window_planner() {
        let shell = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"))
            .split_once("pub fn merge_net_change_details(")
            .expect("merge shell exists")
            .1.split_once("pub fn merge_net_change_details_with(").expect("merge shell boundary").0;
        assert!(shell.contains("crate::options::model_skip_metadata_only_changes()"), "薄壳必须读窗口规划器那同一个开关: {shell}");
        assert!(
            !shell.contains(concat!("crate::options::model_skip_unread_", "attribute_changes()")),
            "第二档没有开关可读（2026-09-17 退役）: {shell}"
        );
    }

    #[test]
    fn the_details_verdict_and_the_unit_verdict_are_one_sentence() {
        let verdicts = |attr_names: &[&str], metadata_gate: bool| {
            let details = merge_net_change_details_with(&window(attr_names), metadata_gate);
            let (units, no_generation, warnings) =
                build_unit_rollup(&snapshot(), &details, &resolve_delivery_unit_types(&[]));
            assert_eq!(details.len(), 1);
            assert_eq!(units.len(), 1, "ELBO 落在它的 BRAN 上");
            assert_eq!(units[0].modified, 1, "改了就是改了，门不改计数");
            assert_eq!((no_generation, warnings.len()), (0, 0));
            (details[0].model_affecting, units[0].will_generate)
        };
        assert_eq!(verdicts(&["NAME"], true), (false, false));
        assert_eq!(verdicts(&["NAME", "DESC"], true), (false, false));
        assert_eq!(verdicts(&["NAME", "FUNC"], true), (false, false));
        assert_eq!(verdicts(&["CACHID"], true), (false, false));
        assert_eq!(verdicts(&["NAME", "CACHID"], true), (false, false));
        assert_eq!(verdicts(&["SPAMAP"], true), (false, false));
        assert_eq!(verdicts(&["CACHID", "SPAMAP"], true), (false, false));
        assert_eq!(verdicts(&["NAME", "DIAM"], true), (true, true));
        assert_eq!(verdicts(&["CACHID", "DIR"], true), (true, true));
        assert_eq!(verdicts(&["NAME"], false), (true, true));
        assert_eq!(verdicts(&["SUPP"], true), (false, false));
        assert_eq!(verdicts(&["SUPP", "DIR"], true), (true, true));
    }
}

#[cfg(test)]
mod delete_propagation_tests {
    use super::super::super::*;

    fn refno(id: u64) -> RefnoEnum { RefnoEnum::from(RefU64((24384u64 << 32) | id)) }

    fn detail(id: u64, net: NetOp, model_affecting: bool) -> NetChangeDetail {
        NetChangeDetail { refno: refno(id), net, model_affecting, }
    }

    #[test]
    fn a_child_modified_before_its_owner_was_deleted_becomes_a_delete() {
        let owners = HashMap::from([(refno(24779), refno(24778)), (refno(24778), refno(24775))]);
        let mut details = vec![detail(24779, NetOp::Modified, true), detail(24778, NetOp::Deleted, true),];
        let folded = propagate_deletes_to_descendants(&mut details, |r| owners.get(&r).copied());
        assert_eq!(folded, 1);
        assert_eq!(details[0].net, NetOp::Deleted);
        assert!(details[0].model_affecting, "被删的子仍要清它的持久行");
        assert_eq!(details[1].net, NetOp::Deleted, "父自己不受影响");
    }

    #[test]
    fn a_child_added_inside_the_window_is_cancelled_with_its_owner() {
        let owners = HashMap::from([(refno(24779), refno(24778))]);
        let mut details = vec![detail(24779, NetOp::Added, true), detail(24778, NetOp::Deleted, true),];
        propagate_deletes_to_descendants(&mut details, |r| owners.get(&r).copied());
        assert_eq!(details[0].net, NetOp::Cancelled);
        assert!(!details[0].model_affecting);
    }

    #[test]
    fn the_delete_reaches_grandchildren() {
        let owners = HashMap::from([(refno(3), refno(2)), (refno(2), refno(1))]);
        let mut details = vec![detail(3, NetOp::Modified, true), detail(1, NetOp::Deleted, true),];
        propagate_deletes_to_descendants(&mut details, |r| owners.get(&r).copied());
        assert_eq!(details[0].net, NetOp::Deleted);
    }

    #[test]
    fn an_unresolvable_owner_chain_leaves_the_change_alone() {
        let mut details = vec![detail(3, NetOp::Modified, true), detail(1, NetOp::Deleted, true),];
        let folded = propagate_deletes_to_descendants(&mut details, |_| None);
        assert_eq!(folded, 0);
        assert_eq!(details[0].net, NetOp::Modified);
    }

    #[test]
    fn an_owner_cycle_terminates() {
        let owners = HashMap::from([(refno(1), refno(2)), (refno(2), refno(1))]);
        let mut details = vec![detail(1, NetOp::Modified, true)];
        propagate_deletes_to_descendants(&mut details, |r| owners.get(&r).copied());
        assert_eq!(details[0].net, NetOp::Modified);
    }
}

#[cfg(test)]
mod live_tests {
    use super::super::super::*;

    #[test]
    fn startup_room_dbnum_action_covers_fresh_ghost_behind_model_only_and_uptodate() {
        assert_eq!(
            super::super::super::startup_room_dbnum_action(false, 0, 0, 50, false, None),
            super::super::super::StartupRoomDbnumAction::ApplyWindow { applied_sesno: 0 }
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_action(true, 30, 30, 50, true, None),
            super::super::super::StartupRoomDbnumAction::ApplyWindow { applied_sesno: 30 }
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_action(true, 50, 50, 50, false, None),
            super::super::super::StartupRoomDbnumAction::ApplyWindow { applied_sesno: 0 }
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_action(true, 50, 30, 50, true, None),
            super::super::super::StartupRoomDbnumAction::ModelOnly { model_start_sesno: 30 }
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_action(true, 50, 50, 50, true, None),
            super::super::super::StartupRoomDbnumAction::SkipUpToDate
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_action(true, 50, 50, 50, false, Some(50)),
            super::super::super::StartupRoomDbnumAction::SkipUpToDate
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_action(false, 0, 0, 0, false, None),
            super::super::super::StartupRoomDbnumAction::SkipUpToDate
        );
    }

    #[test]
    fn startup_room_dbnum_skip_respects_watch_scope_debug_scope_and_parked_ledger() {
        assert_eq!(
            super::super::super::startup_room_dbnum_skip_with(7997, 517, |id| id == 8000, |_| true, |_, _| None),
            Some(super::super::super::StartupRoomDbnumSkip::OutOfWatchScope)
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_skip_with(7997, 517, |_| true, |id| id == 8000, |_, _| None),
            Some(super::super::super::StartupRoomDbnumSkip::OutOfDebugScope)
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_skip_with(
                8000,
                725,
                |_| true,
                |_| true,
                |id, end| (id == 8000 && end == 725).then(|| "whole_library_retry_limit".to_owned()),
            ),
            Some(super::super::super::StartupRoomDbnumSkip::Parked { cause: "whole_library_retry_limit".to_owned(), })
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_skip_with(
                8000,
                726,
                |_| true,
                |_| true,
                |id, end| (id == 8000 && end == 725).then(|| "whole_library_retry_limit".to_owned()),
            ),
            None
        );
    }
}
