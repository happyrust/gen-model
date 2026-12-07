use aios_core::SUL_DB;
pub use aios_increment::write_state::{
    STATUS_FINISHED, STATUS_WRITING, WRITE_STATE_TABLE, WriteIntent, WriteState, clear_marker_on,
    load_all_on, load_on, mark_writing_on, recovery_batch_intent, render_clear,
    render_mark_finished, render_mark_writing, writing_states_on,
};

pub async fn mark_writing(
    dbnum: u32,
    start_sesno: i32,
    end_sesno: i32,
    intent: WriteIntent,
) -> anyhow::Result<()> {
    mark_writing_on(&SUL_DB, dbnum, start_sesno, end_sesno, intent).await
}

pub async fn load(dbnum: u32) -> anyhow::Result<Option<WriteState>> {
    load_on(&SUL_DB, dbnum).await
}

pub async fn writing_states() -> anyhow::Result<Vec<WriteState>> {
    writing_states_on(&SUL_DB).await
}

pub async fn load_all() -> anyhow::Result<Vec<WriteState>> {
    load_all_on(&SUL_DB).await
}
