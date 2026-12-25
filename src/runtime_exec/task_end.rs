use surrealdb::{Surreal, engine::any::Any};

use crate::store_ops::dbnum_state;
use aios_increment::task_end::{
    RoomGenerationStamp, TaskDataOutcome, TaskEnd, TaskEndReceipt, TaskModelOutcome,
};

fn active_source_token(end: &TaskEnd) -> Option<String> {
    if end.data.is_none() {
        return None;
    }
    crate::model_domain::increment_tail::active_source_token(end.dbnum, end.target_sesno)
}

pub(crate) fn render_task_end_tail(end: &TaskEnd) -> String {
    let token = active_source_token(end);
    aios_increment::task_end::render_task_end_tail(
        end,
        crate::model::generator_identity::generator_fingerprint(),
        token.as_deref(),
    )
}

pub(crate) async fn commit_task_end_on(
    db: &Surreal<Any>,
    end: &TaskEnd,
) -> anyhow::Result<TaskEndReceipt> {
    commit_batch_end_on(db, end, None).await
}

pub(crate) async fn commit_batch_end_on(
    db: &Surreal<Any>,
    end: &TaskEnd,
    verification: Option<&aios_increment::task_end::VerificationOutbox>,
) -> anyhow::Result<TaskEndReceipt> {
    let token = active_source_token(end);
    let generator = crate::model::generator_identity::generator_fingerprint();
    let limit = crate::options::data_tx_limits().max_bytes;
    crate::room::pending::ensure_recorded(db, end.dbnum).await?;
    let revision = super::task_context::rebuild_revision(end);
    let mut guarded;
    let end = if crate::room::pending::pending(end.dbnum) && end.model.is_some() {
        guarded = end.clone();
        if let Some(model) = &mut guarded.model {
            model.room_generation = RoomGenerationStamp::Cleared;
        }
        &guarded
    } else {
        end
    };
    let receipt = aios_increment::task_end::commit_with_effects_on(
        db, end, generator, limit, token.as_deref(), verification, revision.as_deref(),
    ).await?;

    if end.data.is_some()
        || (receipt.model_sesno.is_some() && !receipt.model_watermark_discontinuous)
    {
        dbnum_state::watermark_committed_on(db, end.dbnum);
    } else {
        dbnum_state::invalidate_mirrored_on(db, end.dbnum);
    }

    if receipt.should_stamp_room_generation() {
        match end.model.as_ref().map(|model| &model.room_generation) {
            Some(RoomGenerationStamp::Aligned(generation)) => {
                crate::model::memory_store::ModelMemoryStore::global()
                    .note_room_generation_stamped(end.dbnum, Some(generation));
            }
            Some(RoomGenerationStamp::Cleared) => {
                crate::model::memory_store::ModelMemoryStore::global()
                    .note_room_generation_stamped(end.dbnum, None);
            }
            Some(RoomGenerationStamp::Untouched) | None => {}
        }
    }
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_wires_the_real_generator_fingerprint() {
        let end = TaskEnd {
            dbnum: 8000,
            target_sesno: 26,
            data: None,
            target_time: None,
            model: Some(TaskModelOutcome {
                whole_library: true,
                catalogue_observations: Default::default(),
                all_roots_ok: true,
                dead_roots: 0,
                catalogue_sessions: None,
                room_generation: RoomGenerationStamp::Untouched,
            }),
            model_base_sesno: Some(0),
        };
        let sql = render_task_end_tail(&end);
        let fingerprint = crate::model::generator_identity::generator_fingerprint();
        assert!(
            sql.contains(&format!("model_generator = '{fingerprint}'")),
            "{sql}"
        );
    }
}

#[cfg(test)]
mod catalogue_regression {
    #[tokio::test]
    async fn new_dependency_is_a_cascade_candidate_without_a_prior_stamp() {
        use super::*;
        use crate::model::coverage::{libraries_behind_catalogue, library_catalogue_stamps_on};
        use std::collections::BTreeMap;
        let db = crate::runtime_exec::table_parity::fresh_mem_db("coverage", "observations")
            .await
            .unwrap();
        db.query("CREATE dbnum_watermark:8000 SET dbnum=8000, applied_sesno=10, model_sesno=9;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let mut job = TaskEnd {
            dbnum: 8000,
            target_sesno: 10,
            target_time: None,
            data: None,
            model_base_sesno: Some(9),
            model: Some(TaskModelOutcome {
                all_roots_ok: true,
                catalogue_observations: BTreeMap::from([(7000, 12)]),
                ..Default::default()
            }),
        };
        crate::runtime_exec::task_end::commit_task_end_on(&db, &job)
            .await
            .unwrap();
        let observed = library_catalogue_stamps_on(&db).await.unwrap();
        assert!(libraries_behind_catalogue(&observed, 7000, 13).contains(&8000));
        let model = job.model.as_mut().unwrap();
        model.catalogue_sessions = Some(BTreeMap::from([(7000, 13)]));
        model.catalogue_observations.clear();
        crate::runtime_exec::task_end::commit_task_end_on(&db, &job)
            .await
            .unwrap();
        let updated = library_catalogue_stamps_on(&db).await.unwrap();
        assert!(libraries_behind_catalogue(&updated, 7000, 13).is_empty());
    }
}
