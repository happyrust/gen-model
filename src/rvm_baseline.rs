pub use aios_rvm_check::baseline::{
    CompareOptions, CompareSummary, ExportScope, ImportOptions, RvmGeometry, RvmMember,
    RvmSnapshot, SnapshotMeta, att, default_report_path, default_snapshot_path, identity, import,
    import_and_save, import_rvm, mesh_compare, resolve, snapshot,
};

pub mod compare {
    pub use aios_rvm_check::baseline::compare::*;

    pub async fn compare(
        options: &super::CompareOptions,
    ) -> anyhow::Result<super::CompareSummary> {
        crate::rvm_check::ensure_host_registered();
        aios_rvm_check::baseline::compare::compare(options).await
    }
}
