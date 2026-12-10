use super::*;

fn record(record_id: &str, source: RefNo, root: RefNo, dbnum: u32) -> ProjectedGeometry {
    ProjectedGeometry {
        record_id: record_id.to_string(),
        geometry_id: GeometryId::Element { refno: source.to_string(), },
        source_refno: source,
        dbnum,
        source_sesno: 42,
        noun: "EQUI".into(),
        mesh_id: format!("mesh_{record_id}"),
        world_transform: DMat4::IDENTITY,
        world_bounds: [[0.0; 3], [1.0; 3]],
        ancestors: vec![packed_refno(source), packed_refno(root)],
        shape: ProjectedShape::Baked,
        tube: None,
    }
}

fn tube_record(record_id: &str, branch: RefNo, root: RefNo) -> ProjectedGeometry {
    let mut record = record(record_id, branch, root, 7997);
    record.geometry_id = GeometryId::ImpliedTube {
        container_refno: branch.to_string(),
        route_ordinal: 0,
        from_refno: "7997/1".into(),
        to_refno: "7997/2".into(),
    };
    record.tube = Some(ProjectedTube {
        route_ordinal: 0,
        from: RefNo::new(7997, 1),
        to: RefNo::new(7997, 2),
        invalid: false,
    });
    record
}

fn store() -> ModelMemoryStore { ModelMemoryStore::default() }

fn receipt_for(count: usize, hash: &str) -> RootReceipt {
    RootReceipt {
        source_sesno: 12,
        model_target: None,
        manifest_hash: hash.into(),
        geometry_count: count,
        published_line_count: 0,
        published_via: "regen".into(),
        room: None,
    }
}

#[test]
fn retiring_a_deleted_root_drops_a_receipt_whose_records_are_already_gone() {
    let store = store();
    let root = RefNo::new(24384, 26312);
    let other = RefNo::new(24384, 1);
    let upserts = (0..9u32)
        .map(|index| {
            let source = RefNo::new(24384, 26313 + index);
            record(&format!("24384_{}", 26313 + index), source, root, 8000)
        })
        .collect::<Vec<_>>();
    let sibling = record("24384_9", RefNo::new(24384, 9), other, 8000);
    store.commit(
        ProjectionScope::Current,
        vec![
            ProjectionCommit { upserts, receipt: Some((root, receipt_for(9, "nine"))),..Default::default() },
            ProjectionCommit { upserts: vec![sibling], receipt: Some((other, receipt_for(1, "one"))),..Default::default() },
        ],
    );
    let ids = store
        .records_of_root(ProjectionScope::Current, root)
        .into_iter()
        .map(|row| row.record_id)
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 9);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { removals: ids,..Default::default() }],
    );
    let (torn, left) = store.root_snapshot(ProjectionScope::Current, root).expect("torn overlay still has a receipt");
    assert_eq!(torn.geometry_count, 9);
    assert!(left.is_empty());
    assert_eq!(store.retire_deleted_root(ProjectionScope::Current, root), 0);
    assert!(store.receipt(ProjectionScope::Current, root).is_none());
    assert!(store.root_snapshot(ProjectionScope::Current, root).is_none());
    assert_eq!(store.retire_deleted_root(ProjectionScope::Current, root), 0, "a second delete is a no-op");
    assert_eq!(store.records_of_root(ProjectionScope::Current, other).len(), 1);
    assert!(store.receipt(ProjectionScope::Current, other).is_some());
    let again = (0..9u32)
        .map(|index| {
            record(&format!("again_{index}"), RefNo::new(24384, 27000 + index), root, 8000)
        })
        .collect::<Vec<_>>();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { upserts: again, receipt: Some((root, receipt_for(9, "nine-again"))),..Default::default() }],
    );
    assert_eq!(store.retire_deleted_root(ProjectionScope::Current, root), 9);
    assert!(store.root_snapshot(ProjectionScope::Current, root).is_none());
    assert!(store.records_of_root(ProjectionScope::Current, root).is_empty());
    assert_eq!(store.records_of_root(ProjectionScope::Current, other).len(), 1);
}

/// `Current` 里某个库、盒与给定任一盒相交的记录的构件（打包 refno）。替代 2026-09-22 删掉的每库房间
/// 空间树 `room_members_intersecting`（没有生产读者）：这几条用例钉的是「记录换位 / 换属主 / 删除之后
fn members_intersecting(store: &ModelMemoryStore, dbnum: u32, bounds: &[[[f32; 3]; 2]]) -> BTreeSet<i64> {
    let intersects = |a: &[[f32; 3]; 2], b: &[[f32; 3]; 2]| {
        (0..3).all(|axis| a[0][axis] <= b[1][axis] && b[0][axis] <= a[1][axis])
    };
    store
        .records(ProjectionScope::Current)
        .iter()
        .filter(|record| record.dbnum == dbnum)
        .filter(|record| {
            bounds
                .iter()
                .any(|probe| intersects(&record.world_bounds, probe))
        })
        .map(|record| packed_refno(record.source_refno))
        .collect()
}

#[test]
fn a_partial_commit_only_removes_what_it_names() {
    let store = store();
    let root = RefNo::new(7997, 1);
    let untouched_a = record("a", RefNo::new(7997, 11), root, 7997);
    let untouched_b = record("b", RefNo::new(7997, 12), root, 7997);
    let changed = record("c", RefNo::new(7997, 13), root, 7997);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![untouched_a.clone(), untouched_b.clone(), changed.clone()],
            ..Default::default()
        }],
    );
    let mut rebuilt = changed.clone();
    rebuilt.world_bounds = [[5.0; 3], [6.0; 3]];
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { upserts: vec![rebuilt.clone()], scope: CommitScope::Partial,..Default::default() }],
    );
    let after = store.records_of_root(ProjectionScope::Current, root);
    assert_eq!(after.len(), 3, "没提到的两件不许因为缺席就消失");
    let bounds = |id: &str| {
        after
            .iter()
            .find(|row| row.record_id == id)
            .unwrap_or_else(|| panic!("{id} 应当还在"))
            .world_bounds
    };
    assert_eq!(bounds("a"), untouched_a.world_bounds);
    assert_eq!(bounds("b"), untouched_b.world_bounds);
    assert_eq!(bounds("c"), rebuilt.world_bounds, "点名那件要真的换掉");
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { removals: vec!["b".into()], scope: CommitScope::Partial,..Default::default() }],
    );
    assert_eq!(store.records_of_root(ProjectionScope::Current, root).len(), 2);
}

#[test]
fn a_partial_commit_that_resets_a_branch_still_clears_every_segment_of_it() {
    let store = store();
    let root = RefNo::new(7997, 1);
    let branch = RefNo::new(7997, 21);
    let mut second = tube_record("t2", branch, root);
    second.record_id = "t2".into();
    if let GeometryId::ImpliedTube { route_ordinal, .. } = &mut second.geometry_id {
        *route_ordinal = 1;
    }
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { upserts: vec![tube_record("t1", branch, root), second],..Default::default() }],
    );
    assert_eq!(store.records_of_root(ProjectionScope::Current, root).len(), 2);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            tube_branch_resets: vec![branch],
            upserts: vec![tube_record("t1", branch, root)],
            scope: CommitScope::Partial,
            ..Default::default()
        }],
    );
    assert_eq!(store.records_of_root(ProjectionScope::Current, root).len(), 1, "整段重写不吃「未提及 ≠ 删除」那条——D6 的管段完整性门要在上游挡住这个形状");
}

#[test]
fn a_commit_serialized_before_the_scope_field_reads_back_as_whole_root() {
    let legacy = serde_json::json!({ "tube_branch_resets": [], "removals": [], "upserts": [], "receipt": null, });
    let commit: ProjectionCommit = serde_json::from_value(legacy).expect("旧产物仍要读得进来");
    assert_eq!(commit.scope, CommitScope::WholeRoot);
}

fn shared_recipe(records: &[ProjectedGeometry]) -> (String, usize) {
    crate::model::memory_store::manifest_hash(records).expect("serializable")
}

/// `root_projection_complete` 那道「记录数 == geometry_count」的核。别的几格照调用方的。
#[test]
fn a_partial_receipt_is_stamped_from_the_root_as_it_stands_after_the_delta() {
    let store = store();
    let root = RefNo::new(7997, 1);
    let a = record("a", RefNo::new(7997, 11), root, 7997);
    let b = record("b", RefNo::new(7997, 12), root, 7997);
    let c = record("c", RefNo::new(7997, 13), root, 7997);
    let (whole_hash, whole_count) = shared_recipe(&[a.clone(), b.clone(), c.clone()]);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![a.clone(), b.clone(), c.clone()],
            receipt: Some((
                root,
                RootReceipt {
                    source_sesno: 42,
                    model_target: None,
                    manifest_hash: whole_hash.clone(),
                    geometry_count: whole_count,
                    published_line_count: 0,
                    published_via: "regen".into(),
                    room: None,
                },
            )),
            ..Default::default()
        }],
    );
    let mut rebuilt = c.clone();
    rebuilt.mesh_id = "mesh_c_rebuilt".into();
    rebuilt.source_sesno = 43;
    let stamped = store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            removals: vec!["b".into()],
            upserts: vec![rebuilt.clone()],
            receipt: Some((
                root,
                RootReceipt {
                    source_sesno: 43,
                    model_target: None,
                    manifest_hash: "placeholder".into(),
                    geometry_count: 0,
                    published_line_count: 0,
                    published_via: "unit".into(),
                    room: None,
                },
            )),
            scope: CommitScope::Partial,
            ..Default::default()
        }],
    );
    let after = store.records_of_root(ProjectionScope::Current, root);
    assert_eq!(after.len(), 2, "a 留着、b 删了、c 换了");
    let (expected_hash, expected_count) = shared_recipe(&after);
    let receipt = store.receipt(ProjectionScope::Current, root).expect("局部提交也盖章");
    assert_eq!(receipt.manifest_hash, expected_hash, "章要对得上提交之后这根的全部记录");
    assert_eq!(receipt.geometry_count, expected_count);
    assert_eq!(receipt.geometry_count, after.len());
    assert_ne!(receipt.manifest_hash, "placeholder", "占位值不许入库");
    assert_ne!(receipt.manifest_hash, whole_hash, "记录变了，章就得变");
    let (direct_hash, direct_count) = shared_recipe(&[a.clone(), rebuilt.clone()]);
    assert_eq!(
        (receipt.manifest_hash.as_str(), receipt.geometry_count),
        (direct_hash.as_str(), direct_count),
        "与不经存储、直接对 [a, c'] 跑配方算出的章逐字相同"
    );
    assert_eq!(receipt.source_sesno, 43, "整根前移到 T，照调用方的");
    assert_eq!(receipt.published_via, "unit", "观测列照调用方的");
    assert_eq!(stamped, vec![(root, receipt.clone())], "返回值就是入库的那份，调用方靠它登记 durable 身份");
}

