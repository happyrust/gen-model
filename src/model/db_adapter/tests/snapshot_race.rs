use super::*;
use crate::spatial::{aabb_tree as tree, state};
use std::sync::Arc;
use tokio::sync::Notify;

#[test]
fn snapshot_cannot_certify_unconverged_geometry() {
    const CHILD: &str = "GEN_MODEL_TEST_SNAPSHOT_CHILD";
    if let Ok(mode) = std::env::var(CHILD) {
        assert!(std::path::Path::new(".spatial-fixture").is_file());
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(30), exercise(&mode))
                    .await
                    .unwrap();
            });
        return;
    }
    let mut failed = Vec::new();
    for mode in [
        "root-idle",
        "batch-force",
        "batch-idle",
        "root-force",
        "init-force",
        "init-idle",
        "queued",
        "dirty",
        "cancel",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut opt = aios_core::options::DbOption::default();
        opt.project_path = dir.path().join("projects").to_string_lossy().into_owned();
        opt.project_name = "Fixture".into();
        opt.project_code = "Fixture".into();
        std::fs::create_dir_all(&opt.project_path).unwrap();
        std::fs::write(
            dir.path().join("DbOption.toml"),
            toml::to_string(&opt).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.path().join(".spatial-fixture"), mode).unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!(
                    "{}::snapshot_cannot_certify_unconverged_geometry",
                    module_path!().split_once("::").unwrap().1
                ),
                "--nocapture",
            ])
            .env("DB_OPTION_FILE", dir.path().join("DbOption.toml"))
            .env("HOME", dir.path())
            .env("USERPROFILE", dir.path())
            .env("PLANT_ASSET_ROOT", dir.path())
            .env(CHILD, mode)
            .env_remove("AIOS_FAILPOINT")
            .env_remove("AIOS_FORCE_SPATIAL_REBUILD")
            .current_dir(dir.path())
            .output()
            .unwrap();
        if !child.status.success() || !String::from_utf8_lossy(&child.stdout).contains("1 passed") {
            eprintln!(
                "{mode} {} {}",
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
            failed.push(mode);
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}

async fn exercise(mode: &str) {
    let db = &*aios_core::SUL_DB;
    db.connect("mem://").await.unwrap();
    db.use_ns("race").use_db("geometry").await.unwrap();
    seed_pe(db).await;
    db.query("UPDATE pe:⟨24383_73948⟩ SET noun = 'EQUI';")
        .await
        .unwrap()
        .check()
        .unwrap();
    let root = RefNo::new(24383, 1);
    let store = ModelMemoryStore::default();
    let target = PersistTarget::converging_for_test(db, PersistMedium::Mem);
    state::set_ready_by_entries(0);
    let initialization = mode.starts_with("init");
    if initialization {
        tree::persist_aabb_tree().await.unwrap();
    }
    for x in [0.0, 20.0] {
        if initialization {
            break;
        }
        let mut record = baked_record();
        record.world_bounds[0][0] += x;
        record.world_bounds[1][0] += x;
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![record],
                receipt: Some(test_receipt(root, 1)),
                ..Default::default()
            }],
        );
        if x == 0.0 {
            persist_root_on(target, &store, root).await.unwrap();
            tree::persist_aabb_tree().await.unwrap();
            assert!(tree::snapshot_matches_pointers().await);
        }
    }
    if mode == "dirty" {
        tree::MARK_DURING_SAVE
            .scope((), tree::persist_aabb_tree())
            .await
            .unwrap();
        assert!(tree::persist_aabb_tree_if_dirty().await.unwrap());
        assert!(!tree::persist_aabb_tree_if_dirty().await.unwrap());
        tree::mark_aabb_tree_dirty();
        assert!(
            tree::MARK_DURING_SAVE
                .scope((), tree::persist_aabb_tree_if_dirty())
                .await
                .unwrap()
        );
        assert!(tree::persist_aabb_tree_if_dirty().await.unwrap());
        return;
    }
    if mode == "queued" {
        use crate::store_ops::persist_writer::{LaneSender, WriteJob};
        let (sender, rx) = LaneSender::channel(1);
        let publication = Arc::new(state::ModelPublication::begin().await);
        let sender = sender.with_lifetime(publication.clone());
        sender
            .send_async(WriteJob::new("RETURN 1;", "fixture"))
            .await
            .unwrap();
        drop(sender);
        drop(publication);
        let queued = rx.recv_async().await.unwrap();
        assert!(state::try_lock_snapshot().is_none());
        drop(queued);
        assert!(state::try_lock_snapshot().is_some());
        assert!(state::pointer_scan_required());
        assert!(tree::persist_aabb_tree_if_dirty().await.unwrap());
        assert!(tree::snapshot_matches_pointers().await);
        return;
    }
    tree::mark_aabb_tree_dirty();
    let arrived = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let writer = tree::BEFORE_TREE_SYNC.scope((arrived.clone(), resume.clone()), async {
        if initialization {
            use crate::model::initial_persist::{default_transaction_cap, render_slice};
            let guard = state::ModelPublication::begin().await;
            let commit = ProjectionCommit {
                upserts: vec![baked_record()],
                receipt: Some(test_receipt(root, 1)),
                ..Default::default()
            };
            let slice = render_slice(
                root.dbno(),
                &[(root, commit)],
                None,
                default_transaction_cap(),
            );
            assert!(slice.dead_letters.is_empty());
            let tx = slice.transactions.into_iter().next().unwrap();
            db.query(tx.sql).await.unwrap().check().unwrap();
            tree::converge_tree_after_persist(&tx.refreshed, tx.tree_boxes, &[]).await;
            guard.converged();
        } else if mode.starts_with("root") {
            persist_root_on(target, &store, root).await.unwrap();
        } else {
            let out = persist_roots_batched_unacked(target, &store, root.dbno(), &[root], None)
                .await
                .unwrap();
            assert!(out.failed.is_empty());
        }
    });
    if mode == "cancel" {
        tokio::select! {
            _ = writer => panic!("写入未等暂停点"),
            _ = arrived.notified() => (),
        }
        assert!(state::pointer_scan_required());
        tree::persist_aabb_tree().await.unwrap();
        assert!(!state::pointer_scan_required());
        assert!(tree::snapshot_matches_pointers().await);
        return;
    }
    let reader = async {
        arrived.notified().await;
        let save = async {
            if mode.ends_with("idle") {
                tree::persist_aabb_tree_if_dirty().await.unwrap();
            } else {
                tree::persist_aabb_tree().await.unwrap();
            }
        };
        tokio::pin!(save);
        let done = tokio::time::timeout(std::time::Duration::from_millis(180), &mut save)
            .await
            .is_ok();
        assert_eq!(done, mode.ends_with("idle"));
        assert!(!tree::snapshot_matches_pointers().await);
        resume.notify_one();
        if !done {
            save.await;
        }
    };
    tokio::join!(writer, reader);
    tree::persist_aabb_tree_if_dirty().await.unwrap();
    assert!(tree::snapshot_matches_pointers().await);
}
