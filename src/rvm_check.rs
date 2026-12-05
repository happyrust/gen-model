use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};

use aios_core::options::DbOption;
use aios_core::pdms_types::EleTreeNode;
use aios_core::parsed_data::geo_params_data::PdmsGeoParam;
use aios_core::shape::pdms_shape::PlantMesh;
use aios_core::{RefU64, RefnoEnum};
#[cfg(feature = "ws")]
use aios_rvm_check::host::BoxFuture;
use aios_rvm_check::{RvmCheckHost, RvmCheckSection, RvmTaskSink, RvmTreeDb, RvmTreeView};
use e3d_io::db_element::DbMetadata;
use serde_json::Value;

use crate::data_interface::direct_store::DirectSchema;
use crate::data_interface::direct_tree::DirectTreeService;
use crate::data_interface::task_registry::{TASK_KIND_RVM_CHECK, TaskRegistry, TaskState};

pub use aios_rvm_check::check::{
    BaselineProvenance, BaselineVersionCheck, BaselineVersionMismatch, ExecuteOutcome, Judgement,
    PreflightCheck, PreflightReport, ProjectDefaults, ProjectDirMismatch, ResolvedTools, RunInput,
    RunSpec, RvmCheckReport, RvmCounts, RvmMismatch, RvmTimingsMs, RvmVerdict,
    artifact_path, element, failed_report, judge_compare, judge_report, judge_report_full, redact,
    report, task_id_ok, verdict_message, verdict_message_with_root, volume,
};

struct GenModelRvmCheckHost;

impl RvmTreeView for DirectTreeService {
    fn databases(&self) -> anyhow::Result<Vec<RvmTreeDb>> {
        let metadata = self.metadata()?;
        Ok(metadata
            .databases()
            .iter()
            .map(|db| RvmTreeDb {
                dbnum: db.dbnum,
                db_type: db.db_type.clone(),
                file: db.file.clone(),
                sesno: db.sesno,
            })
            .collect())
    }

    fn world_of(&self, dbnum: u32) -> anyhow::Result<Option<RefU64>> {
        Ok(self.metadata()?.world_of(dbnum))
    }

    fn children(&self, parent: RefU64) -> anyhow::Result<Vec<EleTreeNode>> {
        DirectTreeService::children(self, parent)
    }

    fn roots(&self) -> anyhow::Result<Vec<EleTreeNode>> {
        DirectTreeService::roots(self)
    }

    fn ancestors(&self, start: RefU64) -> anyhow::Result<Vec<RefnoEnum>> {
        DirectTreeService::ancestors(self, start)
    }

    fn noun_of(&self, refno: RefU64) -> anyhow::Result<String> {
        DirectTreeService::noun_of(self, refno)
    }

    fn name_of(&self, refno: RefU64) -> Option<String> {
        DirectTreeService::name_of(self, refno)
    }

    fn dbnum_of(&self, refno: RefU64) -> Option<u32> {
        DirectTreeService::dbnum_of(self, refno)
    }

    fn source_metadata(&self, dbnum: u32) -> anyhow::Result<DbMetadata> {
        DirectTreeService::source_metadata(self, dbnum)
    }
}

impl RvmTaskSink for TaskRegistry {
    fn set_stage(&self, task_id: &str, stage: &str) {
        TaskRegistry::set_stage(self, task_id, stage);
    }

    fn set_units_done(&self, task_id: &str, done: u32) {
        TaskRegistry::set_units_done(self, task_id, done);
    }

    fn set_dbnum(&self, task_id: &str, dbnum: u32, db_type: &str) {
        TaskRegistry::set_dbnum(self, task_id, dbnum, db_type);
    }

    fn set_detail(&self, task_id: &str, detail: Value) {
        TaskRegistry::set_detail(self, task_id, detail);
    }
}

impl RvmCheckHost for GenModelRvmCheckHost {
    fn tessellate_libgm_param(&self, param: &PdmsGeoParam) -> anyhow::Result<Option<PlantMesh>> {
        #[cfg(feature = "gen_model")]
        {
            crate::fast_model::manifold_tessellate::tessellate_libgm_param(param)
        }
        #[cfg(not(feature = "gen_model"))]
        {
            let _ = param;
            anyhow::bail!("tessellate_libgm_param requires gen_model feature")
        }
    }