#[test]
fn a_whole_root_receipt_is_stored_exactly_as_the_caller_wrote_it() {
    let store = store();
    let root = RefNo::new(7997, 1);
    let receipt = RootReceipt {
        source_sesno: 42,
        model_target: None,
        manifest_hash: "as-written".into(),
        geometry_count: 9,
        published_line_count: 0,
        published_via: "regen".into(),
        room: None,
    };
    let stamped = store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![record("a", RefNo::new(7997, 11), root, 7997)],
            receipt: Some((root, receipt.clone())),
            ..Default::default()
        }],
    );
    assert_eq!(store.receipt(ProjectionScope::Current, root), Some(receipt.clone()));
    assert_eq!(stamped, vec![(root, receipt)]);
}

#[test]
fn a_partial_receipt_never_describes_a_different_version_than_its_records() {
    let store = store();
    let root = RefNo::new(7997, 1);
    let anchor = record("anchor", RefNo::new(7997, 10), root, 7997);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![anchor],
            receipt: Some((
                root,
                RootReceipt {
                    source_sesno: 42,
                    model_target: None,
                    manifest_hash: "seed".into(),
                    geometry_count: 1,
                    published_line_count: 0,
                    published_via: "regen".into(),
                    room: None,
                },
            )),
            ..Default::default()
        }],
    );
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            barrier.wait();
            for version in 0..2_000u32 {
                let (removals, upserts) = if version % 2 == 0 {
                    let mut one = record("one", RefNo::new(7997, 11), root, 7997);
                    one.mesh_id = format!("v{version}");
                    (vec!["two".to_string()], vec![one])
                } else {
                    let mut two = record("two", RefNo::new(7997, 12), root, 7997);
                    two.mesh_id = format!("v{version}");
                    (vec!["one".to_string()], vec![two])
                };
                store.commit(
                    ProjectionScope::Current,
                    vec![ProjectionCommit {
                        removals,
                        upserts,
                        receipt: Some((
                            root,
                            RootReceipt {
                                source_sesno: 43,
                                model_target: None,
                                manifest_hash: "placeholder".into(),
                                geometry_count: 0,
                                published_line_count: 0,
                                published_via: "unit".into(),
                                room: None,
                            },
                        )),
                        scope: CommitScope::Partial,
                        ..Default::default()
                    }],
                );
            }
        });
        barrier.wait();
        // 读侧不能假设「我转 2000 圈，写侧一定已经交过货」。2 核的 CI runner 上读线程
        let mut observed = 0;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while observed == 0 && std::time::Instant::now() < deadline {
            if let Some((receipt, records)) =
                store.root_snapshot(ProjectionScope::Current, root)
            {
                if receipt.published_via != "unit" {
                    std::thread::yield_now();
                    continue;
                }
                observed += 1;
                assert_eq!(records.len(), receipt.geometry_count);
                assert_eq!(receipt.manifest_hash, shared_recipe(&records).0);
            }
            std::thread::yield_now();
        }
        assert!(observed > 0, "读者至少撞见一次局部提交之后的状态");
        for _ in 0..2_000 {
            if let Some((receipt, records)) =
                store.root_snapshot(ProjectionScope::Current, root)
            {
                if receipt.published_via != "unit" {
                    continue;
                }
                assert_eq!(records.len(), receipt.geometry_count);
                assert_eq!(receipt.manifest_hash, shared_recipe(&records).0);
            }
            std::thread::yield_now();
        }
    });
}

#[test]
fn concurrent_root_snapshots_never_mix_receipts_and_geometry() {
    let store = store();
    let root = RefNo::new(7997, 1);
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            barrier.wait();
            for version in 0..2_000 {
                let count = version % 2 + 1;
                store.commit(
                    ProjectionScope::Current,
                    vec![ProjectionCommit {
                        removals: vec!["one".into(), "two".into()],
                        upserts: ["one", "two"]
                            .into_iter()
                            .take(count)
                            .map(|id| {
                                let mut row = record(id, root, root, 7997);
                                row.mesh_id = version.to_string();
                                row
                            })
                            .collect(),
                        receipt: Some((
                            root,
                            RootReceipt {
                                source_sesno: 42,
                                model_target: None,
                                manifest_hash: version.to_string(),
                                geometry_count: count,
                                published_line_count: 0,
                                published_via: default_published_via(),
                                room: None,
                            },
                        )),
                        ..Default::default()
                    }],
                );
            }
        });
        barrier.wait();
        for _ in 0..2_000 {
            if let Some((receipt, records)) =
                store.root_snapshot(ProjectionScope::Current, root)
            {
                assert_eq!(records.len(), receipt.geometry_count);
                assert!(
                    records
                        .iter()
                        .all(|row| row.mesh_id == receipt.manifest_hash)
                );
            }
            std::thread::yield_now();
        }
    });
}

#[test]
fn root_snapshot_keeps_receipt_and_records_from_one_commit() {
    let store = store();
    let root = RefNo::new(7997, 1);
    let publish = |manifest: &str| {
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![record("one", root, root, 7997)],
                receipt: Some((
                    root,
                    RootReceipt {
                        source_sesno: 42,
                        model_target: None,
                        manifest_hash: manifest.into(),
                        geometry_count: 1,
                        published_line_count: 0,
                        published_via: default_published_via(),
                        room: None,
                    },
                )),
                ..Default::default()
            }],
        )
    };
    publish("old");
    let (receipt, records) = store.root_snapshot(ProjectionScope::Current, root).unwrap();
    publish("new");
    assert_eq!(receipt.manifest_hash, "old");
    assert_eq!(records.len(), receipt.geometry_count);
    assert_eq!(store.root_snapshot(ProjectionScope::Current, root).unwrap().0.manifest_hash, "new");
}

#[test]
fn invalidating_one_dbnum_leaves_other_dbnums_receipts_alone() {
    let store = store();
    let receipt = |sesno: u32| RootReceipt {
        source_sesno: sesno,
        model_target: None,
        manifest_hash: "manifest".into(),
        geometry_count: 1,
        published_line_count: 0,
        published_via: default_published_via(),
        room: None,
    };
    let root_8000 = RefNo::new(8_000, 100);
    let root_8000_second_extent = RefNo::new(8_000 + 0x2000, 7);
    let root_7998 = RefNo::new(7_998, 100);
    store.commit(
        ProjectionScope::Current,
        vec![
            ProjectionCommit {
                upserts: vec![record("a", RefNo::new(8_000, 1), root_8000, 8_000)],
                receipt: Some((root_8000, receipt(37))),
                ..Default::default()
            },
            ProjectionCommit { receipt: Some((root_8000_second_extent, receipt(37))),..Default::default() },
            ProjectionCommit {
                upserts: vec![record("b", RefNo::new(7_998, 1), root_7998, 7_998)],
                receipt: Some((root_7998, receipt(5))),
                ..Default::default()
            },
        ],
    );
    let ack = |dbnum: u32, sesno: u32| RootPublicationAck {
        dbnum,
        source_sesno: sesno,
        geometry_count: 1,
        manifest_hash: "manifest".into(),
        model_target: None,
        room_membership: false,
        room_generation: None,
        medium: crate::model::db_adapter::PersistMedium::Mem,
    };
    store.record_publication_ack(ProjectionScope::Current, root_8000, ack(8_000, 37));
    store.record_publication_ack(ProjectionScope::Current, root_7998, ack(7_998, 5));
    assert_eq!(store.invalidate_receipts_of_dbnum(ProjectionScope::Current, 8_000), 2, "两个 extent 的根都归 8000");
    assert!(store.receipt(ProjectionScope::Current, root_8000).is_none());
    assert!(store.receipt(ProjectionScope::Current, root_8000_second_extent).is_none());
    assert!(store.publication_ack(ProjectionScope::Current, root_8000).is_none());
    let roots = store.roots(ProjectionScope::Current);
    assert_eq!(roots.len(), 3);
    assert!(roots.contains(&root_8000));
    assert!(roots.contains(&root_8000_second_extent));
    assert!(roots.contains(&root_7998));
    store.forget_retired_root(ProjectionScope::Current, root_8000_second_extent);
    assert!(!store.roots(ProjectionScope::Current).contains(&root_8000_second_extent));
    assert!(store.roots(ProjectionScope::Current).contains(&root_8000));
    assert!(store.receipt(ProjectionScope::Current, root_7998).is_some(), "7998 一个回执不动");
    assert!(store.publication_ack(ProjectionScope::Current, root_7998).is_some());
    assert_eq!(store.records_of_root(ProjectionScope::Current, root_8000).len(), 1, "记录照旧可显示，只有回执作废");
    assert_eq!(store.invalidate_receipts_of_dbnum(ProjectionScope::Current, 8_000), 0, "第二次没有可作废的");
    assert_eq!(store.invalidate_receipts_of_dbnum(ProjectionScope::Current, 5_052), 0, "没发布过根的库作废 0 条，不 panic");
}

