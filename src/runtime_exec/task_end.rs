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
                all_roots_ok: true,
                dead_roots: 0,
                catalogue_sessions: None,
                room_generation: RoomGenerationStamp::Untouched,
            }),
            model_base_sesno: None,
        };
        let sql = render_task_end_tail(&end);
        let fingerprint = crate::model::generator_identity::generator_fingerprint();
        assert!(
            sql.contains(&format!("model_generator = '{fingerprint}'")),
            "{sql}"
        );
    }
}
