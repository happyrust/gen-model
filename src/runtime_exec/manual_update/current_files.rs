//! 只读核验一页人工更新候选。每条语句独立检查同一个库的水位和数据支撑。
//! 未命中的库仍走完整的身份裁决、观察写入和重建路径。

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write;

use indexmap::IndexMap;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use super::{FileCandidate, dbnum_state, has_data_backing, subset_selects};
use dbnum_state::WATERMARK_TABLE;

/// 限制一次请求的 SQL 大小和从读取到消费的间隔。
pub(super) const PAGE: usize = 32;

pub(super) async fn verified_on(
    db: &Surreal<Any>,
    candidates: &IndexMap<u32, Vec<FileCandidate>>,
    dbnums: &[u32],
    selection: Option<&BTreeSet<u32>>,
) -> HashSet<u32> {
    let files: Vec<_> = dbnums
        .iter()
        .take(PAGE)
        .filter_map(|&dbnum| {
            let [file] = candidates.get(&dbnum)?.as_slice() else {
                return None;
            };
            (file.db_num == dbnum
                && file.file_latest_sesno > 0
                && file.file_size > 0
                && subset_selects(selection, &file.db_type, dbnum))
            .then_some((file, file.file_modified_at.as_deref()?))
        })
        .collect();
    if files.is_empty() {
        return HashSet::new();
    }

    // 不缓存数据存在性。库可能被清空，只有与当前应用水位匹配的空基线凭据能替代 pe。
    let mut sql = String::new();
    for &(file, mtime) in &files {
        let dbnum = file.db_num;
        let sesno = file.file_latest_sesno;
        let modified = dbnum_state::escape_surql_str(mtime);
        write!(
            sql,
            "SELECT dbnum, owner_project, db_type, file_name, file_path, \
             confirmed_empty_baseline_sesno, \
             array::len((SELECT VALUE dbnum FROM pe WHERE dbnum = {dbnum} LIMIT 1)) > 0 AS has_pe \
             FROM {WATERMARK_TABLE}:{dbnum} \
             WHERE dbnum = {dbnum} AND applied_sesno = {sesno} AND file_latest_sesno = {sesno} \
             AND file_size = {} AND file_modified_at = type::datetime('{modified}');",
            file.file_size,
        )
        .unwrap();
    }
    let mut response = match db.query(sql).await {
        Ok(response) if response.num_statements() == files.len() => response,
        _ => return HashSet::new(),
    };
    let mut current = HashSet::new();
    #[derive(serde::Deserialize)]
    struct VerifiedRow {
        dbnum: u32,
        owner_project: String,
        db_type: String,
        file_name: String,
        file_path: String,
        confirmed_empty_baseline_sesno: Option<i32>,
        has_pe: bool,
    }
    for (i, (file, _)) in files.into_iter().enumerate() {
        // 逐条解码，缺字段、语句报错、同名异库、身份迁移都不能跳过原裁决。
        let Ok(Some(row)) = response.take::<Option<VerifiedRow>>(i) else {
            continue;
        };
        if row.dbnum == file.db_num
            && row.owner_project == file.project
            && row.db_type == file.db_type
            && row.file_name == file.file_name
            && row.file_path
                == dbnum_state::normalize_stored_file_path(&file.path.to_string_lossy())
            && has_data_backing(
                file.file_latest_sesno,
                row.has_pe,
                row.confirmed_empty_baseline_sesno,
            )
        {
            current.insert(file.db_num);
        }
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store_ops::dbnum_state::{FileObservation, ScanVerdict, record_observation_on};

    fn file(dbnum: u32) -> FileCandidate {
        FileCandidate {
            db_num: dbnum,
            project: "AMS".into(),
            db_type: "DESI".into(),
            file_name: format!("ams{dbnum}"),
            path: format!("ams000/ams{dbnum}").into(),
            file_size: 8192,
            file_latest_sesno: 23,
            file_modified_at: Some("2026-01-01T01:00:00.1234567+00:00".into()),
            frozen: None,
            extract_parent: None,
        }
    }

    async fn seed(db: &Surreal<Any>, f: &FileCandidate) {
        let obs = FileObservation {
            dbnum: f.db_num,
            project: f.project.clone(),
            db_type: f.db_type.clone(),
            file_name: f.file_name.clone(),
            file_path: f.path.display().to_string(),
            file_size: f.file_size,
            file_latest_sesno: f.file_latest_sesno,
            file_modified_at: f.file_modified_at.clone(),
        };
        record_observation_on(
            db,
            &obs,
            &ScanVerdict {
                prior: None,
                anomaly: None,
            },
        )
        .await
        .unwrap();
        let n = f.db_num;
        db.query(format!(
            "UPDATE dbnum_watermark:{n} SET applied_sesno=23; CREATE pe:{n} SET dbnum={n};"
        ))
        .await
        .unwrap()
        .check()
        .unwrap();
    }

    #[tokio::test]
    async fn only_current_and_backed_files_can_skip_observation() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("manual_update").use_db("current").await.unwrap();
        let mut files = IndexMap::new();
        for n in 1..=6 {
            let f = file(n);
            seed(&db, &f).await;
            files.insert(n, vec![f]);
        }
        db.query(
            "DELETE pe:2; DELETE pe:3; DELETE pe:4;
        UPDATE dbnum_watermark:3 SET confirmed_empty_baseline_sesno=23;
        UPDATE dbnum_watermark:4 SET confirmed_empty_baseline_sesno=22;
        UPDATE dbnum_watermark:5 SET applied_sesno=22;
        UPDATE dbnum_watermark:6 SET owner_project='OTHER';",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        let page = [1, 2, 3, 4, 5, 6];
        assert_eq!(
            verified_on(&db, &files, &page, None).await,
            HashSet::from([1, 3])
        );
        assert_eq!(
            verified_on(&db, &files, &page, Some(&BTreeSet::from([3]))).await,
            HashSet::from([3])
        );
        let prior = dbnum_state::read_on(&db, 1).await.unwrap().unwrap();
        assert_eq!(prior.state_revision, 1);
        db.query("DELETE pe:1;").await.unwrap().check().unwrap();
        assert!(!verified_on(&db, &files, &page, None).await.contains(&1));
    }

    #[tokio::test]
    async fn duplicate_moved_touched_and_changed_files_require_normal_classification() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("manual_update").use_db("identity").await.unwrap();
        let f = file(7);
        seed(&db, &f).await;
        let mut files = IndexMap::from([(7, vec![f.clone()])]);
        assert!(verified_on(&db, &files, &[7], None).await.contains(&7));
        files.get_mut(&7).unwrap().push(f.clone());
        assert!(verified_on(&db, &files, &[7], None).await.is_empty());
        for mutate in [
            |f: &mut FileCandidate| f.db_type = "SYST".into(),
            |f: &mut FileCandidate| f.project = "ZDJ".into(),
            |f: &mut FileCandidate| f.path = "moved/ams7".into(),
            |f: &mut FileCandidate| f.file_name = "ams8".into(),
            |f: &mut FileCandidate| f.file_latest_sesno -= 1,
            |f: &mut FileCandidate| f.file_latest_sesno += 1,
            |f: &mut FileCandidate| f.file_size += 1,
            |f: &mut FileCandidate| f.file_modified_at = None,
            |f: &mut FileCandidate| {
                f.file_modified_at = Some("2026-01-01T01:00:00.1234568+00:00".into())
            },
        ] {
            let mut changed = f.clone();
            mutate(&mut changed);
            files.insert(7, vec![changed]);
            assert!(verified_on(&db, &files, &[7], None).await.is_empty());
        }
    }

    #[tokio::test]
    async fn a_bad_stamp_does_not_shift_later_results_or_exceed_the_page() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("manual_update").use_db("page").await.unwrap();
        let mut files = IndexMap::new();
        let ids: Vec<_> = (1..=PAGE as u32 + 2).collect();
        for &n in &ids {
            let mut f = file(n);
            seed(&db, &f).await;
            if n == 2 {
                f.file_modified_at = Some("invalid".into());
            }
            files.insert(n, vec![f]);
        }
        let first = verified_on(&db, &files, &ids, None).await;
        assert_eq!(
            first,
            ids[..PAGE]
                .iter()
                .copied()
                .filter(|n| *n != 2)
                .collect::<HashSet<_>>()
        );
        let last = verified_on(&db, &files, &ids[PAGE..], None).await;
        assert_eq!(last, ids[PAGE..].iter().copied().collect::<HashSet<_>>());
    }

    #[test]
    fn current_receipts_release_only_manual_model_failures() {
        use super::super::{EnqueueSource, IncrementHost, ManualEnqueueReceipt, NodeEnqueueLedger};
        use crate::runtime_exec::increment_host::{DataPhase, ParkCause};
        let host = IncrementHost::for_tests();
        let (model, data) = (996_411, 996_412);
        host.record_batch_failure(model, 23, "model", ParkCause::ModelOnly, DataPhase::Design);
        host.record_batch_failure(data, 23, "data", ParkCause::DataBatch, DataPhase::Design);
        let mut node = NodeEnqueueLedger::new(model);
        let mut receipt = ManualEnqueueReceipt::default();
        EnqueueSource::Node(&mut node).record_current(&host, &mut receipt, model, 23);
        assert_eq!(receipt.up_to_date, 1);
        assert!(receipt.model_retry_released.is_empty());
        assert!(host.batch_failure_parked(model, 23).is_some());
        let mut receipt = ManualEnqueueReceipt::default();
        for n in [model, data] {
            EnqueueSource::Manual.record_current(&host, &mut receipt, n, 23);
        }
        assert_eq!(receipt.up_to_date, 2);
        assert_eq!(receipt.model_retry_released.len(), 1);
        assert_eq!(receipt.model_retry_released[0].dbnum, model);
        assert!(host.batch_failure_parked(model, 23).is_none());
        assert!(host.batch_failure_parked(data, 23).is_some());
        host.reset_batch_failure(data);
    }
}