#[test]
fn complete_publication_ack_is_invalidated_before_candidate_geometry_changes() {
    let store = store();
    let root = RefNo::new(24381, 1);
    let geometry = record("a", RefNo::new(24381, 7), root, 7997);
    let receipt = RootReceipt {
        source_sesno: 42,
        model_target: None,
        manifest_hash: "manifest".into(),
        geometry_count: 1,
        published_line_count: 0,
        published_via: default_published_via(),
        room: None,
    };
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![geometry.clone()],
            receipt: Some((root, receipt.clone())),
            ..Default::default()
        }],
    );
    let ack = RootPublicationAck {
        dbnum: 7997,
        source_sesno: 42,
        geometry_count: 1,
        manifest_hash: "manifest".into(),
        model_target: None,
        room_membership: true,
        room_generation: Some("rooms-v1".into()),
        medium: crate::model::db_adapter::PersistMedium::Mem,
    };
    store.record_publication_ack(ProjectionScope::Current, root, ack.clone());
    assert_eq!(store.publication_ack(ProjectionScope::Current, root), Some(ack.clone()));
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { upserts: vec![geometry], receipt: Some((root, receipt)),..Default::default() }],
    );
    assert!(
        store.publication_ack(ProjectionScope::Current, root).is_none(),
        "a regenerated candidate must be re-published before it is complete"
    );
    store.record_publication_ack(ProjectionScope::Current, root, ack);
    store.clear_dbnum(&RemovalAuthority::for_tests(), 7997);
    assert!(store.publication_ack(ProjectionScope::Current, root).is_none());
}

#[test]
fn missing_root_eviction_is_indexed_scoped_and_idempotent() {
    let store = store();
    let root = RefNo::new(24384, 1);
    let other = RefNo::new(24384, 2);
    assert_eq!(root.dbno(), 8000);
    let receipt = RootReceipt {
        source_sesno: 1,
        model_target: None,
        manifest_hash: "test".into(),
        geometry_count: 1,
        published_line_count: 0,
        published_via: "regen".into(),
        room: None,
    };
    let commit = ProjectionCommit {
        upserts: vec![
            record("deleted", root, root, 8000),
            record("same-db-survivor", other, other, 8000),
            record("other-db-survivor", root, root, 7997),
        ],
        receipt: Some((root, receipt)),
        ..Default::default()
    };
    store.commit(ProjectionScope::Current, vec![commit.clone()]);
    store.commit(ProjectionScope::Historical("before"), vec![commit]);
    let other_epoch = store.commit_epoch(7997);
    let epoch = store.commit_epoch(8000);
    assert!(store.evict_missing_root(root, epoch));
    assert_eq!(store.current_counts(), (2, 0));
    assert_eq!(store.records_of_root(ProjectionScope::Current, other).len(), 1);
    assert_eq!(store.records(ProjectionScope::Historical("before")).len(), 3);
    assert_eq!(store.commit_epoch(7997), other_epoch);
    assert!(store.commit_epoch(8000) > epoch);
    let epoch = store.commit_epoch(8000);
    assert!(store.evict_missing_root(root, epoch));
    assert_eq!(store.commit_epoch(8000), epoch);
}

#[test]
fn missing_root_eviction_rejects_a_concurrent_publication() {
    let store = store();
    let root = RefNo::new(24384, 1);
    let put = || {
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit { upserts: vec![record("model", root, root, 8000)],..Default::default() }],
        )
    };
    put();
    let epoch = store.commit_epoch(8000);
    put();
    assert!(!store.evict_missing_root(root, epoch));
    assert_eq!(store.current_counts(), (1, 0));
}

#[test]
fn room_input_adapter_uses_resident_sources_not_ref0_as_dbnum() {
    let store = store();
    let source = RefNo::new(24381, 7);
    let parent = RefNo::new(24381, 1);
    let mut geometry = record("room_member", source, parent, 7997);
    geometry.world_transform = DMat4::from_translation(glam::DVec3::new(3.0, 4.0, 5.0));
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { upserts: vec![geometry.clone()],..Default::default() }],
    );
    let rows = store.room_records_for_members(&BTreeSet::from([packed_refno(source)]));
    assert_eq!(rows, vec![geometry.clone()]);
    let inst = rows[0].room_inst();
    assert!(inst.has_neg, "baked memory records must match durable booled_id records");
    assert_eq!(inst.refno, crate::model_domain::generation_root::refno_from_e3d(source));
    assert_eq!(inst.owner, crate::model_domain::generation_root::refno_from_e3d(parent));
    assert_eq!(inst.world_trans.translation, glam::Vec3::new(3.0, 4.0, 5.0));
    assert_eq!(inst.insts[0].geo_hash, geometry.mesh_id);
    assert!(store.room_records_for_members(&BTreeSet::from([packed_refno(parent)])).is_empty());
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { removals: vec![geometry.record_id],..Default::default() }],
    );
    assert!(store.room_records_for_members(&BTreeSet::from([packed_refno(source)])).is_empty());
}

#[test]
fn canonical_room_input_is_not_reported_as_a_boolean_mesh() {
    let source = RefNo::new(24381, 8);
    let root = RefNo::new(24381, 1);
    let mut geometry = record("canonical_room_member", source, root, 7997);
    geometry.shape = ProjectedShape::Canonical {
        key: PrimitiveMeshKey::CylinderV3 { segments: 32 },
        local_transform: DMat4::IDENTITY,
        local_bounds: [[-1.0, -1.0, 0.0], [1.0, 1.0, 2.0]],
    };
    assert!(!geometry.room_inst().has_neg);
}

#[test]
fn restored_room_baseline_requires_new_ack_and_is_dbnum_scoped() {
    let store = store();
    let root = RefNo::new(24381, 1);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![record("a", root, root, 7997), record("b", root, root, 1112)],
            ..Default::default()
        }],
    );
    assert!(!store.room_baseline_known(7997));
    assert!(store.ack_rooms(7997, store.commit_epoch(7997)));
    assert!(store.ack_rooms(1112, store.commit_epoch(1112)));
    assert!(store.room_baseline_known(7997));
    let epoch = store.commit_epoch(7997);
    assert!(!store.restore_dbnum(7997, vec![], vec![], epoch + 1));
    assert!(store.room_baseline_known(7997), "rejected restore preserves baseline");
    assert!(store.restore_dbnum(7997, vec![], vec![], epoch));
    assert!(!store.room_baseline_known(7997), "restored empty model may have deleted prior members");
    assert!(store.room_baseline_known(1112), "other database baseline stays valid");
    assert!(!store.ack_rooms(7997, epoch));
    assert!(!store.room_baseline_known(7997));
    assert!(store.ack_rooms(7997, store.commit_epoch(7997)));
    assert!(store.room_baseline_known(7997));
}

#[test]
fn clearing_one_dbnum_drops_only_its_projection_and_advances_the_epoch() {
    let store = store();
    let root_a = RefNo::new(24381, 1);
    let root_b = RefNo::new(24382, 1);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![record("a", root_a, root_a, 7997), record("b", root_b, root_b, 1112),],
            receipt: Some((
                root_a,
                RootReceipt {
                    source_sesno: 42,
                    model_target: None,
                    manifest_hash: "legacy".into(),
                    geometry_count: 1,
                    published_line_count: 0,
                    published_via: default_published_via(),
                    room: None,
                },
            )),
            ..Default::default()
        }],
    );
    assert!(store.receipt(ProjectionScope::Current, root_a).is_some());
    let epoch = store.commit_epoch(7997);
    store.clear_dbnum(&RemovalAuthority::for_tests(), 7997);
    assert!(store.commit_epoch(7997) > epoch);
    assert!(store.records_of_root(ProjectionScope::Current, root_a).is_empty());
    assert!(store.receipt(ProjectionScope::Current, root_a).is_none());
    assert!(!store.roots(ProjectionScope::Current).contains(&root_a));
    assert_eq!(store.records_of_root(ProjectionScope::Current, root_b).len(), 1);
}

#[test]
fn room_changes_preserve_old_bounds_and_newer_obligations() {
    let store = store();
    let root = RefNo::new(24381, 1);
    let member = RefNo::new(24381, 2);
    let original = record("a", member, root, 7997);
    let put = |row| {
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit { upserts: vec![row],..Default::default() }],
        )
    };
    put(original.clone());
    let (baseline, digest, _, _) = store.room_snapshot(7997, true);
    assert!(store.ack_rooms(7997, baseline));
    let mut moved = original.clone();
    moved.world_bounds = [[10.0; 3], [11.0; 3]];
    put(moved.clone());
    let (epoch, moved_digest, changes, records) = store.room_snapshot(7997, false);
    assert_eq!(records.len(), 1);
    assert_ne!(digest, moved_digest);
    assert_eq!(changes[&packed_refno(member)].before, vec![original.world_bounds]);
    assert_eq!(changes[&packed_refno(member)].after, vec![moved.world_bounds]);
    assert!(members_intersecting(&store, 7997, &[original.world_bounds]).is_empty());
    assert!(members_intersecting(&store, 7997, &[moved.world_bounds]).contains(&packed_refno(member)));
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { removals: vec!["a".into()],..Default::default() }],
    );
    assert!(!store.ack_rooms(7997, epoch), "new deletion survives old ACK");
    let (_, _, deleted, records) = store.room_snapshot(7997, false);
    assert!(records.is_empty());
    assert_eq!(deleted[&packed_refno(member)].before, vec![original.world_bounds]);
    assert!(deleted[&packed_refno(member)].after.is_empty());
    put(original);
    assert_eq!(store.room_snapshot(7997, false).1, digest, "content digest is history independent");
}