    fn default_e3d_version(&self) -> &'static str {
        crate::data_interface::direct_store::DEFAULT_E3D_VERSION
    }

    fn configured_e3d_version(&self) -> anyhow::Result<Option<String>> {
        crate::options::configured_e3d_version().map_err(anyhow::Error::msg)
    }

    fn rvm_check_section(&self) -> RvmCheckSection {
        crate::options::rvm_check_section()
    }

    fn configured_search_roots(&self) -> Vec<PathBuf> {
        crate::data_interface::mdb_closure::search_roots(&aios_core::get_db_option())
    }

    fn template_dir_from_env(&self) -> anyhow::Result<PathBuf> {
        DirectSchema::template_dir_from_env().map(Path::to_path_buf)
    }

    fn store_is_durable(&self) -> bool {
        crate::options::store_mode().is_durable()
    }

    fn db_option_inner(&self) -> DbOption {
        crate::options::get_db_option_ext().inner
    }

    #[cfg(feature = "ws")]
    fn attach_store_connected(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async { crate::attach_store_connected().await })
    }

    fn open_tree(&self, project: &str, mdb: &str) -> anyhow::Result<Arc<dyn RvmTreeView>> {
        let tree = DirectTreeService::open(project, mdb)?;
        Ok(Arc::new(tree))
    }

    fn normalize_path_input(&self, raw: &str) -> PathBuf {
        crate::data_interface::project_paths::normalize_path_input(raw)
    }

    fn path_key(&self, path: &Path) -> String {
        crate::data_interface::project_paths::path_key(path)
    }

    fn logical_components(&self, path: &Path) -> Vec<String> {
        crate::data_interface::project_paths::logical_components(path)
    }

    fn is_absolute_input(&self, raw: &str) -> bool {
        crate::data_interface::project_paths::is_absolute_input(raw)
    }

    fn collect_db_dirs_in(&self, project_dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
        Ok(crate::data_interface::project_paths::collect_db_dirs_in(
            project_dir,
        )?)
    }
}

pub fn ensure_host_registered() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        aios_rvm_check::register_host(Arc::new(GenModelRvmCheckHost));
    });
}

pub fn rvm_check_busy(tasks: &TaskRegistry) -> bool {
    !tasks
        .list(Some("running"), Some(TASK_KIND_RVM_CHECK), 1)
        .is_empty()
        || !tasks
            .list(Some("queued"), Some(TASK_KIND_RVM_CHECK), 1)
            .is_empty()
}

pub fn task_state_for(report: &RvmCheckReport) -> TaskState {
    match report.verdict.as_str() {
        report::VERDICT_PASS => TaskState::Succeeded,
        report::VERDICT_KIND => TaskState::Partial,
        _ => TaskState::Failed,
    }
}

pub fn project_defaults() -> ProjectDefaults {
    ensure_host_registered();
    aios_rvm_check::check::project_defaults()
}

pub fn resolve_tools() -> ResolvedTools {
    ensure_host_registered();
    aios_rvm_check::check::resolve_tools()
}

pub fn prepare_run(input: &RunInput) -> Result<RunSpec, String> {
    ensure_host_registered();
    aios_rvm_check::check::prepare_run(input)
}

pub fn prepare_preflight(input: &RunInput) -> Result<RunSpec, String> {
    ensure_host_registered();
    aios_rvm_check::check::prepare_preflight(input)
}

pub fn preflight(spec: &RunSpec, try_login: bool) -> PreflightReport {
    ensure_host_registered();
    aios_rvm_check::check::preflight(spec, try_login)
}

pub fn execute(
    tree: &DirectTreeService,
    tasks: &TaskRegistry,
    task_id: &str,
    spec: &RunSpec,
) -> ExecuteOutcome {
    ensure_host_registered();
    aios_rvm_check::check::execute(tree, tasks, task_id, spec)
}

pub mod baseline {
    pub use aios_rvm_check::check::baseline::{
        BaselineProvenance, BaselineVersionCheck, BaselineVersionMismatch, normalize_e3d_version,
    };

    pub fn project_e3d_version() -> String {
        super::ensure_host_registered();
        aios_rvm_check::check::baseline::project_e3d_version()
    }
}

pub mod batch {
    pub use aios_rvm_check::check::batch::{
        BatchOptions, BatchOutcome, ChildOptions, ScopeArg, Stage, Unit, fused_and_emit,
    };

    pub fn run(opts: &BatchOptions) -> anyhow::Result<BatchOutcome> {
        super::ensure_host_registered();
        aios_rvm_check::check::batch::run(opts)
    }

    pub fn run_child(opts: &ChildOptions) -> anyhow::Result<()> {
        super::ensure_host_registered();
        aios_rvm_check::check::batch::run_child(opts)
    }
}

pub mod store {
    pub use aios_rvm_check::check::store::{
        ElementFilter, MismatchFilter, Query, RunFacts, RunFilter, Stored,
    };

    #[cfg(feature = "ws")]
    pub async fn persist_facts(facts: &RunFacts) -> anyhow::Result<Stored> {
        super::ensure_host_registered();
        aios_rvm_check::check::store::persist_facts(facts).await
    }

    #[cfg(feature = "ws")]
    pub async fn answer(query: &Query) -> anyhow::Result<serde_json::Value> {
        super::ensure_host_registered();
        aios_rvm_check::check::store::answer(query).await
    }

    #[cfg(feature = "ws")]
    pub fn query_blocking(query: &Query) -> anyhow::Result<serde_json::Value> {
        super::ensure_host_registered();
        aios_rvm_check::check::store::query_blocking(query)
    }
}
