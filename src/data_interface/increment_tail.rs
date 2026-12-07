use aios_core::SUL_DB;
use surrealdb::{Surreal, engine::any::Any};

use crate::data_interface::model_update_plan::ModelUpdatePlan;
pub use aios_increment::increment_tail::{
    FINALIZE_WINDOW_TX_CHUNK, FinalizeRender, render_confirmed_empty_baseline,
    render_model_root_observation,
};

pub(crate) fn active_source_token(dbnum: u32, end_sesno: i32) -> Option<String> {
    crate::data_interface::batch_worker::active_frozen_source()
        .ok()
        .flatten()
        .filter(|source| {
            source.dbnum() as u32 == dbnum && source.target_sesno() as i32 == end_sesno
        })
        .and_then(|source| source.commit_token_json().ok())
}

pub(crate) fn render_watermark_advance(
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
) -> String {
    let token = active_source_token(dbnum, end_sesno);
    aios_increment::increment_tail::render_watermark_advance(
        dbnum,
        end_sesno,
        end_sesno_time,
        token.as_deref(),
    )
}

pub(crate) fn render_finalize_tail(
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
    plan: &ModelUpdatePlan,
    window_statements: &[String],
) -> FinalizeRender {
    render_finalize_tail_with_index(
        dbnum,
        end_sesno,
        end_sesno_time,
        plan,
        window_statements,
        None,
    )
}

pub(crate) fn render_finalize_tail_with_index(
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
    plan: &ModelUpdatePlan,
    window_statements: &[String],
    tree_index_rows: Option<u64>,
) -> FinalizeRender {
    let token = active_source_token(dbnum, end_sesno);
    aios_increment::increment_tail::render_finalize_tail_with_index(
        dbnum,
        end_sesno,
        end_sesno_time,
        plan.lazy_roots,
        window_statements,
        tree_index_rows,
        token.as_deref(),
    )
}

pub(crate) fn render_baseline_finalize(
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
    confirmed_empty: bool,
) -> FinalizeRender {
    let token = active_source_token(dbnum, end_sesno);
    aios_increment::increment_tail::render_baseline_finalize(
        dbnum,
        end_sesno,
        end_sesno_time,
        confirmed_empty,
        token.as_deref(),
    )
}

pub async fn finalize_attempt(
    db: &Surreal<Any>,
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
    plan: &ModelUpdatePlan,
    window_statements: &[String],
    tree_index_rows: Option<u64>,
) -> anyhow::Result<()> {
    let token = active_source_token(dbnum, end_sesno);
    aios_increment::increment_tail::finalize_attempt_on(
        db,
        dbnum,
        end_sesno,
        end_sesno_time,
        plan.lazy_roots,
        window_statements,
        tree_index_rows,
        token.as_deref(),
    )
    .await?;
    crate::data_interface::dbnum_state::invalidate_mirrored_on(db, dbnum);
    Ok(())
}

pub async fn finalize_baseline(
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
    confirmed_empty: bool,
) -> anyhow::Result<()> {
    finalize_baseline_on(&SUL_DB, dbnum, end_sesno, end_sesno_time, confirmed_empty).await
}

pub(crate) async fn finalize_baseline_on(
    db: &Surreal<Any>,
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
    confirmed_empty: bool,
) -> anyhow::Result<()> {
    let token = active_source_token(dbnum, end_sesno);
    aios_increment::increment_tail::finalize_baseline_on(
        db,
        dbnum,
        end_sesno,
        end_sesno_time,
        confirmed_empty,
        token.as_deref(),
    )
    .await
}