#[test]
fn replacing_one_record_moves_the_member_without_leaving_old_bounds() {
    let store = store();
    let root = RefNo::new(7997, 100);
    let old_member = RefNo::new(7997, 10);
    let new_member = RefNo::new(7997, 20);
    let mut original = record("same", old_member, root, 7997);
    original.world_bounds = [[0.0; 3], [1.0; 3]];
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { upserts: vec![original],..Default::default() }],
    );
    let mut moved = record("same", new_member, root, 7997);
    moved.world_bounds = [[10.0; 3], [11.0; 3]];
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { upserts: vec![moved],..Default::default() }],
    );
    assert!(members_intersecting(&store, 7997, &[[[0.0; 3], [1.0; 3]]]).is_empty());
    assert_eq!(
        members_intersecting(&store, 7997, &[[[10.0; 3], [11.0; 3]]]),
        BTreeSet::from([packed_refno(new_member)])
    );
}

/// 祖先索引就是旧 `anc CONTAINS <packed>` 的形态：按根能取回子树的全部记录，
#[test]
fn tube_resets_preserve_unrelated_large_projection() {
    let mut state = ScopeState::default();
    let root = RefNo::new(24381, 1);
    for n in 0..50_000 {
        state.insert(record(&format!("solid_{n}"), RefNo::new(24381, n + 2), root, 7997));
    }
    let branches = (0..2_000)
        .map(|n| RefNo::new(24381, 100_000 + n))
        .collect::<Vec<_>>();
    for (n, branch) in branches.iter().enumerate() {
        state.insert(tube_record(&format!("tube_{n}"), *branch, root));
    }
    let started = std::time::Instant::now();
    state.apply(ProjectionCommit { tube_branch_resets: branches,..Default::default() });
    println!("tube-reset-benchmark: 50000 unrelated geometries, 2000 branches, elapsed_us={}", started.elapsed().as_micros());
    assert_eq!(state.geometries.len(), 50_000);
    assert!(state.geometries.values().all(|r| r.tube.is_none()));
}

#[test]
fn tube_resets_follow_source_after_replacement_even_without_ancestor() {
    let mut state = ScopeState::default();
    let a = RefNo::new(24381, 10);
    let b = RefNo::new(24381, 20);
    let root = RefNo::new(24381, 1);
    let mut tube = tube_record("moved", a, root);
    tube.ancestors.clear();
    state.insert(tube.clone());
    tube.source_refno = b;
    state.insert(tube);
    state.insert(tube_record("solid_now", a, root));
    state.insert(record("solid_now", a, root, 7997));
    state.apply(ProjectionCommit { tube_branch_resets: vec![a],..Default::default() });
    assert!(state.geometries.contains_key("moved"));
    assert!(state.geometries.contains_key("solid_now"));
    state.apply(ProjectionCommit { tube_branch_resets: vec![b],..Default::default() });
    assert!(!state.geometries.contains_key("moved"));
    assert!(state.geometries.contains_key("solid_now"));
}

#[test]
fn records_are_reachable_by_root_and_filtered_by_dbnum() {
    let store = store();
    let root = RefNo::new(7997, 100);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![
                record("a", RefNo::new(7997, 1), root, 7997),
                record("b", RefNo::new(7997, 2), root, 7997),
                record("c", RefNo::new(7997, 3), root, 8000),
            ],
            ..ProjectionCommit::default()
        }],
    );
    assert_eq!(store.geometry_ids_of_root(ProjectionScope::Current, 7997, root).len(), 2);
    assert_eq!(store.records_of_root(ProjectionScope::Current, root).len(), 3);
    assert!(store.geometry_ids_of_root(ProjectionScope::Current, 7997, RefNo::new(7997, 999)).is_empty());
}

#[test]
fn a_stale_database_image_is_refused_after_a_concurrent_memory_commit() {
    let store = store();
    let root = RefNo::new(7997, 100);
    let epoch = store.commit_epoch(7997);
    let image = vec![record("a", RefNo::new(7997, 1), root, 7997)];
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { upserts: vec![record("b", RefNo::new(7997, 2), root, 7997)],..ProjectionCommit::default() }],
    );
    assert_ne!(store.commit_epoch(7997), epoch, "提交必须推进纪元");
    assert!(!store.restore_dbnum(7997, image.clone(), vec![], epoch), "纪元已变，旧镜像不许换进来");
    assert_eq!(store.records_of_root(ProjectionScope::Current, root).len(), 1, "被拒的恢复不许动投影，按需生成那条得还在");
    let epoch = store.commit_epoch(7997);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![record("c", RefNo::new(8000, 3), RefNo::new(8000, 100), 8000)],
            ..ProjectionCommit::default()
        }],
    );
    assert!(store.restore_dbnum(7997, image, vec![], epoch), "8000 的提交不该挡住 7997 的恢复");
    let ids = store
        .records_of_root(ProjectionScope::Current, root)
        .into_iter()
        .map(|record| record.record_id)
        .collect::<Vec<_>>();
    assert_eq!(ids, vec!["a".to_string()], "换进来之后就是库里那一份");
}

#[test]
fn removal_clears_the_ancestor_index_too() {
    let store = store();
    let root = RefNo::new(7997, 100);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { upserts: vec![record("a", RefNo::new(7997, 1), root, 7997)],..ProjectionCommit::default() }],
    );
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { removals: vec!["a".into()],..ProjectionCommit::default() }],
    );
    assert!(store.records_of_root(ProjectionScope::Current, root).is_empty());
    assert!(store.records(ProjectionScope::Current).is_empty());
}

#[test]
fn reparent_cohort_preserves_new_owner_in_either_root_order() {
    let old_root = RefNo::new(7997, 100);
    let new_root = RefNo::new(7997, 200);
    let member = RefNo::new(7997, 10);
    for destination_first in [false, true] {
        let store = store();
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![record("moved", member, old_root, 7997), tube_record("tube", member, old_root),],
                ..Default::default()
            }],
        );
        let source = ProjectionCommit {
            removals: vec!["moved".into()],
            tube_branch_resets: vec![member],
            ..Default::default()
        };
        let destination = ProjectionCommit {
            tube_branch_resets: vec![member],
            upserts: vec![record("moved", member, new_root, 7997), tube_record("tube", member, new_root),],
            ..Default::default()
        };
        let commits = if destination_first {
            vec![destination, source]
        } else {
            vec![source, destination]
        };
        store.commit(ProjectionScope::Current, commits);
        assert_eq!(
            members_intersecting(&store, 7997, &[[[0.0; 3], [1.0; 3]]]),
            BTreeSet::from([packed_refno(member)]),
            "destination_first={destination_first}"
        );
        assert!(store.records_of_root(ProjectionScope::Current, old_root).is_empty());
        assert_eq!(
            store.records_of_root(ProjectionScope::Current, new_root).len(),
            2,
            "destination_first={destination_first}"
        );
        assert_eq!(store.records(ProjectionScope::Current).len(), 2);
    }
}

/// `DELETE pe:⟨branch⟩->tubi_relate` 就是这个范围。
#[test]
fn a_branch_reset_clears_only_that_branch_tubes() {
    let store = store();
    let root = RefNo::new(7997, 100);
    let branch = RefNo::new(7997, 10);
    let other = RefNo::new(7997, 20);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![
                tube_record("derived_a", branch, root),
                tube_record("derived_b", branch, root),
                tube_record("derived_c", other, root),
                record("7997_10", branch, root, 7997),
            ],
            ..ProjectionCommit::default()
        }],
    );
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            tube_branch_resets: vec![branch],
            upserts: vec![tube_record("derived_d", branch, root)],
            ..ProjectionCommit::default()
        }],
    );
    let ids = store
        .records(ProjectionScope::Current)
        .into_iter()
        .map(|record| record.record_id)
        .collect::<Vec<_>>();
    assert_eq!(ids, vec!["7997_10", "derived_c", "derived_d"]);
}

#[test]
fn scopes_are_isolated_and_droppable() {
    let store = store();
    let root = RefNo::new(7997, 100);
    let upsert = |record_id: &str| ProjectionCommit {
        upserts: vec![record(record_id, RefNo::new(7997, 1), root, 7997)],
        ..ProjectionCommit::default()
    };
    store.commit(ProjectionScope::Current, vec![upsert("live")]);
    store.commit(ProjectionScope::Historical("7997_100@24"), vec![upsert("snap")]);
    assert_eq!(store.records(ProjectionScope::Current).len(), 1);
    assert_eq!(store.records(ProjectionScope::Historical("7997_100@24")).len(), 1);
    store.drop_scope(ProjectionScope::Historical("7997_100@24"));
    assert!(store.records(ProjectionScope::Historical("7997_100@24")).is_empty());
    assert_eq!(store.records(ProjectionScope::Current).len(), 1);
}

#[test]
fn the_published_session_watermark_only_rises() {
    let store = store();
    let root = RefNo::new(7997, 100);
    let mut newer = record("a", RefNo::new(7997, 1), root, 7997);
    newer.source_sesno = 43;
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { upserts: vec![newer],..ProjectionCommit::default() }],
    );
    assert_eq!(store.published_sesno(ProjectionScope::Current, 7997), Some(43));
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { removals: vec!["a".into()],..ProjectionCommit::default() }],
    );
    assert_eq!(store.published_sesno(ProjectionScope::Current, 7997), Some(43));
    assert_eq!(store.published_sesno(ProjectionScope::Current, 8000), None);
}

#[test]
fn snapshot_fence_invalidates_receipts_but_keeps_projected_records() {
    let store = store();
    let root = RefNo::new(7997, 100);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![record("a", RefNo::new(7997, 1), root, 7997)],
            receipt: Some((
                root,
                RootReceipt {
                    source_sesno: 42,
                    model_target: None,
                    manifest_hash: "manifest".into(),
                    geometry_count: 1,
                    published_line_count: 0,
                    published_via: "regen".into(),
                    room: None,
                },
            )),
            ..ProjectionCommit::default()
        }],
    );
    assert_eq!(store.invalidate_all_receipts(ProjectionScope::Current), 1);
    assert!(store.receipt(ProjectionScope::Current, root).is_none());
    assert_eq!(store.records(ProjectionScope::Current).len(), 1);
    assert_eq!(store.invalidate_all_receipts(ProjectionScope::Current), 0);
}

