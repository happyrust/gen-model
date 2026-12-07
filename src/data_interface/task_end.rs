use surrealdb::{Surreal, engine::any::Any};

use super::dbnum_state;
pub use aios_increment::task_end::{
    RoomGenerationStamp, TaskDataOutcome, TaskEnd, TaskEndReceipt, TaskModelOutcome,
};

fn active_source_token(end: &TaskEnd) -> Option<String> {
    if end.data.is_none() {
        return None;
    }
    crate::data_interface::batch_worker::active_frozen_source()
        .ok()
        .flatten()
        .filter(|source| {
            source.dbnum() as u32 == end.dbnum && source.target_sesno() as i32 == end.target_sesno
        })
        .and_then(|source| source.commit_token_json().ok())
}

pub(crate) fn render_task_end_tail(end: &TaskEnd) -> String {
    let token = active_source_token(end);
    aios_increment::task_end::render_task_end_tail(
        end,
        crate::fast_model::generator_identity::generator_fingerprint(),
        token.as_deref(),
    )
}

pub(crate) async fn commit_task_end_on(
    db: &Surreal<Any>,
    end: &TaskEnd,
) -> anyhow::Result<TaskEndReceipt> {
    let token = active_source_token(end);
    let receipt = aios_increment::task_end::commit_task_end_on(
        db,
        end,
        crate::fast_model::generator_identity::generator_fingerprint(),
        super::tx_limits::data_tx_limits().max_bytes,
        token.as_deref(),
    )
    .await?;

    dbnum_state::invalidate_mirrored_on(db, end.dbnum);

    if receipt.should_stamp_room_generation() {
        match end.model.as_ref().map(|model| &model.room_generation) {
            Some(RoomGenerationStamp::Aligned(generation)) => {
                crate::fast_model::model_memory_store::ModelMemoryStore::global()
                    .note_room_generation_stamped(end.dbnum, Some(generation));
            }
            Some(RoomGenerationStamp::Cleared) => {
                crate::fast_model::model_memory_store::ModelMemoryStore::global()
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
        let fingerprint = crate::fast_model::generator_identity::generator_fingerprint();
        assert!(
            sql.contains(&format!("model_generator = '{fingerprint}'")),
            "{sql}"
        );
    }
}
