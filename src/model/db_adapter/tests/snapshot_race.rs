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
    for mode in ["root-idle", "batch-force", "batch-idle", "root-force"] {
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
    for x in [0.0, 20.0] {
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
    tree::mark_aabb_tree_dirty();
    let arrived = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let writer = tree::BEFORE_TREE_SYNC.scope((arrived.clone(), resume.clone()), async {
        if mode.starts_with("root") {
            persist_root_on(target, &store, root).await.unwrap();
        } else {
            let out = persist_roots_batched_unacked(target, &store, root.dbno(), &[root], None)
                .await
                .unwrap();
            assert!(out.failed.is_empty());
        }
    });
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