/// 与旧 `published_root_projection_complete` 同一判据。
#[test]
fn a_root_is_complete_only_with_matching_counts_and_present_meshes() {
    let store = store();
    let root = RefNo::new(7997, 100);
    let mesh_dir = std::env::temp_dir().join(format!(
        "model-memory-store-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&mesh_dir).unwrap();
    let mesh = mesh_dir.join("mesh_a.mesh");
    std::fs::write(&mesh, b"fixture").unwrap();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![record("a", RefNo::new(7997, 1), root, 7997)],
            receipt: Some((
                root,
                RootReceipt {
                    source_sesno: 42,
                    model_target: None,
                    manifest_hash: "manifest".into(),
                    geometry_count: 1,
                    published_line_count: 0,
                    published_via: "regen".into(),
                    room: None,
                },
            )),
            ..ProjectionCommit::default()
        }],
    );
    assert!(store.root_projection_complete(ProjectionScope::Current, root, &mesh_dir));
    std::fs::remove_file(&mesh).unwrap();
    assert!(!store.root_projection_complete(ProjectionScope::Current, root, &mesh_dir), "少一个 mesh 文件就得退回全量重算");
    std::fs::write(&mesh, b"fixture").unwrap();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { upserts: vec![record("b", RefNo::new(7997, 2), root, 7997)],..ProjectionCommit::default() }],
    );
    assert!(!store.root_projection_complete(ProjectionScope::Current, root, &mesh_dir), "记录数与回执对不上同样不算完整");
    std::fs::remove_dir_all(mesh_dir).unwrap();
}

#[test]
fn an_old_same_session_ack_cannot_advance_the_durable_watermark() {
    let store = ModelMemoryStore::default();
    let root = RefNo::new(7997, 300);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            receipt: Some((
                root,
                RootReceipt {
                    source_sesno: 42,
                    model_target: None,
                    manifest_hash: "new-content".into(),
                    geometry_count: 0,
                    published_line_count: 0,
                    published_via: "regen".into(),
                    room: None,
                },
            )),
            ..Default::default()
        }],
    );
    let accepted = store.record_publication_ack(
        ProjectionScope::Current,
        root,
        RootPublicationAck {
            dbnum: root.dbno(),
            source_sesno: 42,
            geometry_count: 0,
            manifest_hash: "old-content".into(),
            model_target: None,
            room_membership: false,
            room_generation: None,
            medium: crate::model::db_adapter::PersistMedium::RocksDb,
        },
    );
    assert!(!accepted);
    assert!(store.root_needs_persist(root));
    assert_eq!(store.pending_roots_of_dbnum(root.dbno()), vec![root]);
    assert!(store.record_publication_ack(
        ProjectionScope::Current,
        root,
        RootPublicationAck {
            dbnum: root.dbno(),
            source_sesno: 42,
            geometry_count: 0,
            manifest_hash: "new-content".into(),
            model_target: None,
            room_membership: false,
            room_generation: None,
            medium: crate::model::db_adapter::PersistMedium::RocksDb,
        },
    ));
    assert!(store.pending_roots_of_dbnum(root.dbno()).is_empty());
}

fn limit_receipt(manifest_hash: &str, geometry_count: usize) -> RootReceipt {
    RootReceipt {
        source_sesno: 42,
        model_target: None,
        manifest_hash: manifest_hash.into(),
        geometry_count,
        published_line_count: 0,
        published_via: "regen".into(),
        room: None,
    }
}

fn ack_matching(
    receipt: &RootReceipt,
    dbnum: u32,
    medium: crate::model::db_adapter::PersistMedium,
) -> RootPublicationAck {
    RootPublicationAck {
        dbnum,
        source_sesno: receipt.source_sesno,
        geometry_count: receipt.geometry_count,
        manifest_hash: receipt.manifest_hash.clone(),
        model_target: receipt.model_target.clone(),
        room_membership: false,
        room_generation: None,
        medium,
    }
}

fn commit_root(store: &ModelMemoryStore, root: RefNo, record_id: &str) -> RootReceipt {
    let receipt = limit_receipt(&format!("manifest-{record_id}"), 1);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![record(record_id, RefNo::new(root.word0, root.word1 + 1000), root, root.dbno())],
            receipt: Some((root, receipt.clone())),
            ..Default::default()
        }],
    );
    receipt
}

/// ADR-099：一批根的回执会话与输入逐项对应；没有回执、回执被作废的根是 `None`；别的投影域里的回执不算。
#[test]
fn receipt_sesnos_answer_each_root_in_order_and_only_for_live_receipts() {
    let store = store();
    let generated = RefNo::new(7997, 11);
    let never = RefNo::new(7997, 12);
    let invalidated = RefNo::new(7997, 13);
    commit_root(&store, generated, "g");
    commit_root(&store, invalidated, "i");
    store.invalidate_receipt(ProjectionScope::Current, invalidated);
    assert_eq!(
        store.receipt_sesnos(ProjectionScope::Current, &[never, generated, invalidated, generated]),
        vec![None, Some(42), None, Some(42)]
    );
    assert_eq!(store.receipt_sesnos(ProjectionScope::Historical("7997_11@42"), &[generated]), vec![None]);
    assert!(store.receipt_sesnos(ProjectionScope::Current, &[]).is_empty());
}

#[test]
fn receipt_roots_under_an_ancestor_lists_the_committed_roots_below_it() {
    let store = store();
    let zone = RefNo::new(7997, 10);
    let other_zone = RefNo::new(7997, 20);
    let bran_a = RefNo::new(7997, 11);
    let bran_b = RefNo::new(7997, 12);
    let bran_c = RefNo::new(7997, 21);
    for (root, zone_of, id) in [
        (bran_a, zone, "a"),
        (bran_b, zone, "b"),
        (bran_c, other_zone, "c"),
    ] {
        let mut geometry = record(id, RefNo::new(root.word0, root.word1 + 1000), root, 7997);
        geometry.ancestors.push(packed_refno(zone_of));
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![geometry],
                receipt: Some((root, limit_receipt(&format!("manifest-{id}"), 1))),
                ..Default::default()
            }],
        );
    }
    assert_eq!(store.receipt_roots_under(ProjectionScope::Current, zone), vec![bran_a, bran_b]);
    assert_eq!(store.receipt_roots_under(ProjectionScope::Current, bran_a), vec![bran_a]);
    assert!(store.receipt_roots_under(ProjectionScope::Current, RefNo::new(7997, 99)).is_empty());
    assert_eq!(
        store.receipt_root_above(ProjectionScope::Current, RefNo::new(7997, 1011)),
        Some(bran_a),
        "BRAN 里的一个件要找到它的 BRAN"
    );
    assert_eq!(store.receipt_root_above(ProjectionScope::Current, bran_a), None, "根自己走精确根那条路");
    assert_eq!(store.receipt_root_above(ProjectionScope::Current, zone), None, "祖先不是「根以下」");
    assert_eq!(store.receipt_root_above(ProjectionScope::Current, RefNo::new(7997, 99)), None);
}

#[test]
fn receipt_roots_under_lists_only_the_outermost_roots_and_never_a_root_that_encloses_the_node() {
    let store = store();
    let site = RefNo::new(7330, 1);
    let zone = RefNo::new(7330, 2);
    let stru = RefNo::new(7330, 804);
    let subs_a = RefNo::new(7330, 812);
    let subs_b = RefNo::new(7330, 823);
    let lone_subs = RefNo::new(7330, 911);
    let lone_stru = RefNo::new(7330, 906);
    let nested = |id: &str, source: u32, subs: RefNo, outer: RefNo| {
        let mut geometry = record(id, RefNo::new(7330, source), subs, 7330);
        geometry.ancestors.extend([outer, zone, site].map(packed_refno));
        geometry
    };
    store.commit(
        ProjectionScope::Current,
        vec![
            ProjectionCommit {
                upserts: vec![nested("a", 813, subs_a, stru), nested("b", 824, subs_b, stru),],
                receipt: Some((stru, limit_receipt("manifest-stru", 2))),
                ..Default::default()
            },
            ProjectionCommit { receipt: Some((subs_a, limit_receipt("manifest-subs-a", 1))),..Default::default() },
            ProjectionCommit { receipt: Some((subs_b, limit_receipt("manifest-subs-b", 1))),..Default::default() },
            ProjectionCommit {
                upserts: vec![nested("c", 912, lone_subs, lone_stru)],
                receipt: Some((lone_subs, limit_receipt("manifest-lone", 1))),
                ..Default::default()
            },
        ],
    );
    let under = |node: RefNo| store.receipt_roots_under(ProjectionScope::Current, node);
    assert_eq!(under(site), vec![stru, lone_subs], "SITE 名下：804 把 812 / 823 带出来，不单列；911 头上的 906 没有回执，它自己就是最外层");
    assert_eq!(under(zone), vec![stru, lone_subs]);
    assert_eq!(under(stru), vec![stru], "自己有回执：只有自己");
    assert_eq!(under(lone_stru), vec![lone_subs], "没有回执的外层节点：列它名下有回执的根");
    assert_eq!(under(subs_a), vec![subs_a]);
    let inner = RefNo::new(7330, 813);
    assert!(under(inner).is_empty(), "根里面的节点名下没有根：不能因为链里有它就把整根列出来");
    assert_eq!(store.receipt_root_above(ProjectionScope::Current, inner), Some(subs_a), "它头上最近的有回执的根");
    let (_, records) = store.root_snapshot(ProjectionScope::Current, stru).expect("804 有回执");
    assert_eq!(records.len(), 2);
}

