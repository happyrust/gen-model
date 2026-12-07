pub const STATE_TABLE: &str = "tree_idx_state";
pub const LAYOUT: u32 = 2;
pub const MARKER_BASE: &str = "tree_idx_sesno";
pub const MARKER_BASE_ROWS: &str = "tree_idx_rows";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IngestIndex {
    pub rows: u64,
    pub elements: usize,
    pub dangling: usize,
}

pub fn render_retire_state(dbnum: u32) -> String {
    format!("DELETE {STATE_TABLE}:{dbnum};")
}

pub fn render_base_for_marker(dbnum: u32) -> String {
    format!(
        "{MARKER_BASE} = (SELECT VALUE sesno FROM ONLY {STATE_TABLE}:{dbnum} \
         WHERE layout = {LAYOUT} AND dangling = 0), \
         {MARKER_BASE_ROWS} = (SELECT VALUE rows FROM ONLY {STATE_TABLE}:{dbnum} \
         WHERE layout = {LAYOUT} AND dangling = 0)"
    )
}

pub fn render_no_base_for_marker() -> String {
    format!("{MARKER_BASE} = NONE, {MARKER_BASE_ROWS} = NONE")
}

pub fn render_restore_state(dbnum: u32, rows: u64) -> String {
    format!(
        "UPSERT {STATE_TABLE}:{dbnum} SET dbnum = {dbnum}, \
         sesno = dbnum_watermark:{dbnum}.applied_sesno, rows = {rows}, layout = {LAYOUT}, \
         dangling = 0, built_at = time::now();"
    )
}

pub fn render_ingest_state(dbnum: u32, index: &IngestIndex) -> String {
    format!(
        "UPSERT {STATE_TABLE}:{dbnum} SET dbnum = {dbnum}, \
         sesno = dbnum_watermark:{dbnum}.applied_sesno, rows = {}, layout = {LAYOUT}, \
         dangling = {}, built_at = time::now();",
        index.rows, index.dangling
    )
}
