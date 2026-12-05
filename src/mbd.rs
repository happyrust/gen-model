use std::sync::Once;

pub use aios_mbd::{
    BranchQueryError, CivilFaceError, CivilMode, CivilQueryError, Classified, DoorRule,
    EmptyBranch, EmptyVerdict, EquipmentQueryError, MbdTypeRules, ObjectQueryError,
    SOURCE_TO_DESIGN_MM_TO_M, SubjectKind, branch_query, branch_query_for_layout,
    branch_query_for_rule_check, branch_query_with_diameters, civil_candidate, civil_faces,
    civil_query, config, empty_view_verdict, equipment_query, equipment_view, host,
    locate_candidates, support_geometry, support_parts, support_query, wire_refno,
};

pub fn ensure_host_configs() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        aios_mbd::config::install_config_providers(
            crate::options::mbd_type_rules,
            crate::options::mbd_civil,
        );
    });
}

pub mod object {
    pub use aios_mbd::object::*;

    pub fn classify(
        set: &std::sync::Arc<e3d_io::db_element::DbSet>,
        refno: e3d_io::refno::RefNo,
    ) -> Result<aios_mbd::Classified, aios_mbd::ObjectQueryError> {
        super::ensure_host_configs();
        aios_mbd::object::classify(set, refno)
    }

    pub fn layout_classified(
        set: &std::sync::Arc<e3d_io::db_element::DbSet>,
        classified: &aios_mbd::Classified,
        input_refno: &str,
    ) -> Result<plant_mbd::MbdV2PipeData, aios_mbd::ObjectQueryError> {
        super::ensure_host_configs();
        aios_mbd::object::layout_classified(set, classified, input_refno)
    }

    pub fn layout_object_refno(
        set: &std::sync::Arc<e3d_io::db_element::DbSet>,
        refno: e3d_io::refno::RefNo,
        input_refno: &str,
    ) -> Result<plant_mbd::MbdV2PipeData, aios_mbd::ObjectQueryError> {
        super::ensure_host_configs();
        aios_mbd::object::layout_object_refno(set, refno, input_refno)
    }
}

pub fn classify(
    set: &std::sync::Arc<e3d_io::db_element::DbSet>,
    refno: e3d_io::refno::RefNo,
) -> Result<Classified, ObjectQueryError> {
    object::classify(set, refno)
}

pub fn layout_classified(
    set: &std::sync::Arc<e3d_io::db_element::DbSet>,
    classified: &Classified,
    input_refno: &str,
) -> Result<plant_mbd::MbdV2PipeData, ObjectQueryError> {
    object::layout_classified(set, classified, input_refno)
}

pub fn layout_object_refno(
    set: &std::sync::Arc<e3d_io::db_element::DbSet>,
    refno: e3d_io::refno::RefNo,
    input_refno: &str,
) -> Result<plant_mbd::MbdV2PipeData, ObjectQueryError> {
    object::layout_object_refno(set, refno, input_refno)
}

pub fn layout_pipe(
    set: &std::sync::Arc<e3d_io::db_element::DbSet>,
    refno: e3d_io::refno::RefNo,
    input_refno: &str,
) -> Result<plant_mbd::MbdV2PipeData, BranchQueryError> {
    ensure_host_configs();
    aios_mbd::layout_pipe(set, refno, input_refno)
}

pub fn query_civil(
    set: &std::sync::Arc<e3d_io::db_element::DbSet>,
    refno: e3d_io::refno::RefNo,
) -> Result<plant_mbd::CivilQueryResult, CivilQueryError> {
    ensure_host_configs();
    aios_mbd::query_civil(set, refno)
}

pub fn query_civil_with(
    set: &std::sync::Arc<e3d_io::db_element::DbSet>,
    refno: e3d_io::refno::RefNo,
    mode: CivilMode,
    door_rule: &DoorRule,
) -> Result<plant_mbd::CivilQueryResult, CivilQueryError> {
    ensure_host_configs();
    aios_mbd::query_civil_with(set, refno, mode, door_rule)
}

pub fn query_equipment(
    set: &std::sync::Arc<e3d_io::db_element::DbSet>,
    refno: e3d_io::refno::RefNo,
) -> Result<plant_mbd::EquipmentQueryResult, EquipmentQueryError> {
    ensure_host_configs();
    aios_mbd::query_equipment(set, refno)
}