#[test]
fn the_root_limit_evicts_durably_acked_roots_oldest_commit_first_and_never_unacked_ones() {
    use crate::model::db_adapter::PersistMedium;
    let store = store();
    let roots: Vec<RefNo> = (1..=4).map(|n| RefNo::new(7997, n)).collect();
    let receipts: Vec<RootReceipt> = roots
        .iter()
        .enumerate()
        .map(|(i, root)| commit_root(&store, *root, &format!("r{}", i + 1)))
        .collect();
    for i in [0, 1, 3] {
        assert!(store.record_publication_ack(
            ProjectionScope::Current,
            roots[i],
            ack_matching(&receipts[i], 7997, PersistMedium::RocksDb),
        ));
    }

    let untouched = store.enforce_root_limit(0, false);
    assert_eq!(
        untouched,
        OverlayEviction { limit: 0, resident_before: 4, evicted: 0, resident_after: 4, },
        "0 = 不限，什么都不做"
    );
    assert!(!untouched.still_over_limit());
    let outcome = store.enforce_root_limit(2, false);
    assert_eq!(
        outcome,
        OverlayEviction { limit: 2, resident_before: 4, evicted: 2, resident_after: 2, },
        "{outcome:?}"
    );
    assert!(!outcome.still_over_limit());
    for gone in [roots[0], roots[1]] {
        assert!(store.receipt(ProjectionScope::Current, gone).is_none(), "{gone} 最旧、已落盘：先出");
        assert!(store.publication_ack(ProjectionScope::Current, gone).is_none());
        assert!(store.records_of_root(ProjectionScope::Current, gone).is_empty(), "整根记录一起掉");
    }
    for kept in [roots[2], roots[3]] {
        assert!(store.receipt(ProjectionScope::Current, kept).is_some(), "{kept} 留下");
        assert_eq!(store.records_of_root(ProjectionScope::Current, kept).len(), 1);
    }
    assert_eq!(store.current_counts(), (2, 2));
    assert_eq!(store.overlay_evictions_total(), 2);
    let outcome = store.enforce_root_limit(1, false);
    assert_eq!((outcome.evicted, outcome.resident_after), (1, 1), "{outcome:?}");
    assert!(store.receipt(ProjectionScope::Current, roots[2]).is_some(), "没落盘的根一条不丢");
    assert!(store.receipt(ProjectionScope::Current, roots[3]).is_none());
    commit_root(&store, RefNo::new(7997, 5), "r5");
    let stuck = store.enforce_root_limit(1, false);
    assert_eq!(
        stuck,
        OverlayEviction { limit: 1, resident_before: 2, evicted: 0, resident_after: 2, },
        "{stuck:?}"
    );
    assert!(stuck.still_over_limit(), "剩下的全是没落盘的根");
    assert_eq!(store.overlay_evictions_total(), 3);
}

/// d-149：kv-mem 介质的 ACK 不算「库里有这一版」；一根在 ACK 之后又提交了一版，ACK 随候选几何
#[test]
fn a_mem_ack_or_a_root_republished_after_its_ack_does_not_make_it_evictable() {
    use crate::model::db_adapter::PersistMedium;
    let store = store();
    let mem_root = RefNo::new(7997, 1);
    let stale_root = RefNo::new(7997, 2);
    let durable_root = RefNo::new(7997, 3);
    let mem_receipt = commit_root(&store, mem_root, "mem");
    assert!(store.record_publication_ack(
        ProjectionScope::Current,
        mem_root,
        ack_matching(&mem_receipt, 7997, PersistMedium::Mem),
    ));
    let stale_receipt = commit_root(&store, stale_root, "stale");
    assert!(store.record_publication_ack(
        ProjectionScope::Current,
        stale_root,
        ack_matching(&stale_receipt, 7997, PersistMedium::RocksDb),
    ));
    commit_root(&store, stale_root, "stale-v2");
    assert!(store.publication_ack(ProjectionScope::Current, stale_root).is_none());
    let durable_receipt = commit_root(&store, durable_root, "durable");
    assert!(store.record_publication_ack(
        ProjectionScope::Current,
        durable_root,
        ack_matching(&durable_receipt, 7997, PersistMedium::RocksDb),
    ));
    let outcome = store.enforce_root_limit(1, false);
    assert_eq!((outcome.evicted, outcome.resident_after), (1, 2), "{outcome:?}");
    assert!(store.receipt(ProjectionScope::Current, durable_root).is_none(), "唯一的候选");
    assert!(store.receipt(ProjectionScope::Current, mem_root).is_some(), "kv-mem 的 ACK 不算落盘");
    assert!(store.receipt(ProjectionScope::Current, stale_root).is_some(), "ACK 之后又提交过的根，新版还没落盘");
    assert!(outcome.still_over_limit());
}

/// d-149 补丁（2026-09-22）：ACK 房间代号是本进程写过的 stray 代号、库上又还没盖到这一代的根，
/// 是 F3 唯一点得到它的证据（`room::recompute::stale_acked_roots` / `query_service::room_calculation_status`
#[test]
fn a_root_whose_ack_carries_an_unstamped_stray_room_generation_is_not_evictable() {
    use crate::model::db_adapter::PersistMedium;
    let store = store();
    let ack_with_rooms = |receipt: &RootReceipt, generation: &str| {
        let mut ack = ack_matching(receipt, 7997, PersistMedium::RocksDb);
        ack.room_membership = true;
        ack.room_generation = Some(generation.into());
        ack
    };
    let evidence_a = RefNo::new(7997, 1);
    let evidence_b = RefNo::new(7997, 2);
    let plain = RefNo::new(7997, 3);
    for (root, name, generation) in [
        (evidence_a, "evidence-a", "g2"),
        (evidence_b, "evidence-b", "g2"),
        (plain, "plain", "g1"),
    ] {
        let receipt = commit_root(&store, root, name);
        assert!(store.record_publication_ack(ProjectionScope::Current, root, ack_with_rooms(&receipt, generation)));
    }
    store.note_stray_generation_written(7997, "g2");
    let outcome = store.enforce_root_limit(1, false);
    assert_eq!(
        outcome,
        OverlayEviction { limit: 1, resident_before: 3, evicted: 1, resident_after: 2, },
        "{outcome:?}"
    );
    assert!(outcome.still_over_limit(), "剩下的都是带 stray 代号的 ACK");
    assert!(store.receipt(ProjectionScope::Current, plain).is_none());
    for kept in [evidence_a, evidence_b] {
        assert!(store.receipt(ProjectionScope::Current, kept).is_some(), "{kept} 的 ACK 是 F3 证据，留着");
        assert!(
            store
                .publication_ack(ProjectionScope::Current, kept)
                .is_some_and(|ack| ack.room_generation.as_deref() == Some("g2")),
            "ACK 原样，不改代号"
        );
    }

    store.note_room_generation_stamped(7997, Some("g3"));
    let still = store.enforce_root_limit(1, false);
    assert_eq!((still.evicted, still.resident_after), (0, 2), "{still:?}");
    store.note_room_generation_stamped(7997, None);
    let cleared = store.enforce_root_limit(1, false);
    assert_eq!((cleared.evicted, cleared.resident_after), (0, 2), "{cleared:?}");
    store.note_room_generation_stamped(7997, Some("g2"));
    let released = store.enforce_root_limit(1, false);
    assert_eq!((released.evicted, released.resident_after), (1, 1), "{released:?}");
    assert!(!released.still_over_limit());
    assert!(store.receipt(ProjectionScope::Current, evidence_a).is_none(), "盖到同一代之后按提交序出：最旧的先");
    assert!(store.receipt(ProjectionScope::Current, evidence_b).is_some());
    assert_eq!(store.overlay_evictions_total(), 2);
}

/// （[`ModelMemoryStore::clear_stamped_room_generations`]），整库重算盖章换成新代
/// （[`ModelMemoryStore::note_room_generation_stamped`]）。镜像落后的后果在第二相里钉住：
/// ——而它是 `room::recompute::request_for_task` 的空段定向与 `query_service::room_calculation_status`
#[test]
fn the_eviction_mirror_follows_the_durable_room_generation() {
    use crate::model::db_adapter::PersistMedium;
    let store = store();
    let ack_with_rooms = |receipt: &RootReceipt, generation: &str| {
        let mut ack = ack_matching(receipt, 7997, PersistMedium::RocksDb);
        ack.room_membership = true;
        ack.room_generation = Some(generation.into());
        ack
    };
    let evidence = RefNo::new(7997, 1);
    let plain_a = RefNo::new(7997, 2);
    let plain_b = RefNo::new(7997, 3);
    for (root, name, generation) in [
        (evidence, "evidence", "g2"),
        (plain_a, "plain-a", "g1"),
        (plain_b, "plain-b", "g1"),
    ] {
        let receipt = commit_root(&store, root, name);
        assert!(store.record_publication_ack(ProjectionScope::Current, root, ack_with_rooms(&receipt, generation)));
    }
    store.note_stray_generation_written(7997, "g2");
    store.note_room_generation_stamped(7997, Some("g2"));
    store.clear_stamped_room_generations();
    let cleared = store.enforce_root_limit(2, false);
    assert_eq!((cleared.evicted, cleared.resident_after), (1, 2), "{cleared:?}");
    assert!(store.receipt(ProjectionScope::Current, evidence).is_some(), "库上没有那一代时，本进程写过代号的那枚 ACK 仍是 F3 证据，不进候选");
    assert!(store.receipt(ProjectionScope::Current, plain_a).is_none(), "出的是最旧的普通根");
    assert!(
        store.receipt(ProjectionScope::Current, evidence).is_some()
            && store.receipt(ProjectionScope::Current, plain_b).is_some(),
        "控制：这一相开始前两根都在"
    );
    store.note_room_generation_stamped(7997, Some("g2"));
    let stamped = store.enforce_root_limit(1, false);
    assert_eq!((stamped.evicted, stamped.resident_after), (1, 1), "{stamped:?}");
    assert!(store.receipt(ProjectionScope::Current, evidence).is_none(), "盖到同一代之后这一代不再是证据，按提交序出");
    assert!(store.receipt(ProjectionScope::Current, plain_b).is_some());
}

