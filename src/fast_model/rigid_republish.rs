//! 刚体前移（ADR-066）的记录半边：投影记录按最近的锚点祖先左乘 `Δ`，再把 `source_sesno` 推到目标会话。
//!
//! 分桶判据、锚点与线格式在 [`crate::model_domain::rigid_motion`]，那一层不认识投影记录；
//! 这里碰 [`ProjectedGeometry`]，所以住在生成层。两个函数仍是纯函数，一个 I/O 都没有。

use glam::DMat4;

use crate::model_domain::generation_root::refno_to_e3d;
use crate::model_domain::rigid_motion::{TransformAnchor, pure_translation, translate_bounds};

use crate::fast_model::model_memory_store::{ProjectedGeometry, packed_refno};

/// 记录该乘哪个 `Δ`：`ancestors` 是「自身 → 顶层」序，第一个命中锚点集的就是最近的锚点祖先
pub fn nearest_anchor<'a>(record: &ProjectedGeometry, anchors: &'a [TransformAnchor]) -> Option<&'a TransformAnchor> {
    record.ancestors.iter().find_map(|packed| {
        anchors
            .iter()
            .find(|anchor| packed_refno(refno_to_e3d(anchor.refno)) == *packed)
    })
}

/// 把一根的记录按锚点前移到 `target_sesno`（ADR-066 D3 / D4 的记录半边）。
/// - `record_id` / `geometry_id` / `mesh_id` / `shape` / `tube` / `ancestors` 一个字不动。
pub fn republish_records(
    records: Vec<ProjectedGeometry>,
    anchors: &[TransformAnchor],
    planned_base_sesno: u32,
    target_sesno: u32,
    mut bounds: impl FnMut(&ProjectedGeometry, DMat4) -> anyhow::Result<[[f32; 3]; 2]>,
) -> anyhow::Result<Vec<ProjectedGeometry>> {
    records
        .into_iter()
        .map(|mut record| {
            if record.source_sesno == target_sesno {
                // 已由别的根前移 / 重算到 T（嵌套根共有记录、窗口重放）：不再乘 Δ。
                return Ok(record);
            }
            anyhow::ensure!(
                record.source_sesno <= planned_base_sesno,
                "record {} sits at sesno {} — newer than the planned baseline {planned_base_sesno} \
                 yet not at the target {target_sesno}; Δ does not apply to it",
                record.record_id,
                record.source_sesno
            );
            if let Some(anchor) = nearest_anchor(&record, anchors) {
                let world = anchor.delta * record.world_transform;
                record.world_bounds = match pure_translation(&anchor.delta) {
                    Some(t) => translate_bounds(record.world_bounds, t),
                    None => bounds(&record, world)?,
                };
                record.world_transform = world;
            }
            record.source_sesno = target_sesno;
            Ok(record)
        })
        .collect()
}
