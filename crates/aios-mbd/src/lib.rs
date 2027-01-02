//! MBD 管道尺寸标注的宿主侧（计划 `.planning/2026-09-06-plant-mbd-pipe-dimension`，Phase 1）。
//! 分层（plan D4）：`vendor/shared/plant-mbd`（junction → old/vendor/）是纯求解器——
//! 不读库、不 HTTP；本模块负责把一条
//! （[`branch_query`]，数据来自 e3d-model 的 `route::walk_route` + `CataloguePoints`，
//! 即 PML `isobran.getbranmems` 的 `apos/adir/lpos/ldir/pos`），再调 `layout_branch`
//! [`SOURCE_TO_DESIGN_MM_TO_M`]（列主序对角缩放）交给前端换成设计坐标米。

pub mod branch_query;
pub mod civil_faces;
pub mod civil_query;
pub mod config;
pub mod equipment_query;
pub mod host;
pub mod object;
pub mod preview;
pub mod support_geometry;
pub mod support_query;

use std::sync::Arc;

use e3d_io::db_element::DbSet;
use e3d_io::refno::RefNo;
use plant_mbd::{
    InMemoryDataSource, LayoutRequest, MbdV2PipeData, MbdV2SourceDatabase, MbdV2SourceVersion,
    layout_branch,
};

use branch_query::BranchReadVersion;
pub use branch_query::{
    BranchQueryError, EmptyBranch, EmptyVerdict, branch_query, branch_query_for_layout,
    branch_query_for_rule_check, branch_query_with_diameters, empty_view_verdict, wire_refno,
};
pub use civil_faces::{CivilFaceError, civil_candidate, locate_candidates};
pub use civil_query::{CivilMode, CivilQueryError, DoorRule, query_civil, query_civil_with};
pub use equipment_query::{EquipmentQueryError, query_equipment};
pub use object::{
    Classified, MbdTypeRules, ObjectQueryError, SubjectKind, classify, classify_with,
    equipment_view, layout_classified, layout_object_refno, support_parts,
};

/// `source_mm → design_m`：16 元素**列主序**（THREE `Matrix4.fromArray` 布局，平移在 12–14）。
/// 对角矩阵转置不变，顺序约定由前端 `fixtures/mbd-v2/source-to-design-translation.json` 钉死。
pub const SOURCE_TO_DESIGN_MM_TO_M: [f64; 16] = [
    0.001, 0.0, 0.0, 0.0, //
    0.0, 0.001, 0.0, 0.0, //
    0.0, 0.0, 0.001, 0.0, //
    0.0, 0.0, 0.0, 1.0,
];

/// 一条 BRAN 的管道尺寸标注：读库 → 成员结点视图 → 求解 → V2 契约。
pub fn layout_pipe(set: &Arc<DbSet>, refno: RefNo, input_refno: &str) -> Result<MbdV2PipeData, BranchQueryError> {
    let queried = branch_query_for_layout(set, refno)?;
    let query = queried.result;
    let branch_refno = query.branch_refno.clone();
    let source = InMemoryDataSource { branches: vec![query], };
    let request = LayoutRequest::new(input_refno, branch_refno, SOURCE_TO_DESIGN_MM_TO_M);
    let mut data = layout_branch(&source, &request)
        .map_err(|message| BranchQueryError::Solver { refno, message })?;
    data.meta.source_version = Some(pipe_source_version(queried.source_version));
    Ok(data)
}

/// 管道读取版本 → 契约的 `meta.source_version`（BRAN 所在库与读过的各库）。
pub(crate) fn pipe_source_version(version: BranchReadVersion) -> MbdV2SourceVersion {
    MbdV2SourceVersion {
        dbnum: version.dbnum,
        sesno: version.sesno,
        databases: version
            .databases
            .into_iter()
            .map(|database| MbdV2SourceDatabase {
                dbnum: database.dbnum,
                sesno: database.sesno,
                db_type: database.db_type,
            })
            .collect(),
    }
}