/// d-149 补丁 D7（2026-09-22）：房间开关开着时，ACK 没带房间代号的根（发布时没算房间）是
/// `room::recompute::stale_acked_roots` 会点名补边的那一类——不进逐出候选；开关关着时它与普通根无异。
#[test]
fn a_root_published_without_room_membership_while_the_switch_is_on_is_not_evictable() {
    use crate::model::db_adapter::PersistMedium;
    let store = store();
    let owed = RefNo::new(7997, 1);
    let with_rooms = RefNo::new(7997, 2);
    let owed_receipt = commit_root(&store, owed, "owed");
    assert!(store.record_publication_ack(
        ProjectionScope::Current,
        owed,
        ack_matching(&owed_receipt, 7997, PersistMedium::RocksDb),
    ));
    let with_rooms_receipt = commit_root(&store, with_rooms, "with-rooms");
    let mut ack = ack_matching(&with_rooms_receipt, 7997, PersistMedium::RocksDb);
    ack.room_membership = true;
    ack.room_generation = Some("g1".into());
    assert!(store.record_publication_ack(ProjectionScope::Current, with_rooms, ack));

    // 开关开着：最旧的 owed 欠着房间边，不逐——出的是带代号的 with_rooms；剩下那根收不下去、如实报。
    let outcome = store.enforce_root_limit(1, true);
    assert_eq!(
        outcome,
        OverlayEviction { limit: 1, resident_before: 2, evicted: 1, resident_after: 1, },
        "{outcome:?}"
    );
    assert!(store.receipt(ProjectionScope::Current, owed).is_some(), "欠房间边的根留着");
    assert!(store.receipt(ProjectionScope::Current, with_rooms).is_none());
    commit_root(&store, RefNo::new(7997, 3), "third");
    let stuck = store.enforce_root_limit(1, true);
    assert_eq!((stuck.evicted, stuck.resident_after), (0, 2), "{stuck:?}");
    assert!(stuck.still_over_limit(), "owed 不进候选、third 没 ACK：收不下去");
    let released = store.enforce_root_limit(1, false);
    assert_eq!((released.evicted, released.resident_after), (1, 1), "{released:?}");
    assert!(store.receipt(ProjectionScope::Current, owed).is_none());
    assert_eq!(store.overlay_evictions_total(), 2);
}

/// 2026-09-22 审核 D3（内存控制计划 P2）：源上确认没了的根整个从缓存态掉——记录、回执之外，ACK / 提交序号 /
#[test]
fn evicting_a_missing_root_leaves_no_orphan_ack_or_tick() {
    use crate::model::db_adapter::PersistMedium;
    let store = store();
    let gone = RefNo::new(7997, 1);
    let kept = RefNo::new(7997, 2);
    for (root, name) in [(gone, "gone"), (kept, "kept")] {
        let receipt = commit_root(&store, root, name);
        assert!(store.record_publication_ack(
            ProjectionScope::Current,
            root,
            ack_matching(&receipt, 7997, PersistMedium::RocksDb),
        ));
    }
    let before = store.overlay_footprint();
    assert_eq!((before.records, before.roots, before.acks), (2, 2, 2));
    let (baseline, _, _, _) = store.room_snapshot(7997, true);
    assert!(store.ack_rooms(7997, baseline));
    let epoch = store.commit_epoch(7997);
    assert!(store.evict_missing_root(gone, epoch));
    let after = store.overlay_footprint();
    assert_eq!((after.records, after.roots, after.acks), (1, 1, 1), "ACK 跟回执一起走，不留孤儿: {after:?}");
    assert!(store.publication_ack(ProjectionScope::Current, gone).is_none());
    assert!(store.publication_ack(ProjectionScope::Current, kept).is_some());
    {
        let scopes = store.read(super::LockLane::Current);
        let state = scopes.get(&ScopeKey::Current).expect("current scope");
        assert!(!state.commit_ticks.contains_key(&packed_refno(gone)), "提交序号也不留");
        assert!(state.commit_ticks.contains_key(&packed_refno(kept)));
    }
    let (_, _, changes, _) = store.room_snapshot(7997, false);
    let gone_member = packed_refno(RefNo::new(gone.word0, gone.word1 + 1000));
    assert!(
        changes
            .get(&gone_member)
            .is_some_and(|change| change.before.len() == 1 && change.after.is_empty()),
        "源上没了的根是删除，进房间变化账: {changes:?}"
    );
    assert_eq!(changes.len(), 1, "kept 没动，账上只有 gone 那一条");
    let outcome = store.enforce_root_limit(1, false);
    assert_eq!((outcome.resident_before, outcome.evicted, outcome.resident_after), (1, 0, 1), "{outcome:?}");
}

#[test]
fn evicting_a_nested_root_keeps_the_records_its_resident_parent_still_holds() {
    use crate::model::db_adapter::PersistMedium;
    let store = store();
    let parent = RefNo::new(7997, 10);
    let nested = RefNo::new(7997, 20);
    let mut own = record("own", RefNo::new(7997, 11), parent, 7997);
    own.ancestors = vec![packed_refno(own.source_refno), packed_refno(parent)];
    let mut shared = record("shared", RefNo::new(7997, 21), nested, 7997);
    shared.ancestors = vec![packed_refno(shared.source_refno), packed_refno(nested), packed_refno(parent),];
    let parent_receipt = limit_receipt("parent", 2);
    let nested_receipt = limit_receipt("nested", 1);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![own, shared],
            receipt: Some((parent, parent_receipt.clone())),
            ..Default::default()
        }],
    );
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { receipt: Some((nested, nested_receipt.clone())),..Default::default() }],
    );
    assert_eq!(store.records_of_root(ProjectionScope::Current, parent).len(), 2);
    assert_eq!(store.records_of_root(ProjectionScope::Current, nested).len(), 1);
    assert!(store.record_publication_ack(
        ProjectionScope::Current,
        nested,
        ack_matching(&nested_receipt, 7997, PersistMedium::RocksDb),
    ));
    let outcome = store.enforce_root_limit(1, false);
    assert_eq!((outcome.evicted, outcome.resident_after), (1, 1), "{outcome:?}");
    assert!(store.receipt(ProjectionScope::Current, nested).is_none());
    assert_eq!(store.records_of_root(ProjectionScope::Current, parent).len(), 2, "共有记录归父根的回执继续持有，一条不掉");
    assert_eq!(store.current_counts(), (2, 1));
    let store = ModelMemoryStore::default();
    let mut own = record("own", RefNo::new(7997, 11), parent, 7997);
    own.ancestors = vec![packed_refno(own.source_refno), packed_refno(parent)];
    let mut shared = record("shared", RefNo::new(7997, 21), nested, 7997);
    shared.ancestors = vec![packed_refno(shared.source_refno), packed_refno(nested), packed_refno(parent),];
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![own, shared],
            receipt: Some((parent, parent_receipt.clone())),
            ..Default::default()
        }],
    );
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { receipt: Some((nested, nested_receipt)),..Default::default() }],
    );
    assert!(store.record_publication_ack(
        ProjectionScope::Current,
        parent,
        ack_matching(&parent_receipt, 7997, PersistMedium::RocksDb),
    ));
    let outcome = store.enforce_root_limit(1, false);
    assert_eq!((outcome.evicted, outcome.resident_after), (1, 1), "{outcome:?}");
    assert!(store.receipt(ProjectionScope::Current, parent).is_none());
    assert_eq!(store.records_of_root(ProjectionScope::Current, nested).len(), 1, "嵌套根仍持有共有的那条");
    assert_eq!(store.current_counts(), (1, 1), "父根独有的那条掉了");
}

#[test]
fn the_overlay_footprint_counts_what_is_resident_and_grows_with_it() {
    use crate::model::db_adapter::PersistMedium;
    let store = store();
    assert_eq!(store.overlay_footprint(), OverlayFootprint::default());
    let root = RefNo::new(7997, 1);
    let receipt = commit_root(&store, root, "one");
    let after_one = store.overlay_footprint();
    assert_eq!((after_one.records, after_one.roots, after_one.acks), (1, 1, 0), "{after_one:?}");
    assert!(
        after_one.approx_bytes
            >= std::mem::size_of::<ProjectedGeometry>() + std::mem::size_of::<RootReceipt>(),
        "{after_one:?}"
    );
    assert_eq!((after_one.records, after_one.roots), store.current_counts(), "条数与 current_counts 同一口径");
    assert!(store.record_publication_ack(
        ProjectionScope::Current,
        root,
        ack_matching(&receipt, 7997, PersistMedium::RocksDb),
    ));
    let with_ack = store.overlay_footprint();
    assert_eq!(with_ack.acks, 1);
    assert!(with_ack.approx_bytes > after_one.approx_bytes, "ACK 也算钱");
    let short = record("short", RefNo::new(7997, 11), RefNo::new(7997, 10), 7997);
    let mut long = short.clone();
    long.record_id = "long!".into();
    long.ancestors = vec![1, 2, 3, 4, 5, 6];
    assert!(approx_record_bytes(&long) > approx_record_bytes(&short));
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { upserts: vec![short, long],..Default::default() }],
    );
    let with_more = store.overlay_footprint();
    assert_eq!(with_more.records, 3);
    assert!(with_more.approx_bytes > with_ack.approx_bytes);
    store.clear_dbnum(&RemovalAuthority::for_tests(), 7997);
    let cleared = store.overlay_footprint();
    assert_eq!(
        (cleared.records, cleared.roots, cleared.acks, cleared.approx_bytes),
        (0, 0, 0, 0),
        "删光之后记录那半的账也归零: {cleared:?}"
    );
}

/// ACK 记下就从回执上摘掉；`approx_bytes` 把它算进去、`receipt_room_bytes` 单列——没 ACK 的根带着、
#[test]
fn a_matching_ack_drops_the_carried_room_edges_from_the_receipt() {
    use crate::model::db_adapter::PersistMedium;
    let store = store();
    let root = RefNo::new(7997, 1);
    let mut receipt = limit_receipt("with-rooms", 1);
    receipt.room = Some(CarriedRoomEdges {
        generation: "g1".into(),
        elements: (0..40).map(|i| format!("24381/{}", 1001 + i)).collect(),
        edges: (0..40)
            .map(|i| CarriedRoomEdge {
                panel: "24381/5000".into(),
                room_num: "R512".into(),
                member: format!("24381/{}", 1001 + i),
                inside_count: 8,
                center_dist: 120.5,
            })
            .collect(),
    });
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![record("with-rooms", RefNo::new(7997, 1001), root, 7997)],
            receipt: Some((root, receipt.clone())),
            ..Default::default()
        }],
    );
    let carrying = store.overlay_footprint();
    assert!(carrying.receipt_room_bytes > 0, "{carrying:?}");
    assert!(
        store
            .receipt(ProjectionScope::Current, root)
            .is_some_and(|receipt| receipt.room.is_some())
    );
    let mut stale = ack_matching(&receipt, 7997, PersistMedium::RocksDb);
    stale.manifest_hash = "somebody-else".into();
    assert!(!store.record_publication_ack(ProjectionScope::Current, root, stale));
    assert!(
        store
            .receipt(ProjectionScope::Current, root)
            .is_some_and(|receipt| receipt.room.is_some())
    );
    assert!(store.record_publication_ack(
        ProjectionScope::Current,
        root,
        ack_matching(&receipt, 7997, PersistMedium::RocksDb),
    ));
    let acked = store.receipt(ProjectionScope::Current, root).expect("receipt stays");
    assert!(acked.room.is_none(), "ACK 之后回执上的边没有读者");
    assert_eq!(acked.manifest_hash, receipt.manifest_hash);
    assert_eq!(acked.geometry_count, receipt.geometry_count);
    let dropped = store.overlay_footprint();
    assert_eq!(dropped.receipt_room_bytes, 0);
    assert!(dropped.approx_bytes < carrying.approx_bytes, "{dropped:?} vs {carrying:?}");
    assert!(!store.root_needs_persist(root), "ACK 仍与回执相符");
}

/// 内存控制计划 P4：每一格 `Historical(<key>)` 作用域的体量与 overlay 同一把尺、按键升序列出，
#[test]
fn the_historical_footprint_lists_each_snapshot_scope_with_the_overlay_ruler() {
    let store = store();
    assert!(store.historical_footprint().is_empty());
    commit_root(&store, RefNo::new(7997, 1), "current-only");
    let root = RefNo::new(7997, 10);
    store.commit(
        ProjectionScope::Historical("b@2"),
        vec![ProjectionCommit { upserts: vec![record("hb", RefNo::new(7997, 11), root, 7997)],..Default::default() }],
    );
    store.commit(
        ProjectionScope::Historical("a@1"),
        vec![ProjectionCommit {
            upserts: vec![record("ha1", RefNo::new(7997, 12), root, 7997), record("ha2", RefNo::new(7997, 13), root, 7997),],
            receipt: Some((root, limit_receipt("ha", 2))),
            ..Default::default()
        }],
    );
    let scopes = store.historical_footprint();
    assert_eq!(
        scopes
            .iter()
            .map(|scope| (
                scope.snapshot_key.as_str(),
                scope.footprint.records,
                scope.footprint.roots
            ))
            .collect::<Vec<_>>(),
        vec![("a@1", 2, 1), ("b@2", 1, 0)],
        "按键升序、Current 不在里面: {scopes:?}"
    );
    assert!(scopes[0].footprint.approx_bytes > scopes[1].footprint.approx_bytes);
    assert_eq!(store.overlay_footprint().records, 1, "overlay 那把尺只量 Current");
    store.drop_scope(ProjectionScope::Historical("a@1"));
    assert_eq!(
        store
            .historical_footprint()
            .iter()
            .map(|scope| scope.snapshot_key.clone())
            .collect::<Vec<_>>(),
        vec!["b@2".to_string()]
    );
}

#[test]
fn recommitting_a_root_moves_it_to_the_newest_end_of_the_eviction_order() {
    use crate::model::db_adapter::PersistMedium;
    let store = store();
    let first = RefNo::new(7997, 1);
    let second = RefNo::new(7997, 2);
    commit_root(&store, first, "first");
    let second_receipt = commit_root(&store, second, "second");
    assert!(store.record_publication_ack(
        ProjectionScope::Current,
        second,
        ack_matching(&second_receipt, 7997, PersistMedium::RocksDb),
    ));
    let _ = store.records_of_root(ProjectionScope::Current, first);
    let first_again = commit_root(&store, first, "first-v2");
    assert!(store.record_publication_ack(
        ProjectionScope::Current,
        first,
        ack_matching(&first_again, 7997, PersistMedium::RocksDb),
    ));
    let outcome = store.enforce_root_limit(1, false);
    assert_eq!((outcome.evicted, outcome.resident_after), (1, 1), "{outcome:?}");
    assert!(store.receipt(ProjectionScope::Current, second).is_none(), "second 的回执更旧，先出");
    assert!(store.receipt(ProjectionScope::Current, first).is_some());
}

/// （带了也不是全集）不动已有条目；删根、忘根、整库清空把条目一起摘，之后又回到「没条目」——落库对它不动 `pe_ptset` 行。
#[test]
fn point_sets_follow_whole_root_commits_and_leave_with_the_root() {
    use crate::model::ptset_rows::{ProjectedPoint, ProjectedPointSet};
    let store = store();
    let root = RefNo::new(7997, 100);
    let member = RefNo::new(7997, 101);
    let set = |number: u32| ProjectedPointSet {
        root,
        refno: member,
        noun: "ELBO".into(),
        points: vec![ProjectedPoint {
            number,
            noun: "PTAX".into(),
            pt: [0.0, 0.0, f64::from(number)],
            dir: [0.0, 0.0, 1.0],
            bore: Some(100.0),
        }],
        unresolved: Vec::new(),
        reason: None,
    };
    let whole_root =
        |hash: &str, point_sets: Option<Vec<ProjectedPointSet>>| ProjectionCommit {
            upserts: vec![record("m1", member, root, 7997)],
            receipt: Some((root, receipt_for(1, hash))),
            point_sets,
            ..Default::default()
        };
    assert!(store.point_sets_of_root(ProjectionScope::Current, root).is_none(), "没提交过的根没有条目");
    store.commit(ProjectionScope::Current, vec![whole_root("v1", Some(vec![set(1)]))]);
    assert_eq!(store.point_sets_of_root(ProjectionScope::Current, root), Some(vec![set(1)]));
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { receipt: Some((root, receipt_for(1, "v1-restamp"))),..Default::default() }],
    );
    assert_eq!(store.point_sets_of_root(ProjectionScope::Current, root), Some(vec![set(1)]));
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![record("m2", RefNo::new(7997, 102), root, 7997)],
            receipt: Some((root, receipt_for(0, "placeholder"))),
            point_sets: Some(vec![set(2)]),
            scope: CommitScope::Partial,
            ..Default::default()
        }],
    );
    assert_eq!(store.point_sets_of_root(ProjectionScope::Current, root), Some(vec![set(1)]));
    store.commit(ProjectionScope::Current, vec![whole_root("v2", Some(Vec::new()))]);
    assert_eq!(store.point_sets_of_root(ProjectionScope::Current, root), Some(Vec::new()));
    store.commit(ProjectionScope::Current, vec![whole_root("v3", Some(vec![set(3)]))]);
    assert_eq!(store.point_sets_of_root(ProjectionScope::Current, root), Some(vec![set(3)]));
    store.forget_retired_root(ProjectionScope::Current, root);
    assert!(store.point_sets_of_root(ProjectionScope::Current, root).is_none());
    store.commit(ProjectionScope::Current, vec![whole_root("v4", Some(vec![set(4)]))]);
    assert_eq!(store.point_sets_of_root(ProjectionScope::Current, root), Some(vec![set(4)]));
    store.retire_deleted_root(ProjectionScope::Current, root);
    assert!(store.point_sets_of_root(ProjectionScope::Current, root).is_none());
    store.commit(ProjectionScope::Current, vec![whole_root("v5", Some(vec![set(5)]))]);
    store.clear_dbnum(&RemovalAuthority::for_tests(), 7997);
    assert!(store.point_sets_of_root(ProjectionScope::Current, root).is_none());
}

/// 凭证只许删除入口发：`issue` 的调用在整个 `src/` 里只出现在 `runtime_exec/projection_removal.rs`。
/// 凭证类型为了分层住在存储这边，编译器不再拦得住别处造它，这条守卫接手。
#[test]
fn only_the_removal_entry_issues_the_authority() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    // 认方法名本身，不认类型名：给类型起个别名再调、或者把函数当值传，也都得写出这个名字。全仓只有凭证有叫这个名字的方法。
    let needle = concat!("::", "issue");
    let mut callers = Vec::new();
    for entry in walkdir::WalkDir::new(&src).into_iter().filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let text = std::fs::read_to_string(path).expect("read source");
        let named = text.lines().any(|line| {
            let code = line.trim_start();
            !code.starts_with("//")
                && code.match_indices(needle).any(|(at, _)| {
                    !code[at + needle.len()..].starts_with(|next: char| next.is_alphanumeric() || next == '_')
                })
        });
        if named {
            callers.push(path.strip_prefix(&src).expect("under src").to_string_lossy().replace('\\', "/"));
        }
    }
    callers.sort();
    assert_eq!(callers, ["runtime_exec/projection_removal.rs"]);
}

#[test]
fn lock_lanes_follow_projection_scope_and_release_current_writer_count() {
    assert_eq!(
        super::ProjectionScope::Current.lock_lane(),
        super::LockLane::Current
    );
    assert_eq!(
        super::ProjectionScope::Historical("1/2@3").lock_lane(),
        super::LockLane::Historical
    );

    let store = super::ModelMemoryStore::default();
    let writers = &super::CURRENT_WRITERS;
    let before = writers.load(std::sync::atomic::Ordering::Relaxed);
    writers.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    drop(super::ScopesWriteGuard {
        guard: store.scopes.write().unwrap(),
        counted_current: true,
    });
    assert_eq!(writers.load(std::sync::atomic::Ordering::Relaxed), before);
}
