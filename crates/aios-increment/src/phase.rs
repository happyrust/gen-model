use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DataPhase {
    Meta,
    Catalogue,
    Design,
}

impl DataPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Meta => "meta",
            Self::Catalogue => "catalogue",
            Self::Design => "design",
        }
    }

    pub fn of_db_type(db_type: &str) -> Self {
        match db_type.trim().to_ascii_uppercase().as_str() {
            "SYST" | "DICT" | "COMM" | "MISC" | "GLB" | "GLOB" => Self::Meta,
            "CATA" => Self::Catalogue,
            _ => Self::Design,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InitializationStatus {
    Discovering,
    AwaitingTrigger,
    Running,
    Blocked,
    DataReady,
    ModelRunning,
    ModelReady,
}

impl InitializationStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Discovering => "discovering",
            Self::AwaitingTrigger => "awaiting_trigger",
            Self::Running => "running",
            Self::Blocked => "blocked",
            Self::DataReady => "data_ready",
            Self::ModelRunning => "model_running",
            Self::ModelReady => "model_ready",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PhaseCounts {
    pub total: usize,
    pub pending: usize,
    pub running: usize,
    pub failed: usize,
    pub blocked: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhaseBlocker {
    pub phase: DataPhase,
    pub dbnum: Option<u32>,
    pub project: Option<String>,
    pub task_id: Option<String>,
    pub reason_ref: Option<String>,
    pub message: String,
    #[serde(skip)]
    pub dbnum_scoped: bool,
}

impl PhaseBlocker {
    pub fn new(phase: DataPhase, message: impl Into<String>) -> Self {
        Self {
            phase,
            dbnum: None,
            project: None,
            task_id: None,
            reason_ref: None,
            message: message.into(),
            dbnum_scoped: false,
        }
    }

    pub fn with_dbnum(mut self, dbnum: u32) -> Self {
        self.dbnum = Some(dbnum);
        self
    }

    pub fn with_project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    pub fn with_task(mut self, task_id: impl Into<String>) -> Self {
        self.task_id = Some(task_id.into());
        self
    }

    pub fn with_failure_record(mut self, task_id: impl Into<String>) -> Self {
        self.reason_ref = Some(task_id.into());
        self
    }

    pub fn scoped_to(mut self, dbnum: u32) -> Self {
        self.dbnum = Some(dbnum);
        self.dbnum_scoped = true;
        self
    }

    pub fn blocks_whole_phase(&self) -> bool {
        !self.dbnum_scoped
    }

    pub fn blocks(&self, phase: DataPhase, dbnum: Option<u32>) -> bool {
        self.phase == phase && (!self.dbnum_scoped || dbnum.is_none() || self.dbnum == dbnum)
    }

    pub fn rendered(&self) -> String {
        format!("{}: {}", self.phase.as_str(), self.message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogueWindowReport {
    pub dbnum: u32,
    pub base_sesno: u32,
    pub target_sesno: u32,
    pub changes: usize,
    pub added: usize,
    pub modified: usize,
    pub deleted: usize,
    pub relocated_only: usize,
    pub unreadable_records: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_candidates: Option<usize>,
    pub nouns: BTreeMap<String, usize>,
    pub reference_tables: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CatalogueWindowReport {
    pub fn failed(dbnum: u32, base_sesno: u32, target_sesno: u32, error: String) -> Self {
        Self {
            dbnum,
            base_sesno,
            target_sesno,
            changes: 0,
            added: 0,
            modified: 0,
            deleted: 0,
            relocated_only: 0,
            unreadable_records: 0,
            truncated_candidates: None,
            nouns: BTreeMap::new(),
            reference_tables: Vec::new(),
            error: Some(error),
        }
    }

    pub fn banner_line(&self) -> String {
        if let Some(error) = &self.error {
            return format!(
                "目录窗口 dbnum={} {}→{} 收不了（这一窗的变动目录件**未知**，不是零）：{error}",
                self.dbnum, self.base_sesno, self.target_sesno
            );
        }
        let nouns = self
            .nouns
            .iter()
            .map(|(noun, count)| format!("{noun}×{count}"))
            .collect::<Vec<_>>()
            .join(" ");
        let tables = if self.reference_tables.is_empty() {
            "无反向引用表（P3 只能退化为该库依赖者全部过期）".to_string()
        } else {
            format!("反向引用表 [{}]", self.reference_tables.join(" "))
        };
        match self.truncated_candidates {
            Some(candidates) => format!(
                "目录窗口 dbnum={} {}→{}：索引候选 {candidates} 个，超过逐条读记录的上限，\
                 未按件列出（导入级窗口，不是精确反查的形状）；{tables}",
                self.dbnum, self.base_sesno, self.target_sesno
            ),
            None => format!(
                "目录窗口 dbnum={} {}→{}：变动目录件 {}（+{} ~{} -{}，剔除仅搬迁 {}）{}{}；{}",
                self.dbnum,
                self.base_sesno,
                self.target_sesno,
                self.changes,
                self.added,
                self.modified,
                self.deleted,
                self.relocated_only,
                if nouns.is_empty() {
                    String::new()
                } else {
                    format!(" [{nouns}]")
                },
                if self.unreadable_records > 0 {
                    format!("，{} 条记录头读不出", self.unreadable_records)
                } else {
                    String::new()
                },
                tables
            ),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogueCascadeReport {
    pub seeds: usize,
    pub catalogue_closure: usize,
    pub design_referrers: usize,
    pub roots: BTreeMap<u32, usize>,
    pub unrooted: usize,
    pub degraded: BTreeMap<u32, String>,
    pub tables_used: BTreeMap<u32, Vec<String>>,
    pub point_queries: usize,
    pub unreadable: usize,
    pub enqueued: BTreeMap<u32, usize>,
    pub enqueued_degraded: BTreeMap<u32, usize>,
    pub already_current: usize,
    #[serde(default)]
    pub stamp_only: Vec<u32>,
    pub lazy_roots: usize,
    pub skipped_out_of_scope: usize,
    #[serde(default)]
    pub libraries_out_of_scope: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CatalogueCascadeReport {
    pub fn failed(error: String) -> Self {
        Self {
            error: Some(error),
            ..Self::default()
        }
    }

    pub fn absorb(&mut self, other: CatalogueCascadeReport) {
        let add = |mine: &mut BTreeMap<u32, usize>, theirs: BTreeMap<u32, usize>| {
            for (dbnum, count) in theirs {
                *mine.entry(dbnum).or_default() += count;
            }
        };
        self.seeds += other.seeds;
        self.catalogue_closure += other.catalogue_closure;
        self.design_referrers += other.design_referrers;
        add(&mut self.roots, other.roots);
        self.unrooted += other.unrooted;
        for (dbnum, reason) in other.degraded {
            self.degraded.entry(dbnum).or_insert(reason);
        }
        for (dbnum, tables) in other.tables_used {
            let kept = self.tables_used.entry(dbnum).or_default();
            kept.extend(tables);
            kept.sort();
            kept.dedup();
        }
        self.point_queries += other.point_queries;
        self.unreadable += other.unreadable;
        add(&mut self.enqueued, other.enqueued);
        add(&mut self.enqueued_degraded, other.enqueued_degraded);
        self.already_current += other.already_current;
        self.stamp_only.extend(other.stamp_only);
        self.stamp_only.sort_unstable();
        self.stamp_only.dedup();
        self.lazy_roots += other.lazy_roots;
        self.skipped_out_of_scope += other.skipped_out_of_scope;
        self.libraries_out_of_scope
            .extend(other.libraries_out_of_scope);
        self.libraries_out_of_scope.sort_unstable();
        self.libraries_out_of_scope.dedup();
        self.error = match (self.error.take(), other.error) {
            (Some(mine), Some(theirs)) => Some(format!("{mine}；{theirs}")),
            (mine, theirs) => mine.or(theirs),
        };
    }

    pub fn enqueued_total(&self) -> usize {
        self.enqueued.values().sum::<usize>() + self.enqueued_degraded.values().sum::<usize>()
    }

    pub fn is_degraded(&self) -> bool {
        self.error.is_some() || !self.degraded.is_empty()
    }

    pub fn banner_line(&self) -> String {
        if let Some(error) = &self.error {
            return format!(
                "目录反查没跑成（受影响的根**未知**，本次一根不排，只剩按需 ensure 的目录指纹失配兜底）：{error}"
            );
        }
        let per_db = |map: &BTreeMap<u32, usize>| {
            map.iter()
                .map(|(dbnum, n)| format!("{dbnum}:{n}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut line = format!(
            "目录反查：种子 {} → 目录闭包 {} → 设计引用者 {} → 生成根 {}（点查 {} 次）；排 RegenRoot {} 根",
            self.seeds,
            self.catalogue_closure,
            self.design_referrers,
            self.roots.values().sum::<usize>(),
            self.point_queries,
            self.enqueued_total(),
        );
        if !self.enqueued.is_empty() {
            line.push_str(&format!(" [命中 {}]", per_db(&self.enqueued)));
        }
        if !self.enqueued_degraded.is_empty() {
            line.push_str(&format!(" [退化库依赖 {}]", per_db(&self.enqueued_degraded)));
        }
        if self.already_current > 0 {
            line.push_str(&format!("，{} 根所在库落款已在新目录上不重排", self.already_current));
        }
        if !self.stamp_only.is_empty() {
            line.push_str(&format!(
                "，{} 个库没被波及、只排盖落款的空任务 {:?}",
                self.stamp_only.len(),
                self.stamp_only
            ));
        }
        if self.lazy_roots > 0 {
            line.push_str(&format!("，{} 根从未生成过（懒生成，不排）", self.lazy_roots));
        }
        if self.skipped_out_of_scope > 0 {
            line.push_str(&format!("，{} 根在限定域外 / 被阻断跳过", self.skipped_out_of_scope));
        }
        if !self.libraries_out_of_scope.is_empty() {
            line.push_str(&format!(
                "，{} 个库落款仍旧却在 watch_dbnums 限定域外、没排 {:?}",
                self.libraries_out_of_scope.len(),
                self.libraries_out_of_scope
            ));
        }
        if self.unrooted > 0 {
            line.push_str(&format!("，{} 个引用者上卷不到根", self.unrooted));
        }
        if self.unreadable > 0 {
            line.push_str(&format!("，{} 个目录件记录头读不出", self.unreadable));
        }
        if !self.degraded.is_empty() {
            line.push_str(&format!(
                "；退化目录库 {:?}（依赖根全部过期）",
                self.degraded.keys().collect::<Vec<_>>()
            ));
        }
        line
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CatalogueRefresh {
    pub dbnum: u32,
    pub base_sesno: u32,
    pub target_sesno: u32,
    pub changed: usize,
    pub refreshed: usize,
    pub tombstoned: usize,
    pub full_refresh: bool,
    pub degraded_reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CatalogueDependencyRefreshReport {
    pub candidates: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refreshed: Vec<CatalogueRefresh>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
    pub elapsed_ms: u128,
}

impl CatalogueDependencyRefreshReport {
    pub fn is_quiet(&self) -> bool {
        self.refreshed.is_empty() && self.errors.is_empty()
    }

    pub fn banner_line(&self) -> Option<String> {
        if self.is_quiet() {
            return None;
        }
        let mut parts = Vec::new();
        if !self.refreshed.is_empty() {
            let dbnums: Vec<u32> = self.refreshed.iter().map(|refresh| refresh.dbnum).collect();
            let rows: usize = self.refreshed.iter().map(|refresh| refresh.refreshed).sum();
            let tombstoned: usize = self.refreshed.iter().map(|refresh| refresh.tombstoned).sum();
            let degraded: Vec<u32> = self
                .refreshed
                .iter()
                .filter(|refresh| refresh.full_refresh)
                .map(|refresh| refresh.dbnum)
                .collect();
            parts.push(format!(
                "目录库 {dbnums:?} 的已入库依赖行随目录前移：刷新 {rows} 行，墓碑 {tombstoned}{}",
                if degraded.is_empty() {
                    String::new()
                } else {
                    format!("；{degraded:?} 差分不可用、整库依赖行重渲（cata_dependency_full_refresh）")
                }
            ));
        }
        if !self.errors.is_empty() {
            parts.push(format!(
                "{} 个库没跑成（那一库一行都没前移，未知不是零）：{}",
                self.errors.len(),
                self.errors.join("；")
            ));
        }
        Some(format!(
            "数据面目录依赖行前移（{} 个候选库，{} ms）：{}",
            self.candidates,
            self.elapsed_ms,
            parts.join("；")
        ))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StartupCoverage {
    pub scope: &'static str,
    pub in_scope: usize,
    pub candidates: usize,
    pub no_credential_dbnums: Option<Vec<u32>>,
    pub reconcile: StartupReconcile,
}

#[derive(Debug, Clone, Serialize)]
pub struct StartupReconcile {
    pub result: &'static str,
    pub unreadable: usize,
    pub not_in_mdb: usize,
    pub retired_from_mdb: Vec<u32>,
    pub window_failed: usize,
    pub lagging: usize,
    pub windows_opened: usize,
    pub catalogue_cascade_degraded: bool,
    pub stale_catalogue_dbnums: Vec<u32>,
    pub unreadable_catalogue_dbnums: usize,
    pub catalogue_windows: Vec<CatalogueWindowReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogue_cascade: Option<CatalogueCascadeReport>,
    pub catalogue_dependency_refresh: CatalogueDependencyRefreshReport,
    pub catalogue_behind_out_of_scope: Vec<u32>,
    pub generator_stale_dbnums: Vec<u32>,
}

impl Default for StartupReconcile {
    fn default() -> Self {
        Self {
            result: "pending",
            unreadable: 0,
            not_in_mdb: 0,
            retired_from_mdb: Vec::new(),
            window_failed: 0,
            lagging: 0,
            windows_opened: 0,
            catalogue_cascade_degraded: false,
            stale_catalogue_dbnums: Vec::new(),
            unreadable_catalogue_dbnums: 0,
            catalogue_windows: Vec::new(),
            catalogue_cascade: None,
            catalogue_dependency_refresh: Default::default(),
            catalogue_behind_out_of_scope: Vec::new(),
            generator_stale_dbnums: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct StartupRoomBootstrap {
    pub status: &'static str,
    pub dbnums_total: usize,
    pub dbnums_done: usize,
    pub dbnums_failed: usize,
    pub roots_total: usize,
    pub roots_ready: usize,
    pub roots_failed: usize,
    pub current_dbnum: Option<u32>,
    pub stage: Option<String>,
    pub room_edges_written: usize,
    pub max_transaction_bytes: usize,
    pub elapsed_ms: u128,
    pub rss_mib: Option<u64>,
    pub failure_samples: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InitializationSnapshot {
    pub epoch_id: u64,
    pub status: &'static str,
    pub current_phase: Option<&'static str>,
    pub data_ready: bool,
    pub model_ready: bool,
    pub model_in_flight: bool,
    pub model_phase_open: bool,
    pub startup_reconcile_pending: bool,
    pub startup_rooms_pending: bool,
    pub room_bootstrap: StartupRoomBootstrap,
    pub startup: Option<StartupCoverage>,
    pub startup_data_wait_degraded: Option<String>,
    pub phases: BTreeMap<&'static str, PhaseCounts>,
    pub blockers: Vec<String>,
    pub blocked_by: Vec<PhaseBlocker>,
    pub shadowed: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct PhaseCoordinator {
    epoch_id: u64,
    status: InitializationStatus,
    current_phase: Option<DataPhase>,
    data_ready: bool,
    model_ready: bool,
    full_model_required: bool,
    model_phase_open: bool,
    model_in_flight: bool,
    startup_reconcile_pending: bool,
    startup_rooms_pending: bool,
    design_blocked_until_resident_ready: bool,
    room_bootstrap: StartupRoomBootstrap,
    startup_coverage: Option<StartupCoverage>,
    startup_data_wait_degraded: Option<String>,
    phases: BTreeMap<DataPhase, PhaseCounts>,
    blockers: Vec<PhaseBlocker>,
    shadowed: Vec<String>,
    needs_rescan: bool,
}

impl Default for PhaseCoordinator {
    fn default() -> Self {
        Self {
            epoch_id: 0,
            status: InitializationStatus::Discovering,
            current_phase: None,
            data_ready: false,
            model_ready: false,
            full_model_required: false,
            model_phase_open: true,
            model_in_flight: false,
            startup_reconcile_pending: false,
            startup_rooms_pending: false,
            design_blocked_until_resident_ready: false,
            room_bootstrap: StartupRoomBootstrap {
                status: "idle",
                ..Default::default()
            },
            startup_coverage: None,
            startup_data_wait_degraded: None,
            phases: BTreeMap::new(),
            blockers: Vec::new(),
            shadowed: Vec::new(),
            needs_rescan: false,
        }
    }
}

impl PhaseCoordinator {
    fn recompute_barrier(&mut self) -> bool {
        self.current_phase = self
            .phases
            .iter()
            .find_map(|(phase, counts)| ((counts.pending + counts.running) > 0).then_some(*phase))
            .into_iter()
            .chain(self.blockers.iter().map(|blocker| blocker.phase))
            .min();
        self.data_ready = self.current_phase.is_none();
        self.current_phase.is_some_and(|current| {
            self.blockers
                .iter()
                .any(|blocker| blocker.phase == current && blocker.blocks_whole_phase())
        })
    }

    pub fn epoch_id(&self) -> u64 {
        self.epoch_id
    }

    pub fn begin_discovery(&mut self) -> u64 {
        self.epoch_id = self.epoch_id.saturating_add(1);
        self.status = InitializationStatus::Discovering;
        self.current_phase = None;
        self.data_ready = false;
        self.model_ready = false;
        self.model_phase_open = false;
        self.phases.clear();
        self.blockers.clear();
        self.shadowed.clear();
        self.needs_rescan = false;
        self.epoch_id
    }

    pub fn install_manifest(
        &mut self,
        epoch_id: u64,
        phases: impl IntoIterator<Item = DataPhase>,
        held: bool,
        blockers: impl IntoIterator<Item = PhaseBlocker>,
    ) -> bool {
        if epoch_id != self.epoch_id {
            return false;
        }
        self.phases.clear();
        for phase in phases {
            let counts = self.phases.entry(phase).or_default();
            counts.total += 1;
            counts.pending += 1;
        }
        self.blockers = blockers.into_iter().collect();
        self.needs_rescan = false;
        let blocked_phases: Vec<_> = self.blockers.iter().map(|b| b.phase).collect();
        for phase in blocked_phases {
            self.phases.entry(phase).or_default().blocked += 1;
        }
        self.model_ready = false;
        self.model_phase_open = !self.full_model_required;
        let current_is_blocked = self.recompute_barrier();
        self.status = if current_is_blocked {
            InitializationStatus::Blocked
        } else if self.data_ready {
            InitializationStatus::DataReady
        } else if held {
            InitializationStatus::AwaitingTrigger
        } else {
            InitializationStatus::Running
        };
        true
    }

    pub fn arm(&mut self) {
        if self.status == InitializationStatus::AwaitingTrigger {
            self.status = InitializationStatus::Running;
        }
    }

    pub fn allows(&self, phase: DataPhase, epoch_id: u64) -> bool {
        self.allows_dbnum(phase, epoch_id, None)
    }

    /// 有明确生命周期的工作不按“前置阶段停滞”报警。派发和观测共用同一判定。
    pub(crate) fn active_gate(&self, phase: DataPhase) -> Option<&'static str> {
        if self.model_in_flight {
            Some("full_model")
        } else if self.design_blocked_until_resident_ready && phase != DataPhase::Meta {
            Some("room_resident")
        } else {
            None
        }
    }

    pub fn allows_dbnum(&self, phase: DataPhase, epoch_id: u64, dbnum: Option<u32>) -> bool {
        if self.active_gate(phase).is_some()
            || self.blockers.iter().any(|blocker| blocker.blocks(phase, dbnum))
        {
            return false;
        }
        if epoch_id == 0 {
            // 独立补算不计入清单，不要求存在同阶段的数据行，但仍须等前置库完成。
            return self.current_phase.is_none_or(|current| current >= phase)
                && (self.epoch_id == 0 || self.status != InitializationStatus::Discovering);
        }
        epoch_id == self.epoch_id
            && self.status == InitializationStatus::Running
            && self.current_phase == Some(phase)
    }

    pub fn reconcile_pending(
        &mut self,
        epoch_id: u64,
        pending: impl IntoIterator<Item = (DataPhase, bool)>,
    ) {
        if epoch_id != self.epoch_id {
            return;
        }
        for counts in self.phases.values_mut() {
            counts.pending = 0;
            counts.running = 0;
        }
        for (phase, running) in pending {
            let counts = self.phases.entry(phase).or_default();
            if running {
                counts.running += 1;
            } else {
                counts.pending += 1;
            }
        }
        let previous_phase = self.current_phase;
        self.current_phase = self
            .phases
            .iter()
            .find_map(|(phase, counts)| ((counts.pending + counts.running) > 0).then_some(*phase))
            .into_iter()
            .chain(self.blockers.iter().map(|blocker| blocker.phase))
            .min();
        if self.current_phase != previous_phase {
            if previous_phase == Some(DataPhase::Design) && self.current_phase.is_none() {
                self.data_ready = self.blockers.is_empty();
                self.status = if self.data_ready {
                    if self.model_ready {
                        InitializationStatus::ModelReady
                    } else {
                        InitializationStatus::DataReady
                    }
                } else {
                    InitializationStatus::Blocked
                };
                self.needs_rescan = false;
            } else {
                self.status = InitializationStatus::Discovering;
                self.data_ready = false;
                self.needs_rescan = true;
            }
        } else if self.current_phase.is_some_and(|current| {
            self.blockers
                .iter()
                .any(|blocker| blocker.phase == current && blocker.blocks_whole_phase())
        }) {
            self.status = InitializationStatus::Blocked;
            self.data_ready = false;
        }
    }

    pub fn take_rescan_requested(&mut self) -> bool {
        std::mem::take(&mut self.needs_rescan)
    }

    pub fn rescan_requested(&self) -> bool {
        self.needs_rescan
    }

    pub fn mark_failed(&mut self, epoch_id: u64, blocker: PhaseBlocker) {
        if epoch_id == 0 || epoch_id != self.epoch_id {
            return;
        }
        let phase = blocker.phase;
        self.phases.entry(phase).or_default().failed += 1;
        self.blockers.push(blocker);
        let current_is_blocked = self.recompute_barrier();
        self.data_ready = false;
        self.model_ready = false;
        if current_is_blocked {
            self.status = InitializationStatus::Blocked;
        } else if matches!(
            self.status,
            InitializationStatus::DataReady
                | InitializationStatus::ModelRunning
                | InitializationStatus::ModelReady
        ) {
            self.status = InitializationStatus::Running;
        }
    }

    pub fn set_shadowed(&mut self, epoch_id: u64, shadowed: Vec<String>) {
        if epoch_id == self.epoch_id {
            self.shadowed = shadowed;
        }
    }

    pub fn merge_blockers(
        &mut self,
        epoch_id: u64,
        blockers: impl IntoIterator<Item = PhaseBlocker>,
    ) -> usize {
        if epoch_id == 0 || epoch_id != self.epoch_id {
            return 0;
        }
        let mut added = 0usize;
        for blocker in blockers {
            let duplicate = self.blockers.iter().any(|existing| {
                existing.phase == blocker.phase
                    && existing.dbnum == blocker.dbnum
                    && existing.project == blocker.project
                    && existing.message == blocker.message
            });
            if duplicate {
                continue;
            }
            self.phases.entry(blocker.phase).or_default().blocked += 1;
            self.blockers.push(blocker);
            added += 1;
        }
        if added == 0 {
            return 0;
        }
        let current_is_blocked = self.recompute_barrier();
        self.model_ready = false;
        if current_is_blocked {
            self.status = InitializationStatus::Blocked;
        } else if !self.data_ready && self.status == InitializationStatus::DataReady {
            self.status = InitializationStatus::Running;
        }
        added
    }

    pub fn merge_shadowed(
        &mut self,
        epoch_id: u64,
        shadowed: impl IntoIterator<Item = String>,
    ) -> usize {
        if epoch_id == 0 || epoch_id != self.epoch_id {
            return 0;
        }
        let mut added = 0usize;
        for entry in shadowed {
            if self.shadowed.contains(&entry) {
                continue;
            }
            self.shadowed.push(entry);
            added += 1;
        }
        added
    }

    pub fn set_phase_totals(
        &mut self,
        epoch_id: u64,
        phases: impl IntoIterator<Item = DataPhase>,
    ) {
        if epoch_id != self.epoch_id {
            return;
        }
        let mut totals = BTreeMap::new();
        for phase in phases {
            *totals.entry(phase).or_insert(0usize) += 1;
        }
        for (phase, total) in totals {
            self.phases.entry(phase).or_default().total = total;
        }
    }

    pub fn adopt_rows(
        &mut self,
        epoch_id: u64,
        rows: impl IntoIterator<Item = (DataPhase, bool)>,
    ) -> usize {
        if epoch_id == 0 || epoch_id != self.epoch_id {
            return 0;
        }
        let mut adopted = 0usize;
        let mut any_unheld = false;
        for (phase, held) in rows {
            let counts = self.phases.entry(phase).or_default();
            counts.total += 1;
            counts.pending += 1;
            any_unheld |= !held;
            adopted += 1;
        }
        if adopted == 0 {
            return 0;
        }
        let current_is_blocked = self.recompute_barrier();
        if !self.data_ready {
            self.model_ready = false;
        }
        self.status = if current_is_blocked {
            InitializationStatus::Blocked
        } else if self.data_ready {
            self.status
        } else if any_unheld || self.status == InitializationStatus::Running {
            InitializationStatus::Running
        } else {
            InitializationStatus::AwaitingTrigger
        };
        adopted
    }

    pub fn lift_scoped_blockers(&mut self, epoch_id: u64, dbnum: u32) -> usize {
        self.lift_matching_blockers(epoch_id, dbnum, |_| true)
    }

    /// 人工重试模型只能解除任务失败，保留扫描发现的缺文件、冲突和整阶段阻断。
    pub(crate) fn lift_model_retry_blockers(&mut self, dbnum: u32) -> usize {
        self.lift_matching_blockers(self.epoch_id, dbnum, |b| b.reason_ref.is_some())
    }

    fn lift_matching_blockers(
        &mut self,
        epoch_id: u64,
        dbnum: u32,
        matches: impl Fn(&PhaseBlocker) -> bool,
    ) -> usize {
        if epoch_id == 0 || epoch_id != self.epoch_id {
            return 0;
        }
        let before = self.blockers.len();
        self.blockers.retain(|blocker| {
            !(blocker.dbnum_scoped && blocker.dbnum == Some(dbnum) && matches(blocker))
        });
        let lifted = before - self.blockers.len();
        if lifted > 0 {
            let current_is_blocked = self.recompute_barrier();
            if current_is_blocked {
                self.status = InitializationStatus::Blocked;
            } else if self.data_ready {
                if matches!(
                    self.status,
                    InitializationStatus::Running
                        | InitializationStatus::AwaitingTrigger
                        | InitializationStatus::Blocked
                ) {
                    self.status = InitializationStatus::DataReady;
                }
            } else if self.status == InitializationStatus::Blocked {
                self.status = InitializationStatus::Running;
            }
        }
        lifted
    }

    pub fn data_ready(&self) -> bool {
        self.data_ready
    }

    pub fn model_ready(&self) -> bool {
        self.model_ready
    }

    pub fn configure_model_bootstrap(&mut self, required: bool) {
        self.full_model_required = required;
        if required {
            self.model_phase_open = false;
        } else if self.status != InitializationStatus::Discovering {
            self.model_phase_open = true;
        }
        self.model_ready = false;
    }

    pub fn mark_data_ready_without_manifest(&mut self) {
        if self.epoch_id == 0 {
            self.data_ready = true;
            self.status = InitializationStatus::DataReady;
            self.model_phase_open = !self.full_model_required;
        }
    }

    pub fn open_model_phase(&mut self) -> bool {
        if !self.data_ready || self.model_in_flight {
            return false;
        }
        self.model_phase_open = true;
        self.model_ready = false;
        self.status = InitializationStatus::ModelRunning;
        true
    }

    pub fn begin_full_model(&mut self) -> bool {
        if !self.data_ready || self.model_in_flight {
            return false;
        }
        self.model_in_flight = true;
        self.status = InitializationStatus::ModelRunning;
        self.model_ready = false;
        true
    }

    pub fn end_full_model(&mut self) {
        self.model_in_flight = false;
        if self.data_ready {
            self.model_ready = false;
            self.status = InitializationStatus::DataReady;
        }
    }

    pub fn model_generation_allowed(&self) -> bool {
        !self.model_in_flight
            && ((self.epoch_id == 0 && !self.full_model_required) || self.model_phase_open)
    }

    pub fn postprocess_allowed(&self) -> bool {
        self.epoch_id == 0
            || (self.data_ready && self.model_ready && !self.startup_rooms_pending)
    }

    pub fn mark_model_running(&mut self) -> bool {
        if !self.data_ready || !self.model_phase_open {
            return false;
        }
        self.status = InitializationStatus::ModelRunning;
        self.model_ready = false;
        true
    }

    pub fn mark_model_ready(&mut self) -> bool {
        if self.data_ready
            && self.model_phase_open
            && !self.model_in_flight
            && !self.startup_reconcile_pending
            && !self.startup_rooms_pending
        {
            let changed = !self.model_ready;
            self.status = InitializationStatus::ModelReady;
            self.model_ready = true;
            changed
        } else {
            false
        }
    }

    pub fn begin_startup_reconcile(&mut self) {
        self.startup_reconcile_pending = true;
        self.model_ready = false;
        if self.status == InitializationStatus::ModelReady {
            self.status = InitializationStatus::DataReady;
        }
        self.startup_coverage = None;
    }

    pub fn record_startup_coverage(&mut self, coverage: StartupCoverage) {
        self.startup_coverage = Some(coverage);
    }

    pub fn settle_startup_reconcile(&mut self) {
        self.startup_reconcile_pending = false;
    }

    pub fn startup_reconcile_pending(&self) -> bool {
        self.startup_reconcile_pending
    }

    pub fn begin_startup_rooms(&mut self) {
        self.startup_rooms_pending = true;
        self.model_ready = false;
        if self.status == InitializationStatus::ModelReady {
            self.status = InitializationStatus::DataReady;
        }
        self.room_bootstrap = StartupRoomBootstrap {
            status: "initializing",
            ..Default::default()
        };
    }

    pub fn set_startup_room_totals(&mut self, dbnums_total: usize, roots_total: usize) {
        self.room_bootstrap.dbnums_total = dbnums_total;
        self.room_bootstrap.roots_total = roots_total;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_startup_room_progress(
        &mut self,
        dbnums_done: usize,
        dbnums_failed: usize,
        roots_ready: usize,
        roots_failed: usize,
        current_dbnum: Option<u32>,
        stage: String,
        room_edges_written: usize,
        elapsed_ms: u128,
        rss_mib: Option<u64>,
    ) {
        let progress = &mut self.room_bootstrap;
        progress.dbnums_done = dbnums_done;
        progress.dbnums_failed = dbnums_failed;
        progress.roots_ready = roots_ready;
        progress.roots_failed = roots_failed;
        progress.current_dbnum = current_dbnum;
        progress.stage = Some(stage);
        progress.room_edges_written = room_edges_written;
        progress.elapsed_ms = elapsed_ms;
        progress.rss_mib = rss_mib;
    }

    pub fn fail_startup_rooms(&mut self, status: &'static str, reason: String) {
        debug_assert!(matches!(status, "partial" | "blocked"));
        self.startup_rooms_pending = true;
        self.model_ready = false;
        if self.status == InitializationStatus::ModelReady {
            self.status = InitializationStatus::DataReady;
        }
        self.room_bootstrap.status = status;
        self.room_bootstrap.current_dbnum = None;
        self.room_bootstrap.stage = Some("failed".into());
        if self.room_bootstrap.failure_samples.len() < 32 {
            self.room_bootstrap.failure_samples.push(reason);
        }
    }

    pub fn observe_startup_room_transaction_bytes(&mut self, bytes: usize) {
        self.room_bootstrap.max_transaction_bytes =
            self.room_bootstrap.max_transaction_bytes.max(bytes);
    }

    pub fn settle_startup_rooms(&mut self) {
        self.startup_rooms_pending = false;
        self.room_bootstrap.status = "ready";
        self.room_bootstrap.current_dbnum = None;
        self.room_bootstrap.stage = Some("complete".into());
    }

    pub fn begin_room_resident_gate(&mut self) {
        self.design_blocked_until_resident_ready = true;
    }

    pub fn release_room_resident_gate(&mut self) {
        self.design_blocked_until_resident_ready = false;
    }

    pub fn startup_rooms_pending(&self) -> bool {
        self.startup_rooms_pending
    }

    pub fn mark_startup_data_wait_degraded(&mut self, reason: String) {
        self.startup_data_wait_degraded = Some(reason);
    }

    pub fn current_phase(&self) -> Option<DataPhase> {
        self.current_phase
    }

    pub fn status(&self) -> InitializationStatus {
        self.status
    }

    pub fn blockers(&self) -> &[PhaseBlocker] {
        &self.blockers
    }

    pub fn snapshot(&self) -> InitializationSnapshot {
        InitializationSnapshot {
            epoch_id: self.epoch_id,
            status: self.status.as_str(),
            current_phase: self.current_phase.map(DataPhase::as_str),
            data_ready: self.data_ready,
            model_ready: self.model_ready,
            model_in_flight: self.model_in_flight,
            model_phase_open: self.model_phase_open,
            startup_reconcile_pending: self.startup_reconcile_pending,
            startup_rooms_pending: self.startup_rooms_pending,
            room_bootstrap: self.room_bootstrap.clone(),
            startup: self.startup_coverage.clone(),
            startup_data_wait_degraded: self.startup_data_wait_degraded.clone(),
            phases: self
                .phases
                .iter()
                .map(|(phase, counts)| (phase.as_str(), counts.clone()))
                .collect(),
            blockers: self.blockers.iter().map(PhaseBlocker::rendered).collect(),
            blocked_by: self.blockers.clone(),
            shadowed: self.shadowed.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct InitializationNotReady {
    pub snapshot: InitializationSnapshot,
}

impl std::fmt::Display for InitializationNotReady {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "initialization_not_ready: status={} epoch={} current_phase={} blockers={}",
            self.snapshot.status,
            self.snapshot.epoch_id,
            self.snapshot.current_phase.unwrap_or("none"),
            self.snapshot.blockers.join(" | ")
        )
    }
}

impl std::error::Error for InitializationNotReady {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractFileName {
    pub prefix: String,
    pub dbnum: u32,
    pub extract: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedFamily {
    pub project: String,
    pub dbnum: u32,
    pub leaf_path: PathBuf,
    pub parent_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbnumMismatch {
    pub path: PathBuf,
    pub filename_dbnum: u32,
    pub header_dbnum: u32,
}

#[derive(Debug, Clone, Default)]
pub struct CollapseResult {
    pub selected: Vec<SelectedFamily>,
    pub shadowed_parents: Vec<PathBuf>,
    pub shadowed_aliases: Vec<PathBuf>,
    pub duplicate_keys: HashSet<(String, u32)>,
    pub mismatches: Vec<DbnumMismatch>,
}

pub fn parse_extract_file_name(name: &str) -> Option<ExtractFileName> {
    let bytes = name.as_bytes();
    if bytes.len() <= 3 || !bytes[..3].iter().all(u8::is_ascii_alphabetic) {
        return None;
    }
    let prefix = name[..3].to_string();
    let rest = &name[3..];
    if matches!(
        rest.to_ascii_lowercase().as_str(),
        "sys" | "com" | "mis" | "glb"
    ) {
        return None;
    }
    let (dbnum_str, extract) = match rest.split_once('_') {
        Some((dbnum, seq)) => {
            if seq.len() != 4 || !seq.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (dbnum, Some(seq.parse::<u32>().ok()?))
        }
        None => (rest, None),
    };
    if dbnum_str.is_empty() || !dbnum_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(ExtractFileName {
        prefix,
        dbnum: dbnum_str.parse().ok()?,
        extract,
    })
}

pub fn collapse_extract_families(
    entries: impl IntoIterator<Item = (String, u32, PathBuf)>,
) -> CollapseResult {
    struct Family {
        masters: Vec<PathBuf>,
        extracts: Vec<(u32, PathBuf)>,
    }

    let entries = entries.into_iter().collect::<Vec<_>>();
    let exact_keys = entries
        .iter()
        .filter_map(|(project, header_dbnum, path)| {
            let parsed = parse_extract_file_name(path.file_name()?.to_str()?)?;
            (parsed.dbnum == *header_dbnum).then(|| (project.clone(), *header_dbnum))
        })
        .collect::<HashSet<_>>();

    let mut families: HashMap<(String, u32), Family> = HashMap::new();
    let mut unparsed: Vec<(String, u32, PathBuf)> = Vec::new();
    let mut mismatches = Vec::new();
    let mut shadowed_aliases = Vec::new();
    let mut duplicate_keys = HashSet::new();

    for (project, header_dbnum, path) in entries {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        match parse_extract_file_name(name) {
            Some(parsed) if parsed.dbnum != header_dbnum => {
                if exact_keys.contains(&(project.clone(), header_dbnum)) {
                    shadowed_aliases.push(path);
                    continue;
                }
                mismatches.push(DbnumMismatch {
                    path,
                    filename_dbnum: parsed.dbnum,
                    header_dbnum,
                });
                duplicate_keys.insert((project, header_dbnum));
            }
            Some(parsed) => {
                let family = families.entry((project, parsed.dbnum)).or_insert(Family {
                    masters: Vec::new(),
                    extracts: Vec::new(),
                });
                match parsed.extract {
                    Some(extract) => family.extracts.push((extract, path)),
                    None => family.masters.push(path),
                }
            }
            None => unparsed.push((project, header_dbnum, path)),
        }
    }

    let mut selected = Vec::new();
    let mut shadowed_parents = Vec::new();

    for ((project, dbnum), mut family) in families {
        family.extracts.sort_by_key(|(extract, _)| *extract);
        if family.extracts.len() > 1 || family.masters.len() > 1 {
            duplicate_keys.insert((project, dbnum));
            continue;
        }
        if let Some((_, leaf_path)) = family.extracts.pop() {
            let parent_path = family.masters.pop();
            if let Some(parent) = parent_path.clone() {
                shadowed_parents.push(parent);
            }
            selected.push(SelectedFamily {
                project,
                dbnum,
                leaf_path,
                parent_path,
            });
            continue;
        }
        if let Some(leaf_path) = family.masters.pop() {
            selected.push(SelectedFamily {
                project,
                dbnum,
                leaf_path,
                parent_path: None,
            });
        }
    }

    for (project, dbnum, path) in unparsed {
        selected.push(SelectedFamily {
            project,
            dbnum,
            leaf_path: path,
            parent_path: None,
        });
    }

    let mut seen = HashSet::new();
    for family in &selected {
        let key = (family.project.clone(), family.dbnum);
        if !seen.insert(key.clone()) {
            duplicate_keys.insert(key);
        }
    }
    selected.retain(|family| !duplicate_keys.contains(&(family.project.clone(), family.dbnum)));
    shadowed_parents.retain(|path| {
        selected
            .iter()
            .any(|family| family.parent_path.as_ref() == Some(path))
    });
    selected.sort_by(|left, right| {
        (&left.project, left.dbnum, &left.leaf_path).cmp(&(
            &right.project,
            right.dbnum,
            &right.leaf_path,
        ))
    });
    shadowed_parents.sort();
    shadowed_aliases.sort();

    CollapseResult {
        selected,
        shadowed_parents,
        shadowed_aliases,
        duplicate_keys,
        mismatches,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueCandidate {
    pub project: String,
    pub dbnum: u32,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogueBlocker {
    pub dbnum: Option<u32>,
    pub project: Option<String>,
    pub message: String,
}

impl CatalogueBlocker {
    fn new(message: impl Into<String>) -> Self {
        Self {
            dbnum: None,
            project: None,
            message: message.into(),
        }
    }

    fn with_dbnum(mut self, dbnum: u32) -> Self {
        self.dbnum = Some(dbnum);
        self
    }

    fn with_project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    pub fn into_phase(self, phase: DataPhase) -> PhaseBlocker {
        PhaseBlocker {
            phase,
            dbnum: self.dbnum,
            project: self.project,
            task_id: None,
            reason_ref: None,
            message: self.message,
            dbnum_scoped: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogueSelection {
    pub selected: Vec<CatalogueCandidate>,
    pub shadowed: Vec<CatalogueCandidate>,
    pub blockers: Vec<CatalogueBlocker>,
}

pub fn select_catalogue_candidates(
    candidates: impl IntoIterator<Item = CatalogueCandidate>,
    included_projects: &[String],
    priority: &[String],
) -> CatalogueSelection {
    let included: HashSet<String> = included_projects
        .iter()
        .map(|project| project.trim().to_ascii_lowercase())
        .collect();
    let mut rank = HashMap::new();
    let mut blockers = Vec::new();
    for (index, project) in priority.iter().enumerate() {
        let key = project.trim().to_ascii_lowercase();
        if key.is_empty() || !included.contains(&key) {
            blockers.push(
                CatalogueBlocker::new(format!("catalogue_project_priority 含未知项目 {project:?}"))
                    .with_project(project.clone()),
            );
            continue;
        }
        if rank.insert(key.clone(), index).is_some() {
            blockers.push(
                CatalogueBlocker::new(format!("catalogue_project_priority 重复项目 {project:?}"))
                    .with_project(project.clone()),
            );
        }
    }
    for (offset, project) in included_projects.iter().enumerate() {
        let key = project.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        rank.entry(key).or_insert(priority.len() + offset);
    }

    let mut by_dbnum: BTreeMap<u32, Vec<CatalogueCandidate>> = BTreeMap::new();
    let mut seen_project_dbnum: HashMap<(String, u32), PathBuf> = HashMap::new();
    let mut extract_shadowed = Vec::new();
    let included_candidates: Vec<CatalogueCandidate> = candidates
        .into_iter()
        .filter_map(|candidate| {
            let project_key = candidate.project.trim().to_ascii_lowercase();
            if !included.contains(&project_key) {
                blockers.push(
                    CatalogueBlocker::new(format!(
                        "元件库候选归属项目不在 MDB 闭包里: {} dbnum={}",
                        candidate.project, candidate.dbnum
                    ))
                    .with_dbnum(candidate.dbnum)
                    .with_project(candidate.project.clone()),
                );
                return None;
            }
            Some(candidate)
        })
        .collect();
    let collapsed = collapse_extract_families(
        included_candidates
            .iter()
            .map(|candidate| (candidate.project.clone(), candidate.dbnum, candidate.path.clone())),
    );
    for mismatch in &collapsed.mismatches {
        blockers.push(
            CatalogueBlocker::new(format!(
                "CATA/DICT 文件名库号与文件头不一致: {} filename={} header={}",
                mismatch.path.display(),
                mismatch.filename_dbnum,
                mismatch.header_dbnum
            ))
            .with_dbnum(mismatch.header_dbnum),
        );
    }
    let mut by_path: HashMap<PathBuf, CatalogueCandidate> = included_candidates
        .into_iter()
        .map(|candidate| (candidate.path.clone(), candidate))
        .collect();
    for parent in &collapsed.shadowed_parents {
        if let Some(candidate) = by_path.remove(parent) {
            extract_shadowed.push(candidate);
        }
    }
    for alias in &collapsed.shadowed_aliases {
        if let Some(candidate) = by_path.remove(alias) {
            extract_shadowed.push(candidate);
        }
    }
    for key in &collapsed.duplicate_keys {
        let paths: Vec<String> = by_path
            .values()
            .filter(|candidate| {
                candidate.dbnum == key.1 && candidate.project.trim().eq_ignore_ascii_case(&key.0)
            })
            .map(|candidate| candidate.path.display().to_string())
            .collect();
        blockers.push(
            CatalogueBlocker::new(format!(
                "项目 {} 内 CATA/DICT dbnum={} 有多个抽取或副本: {}",
                key.0,
                key.1,
                paths.join(" / ")
            ))
            .with_dbnum(key.1)
            .with_project(key.0.clone()),
        );
    }
    for sel in collapsed.selected {
        if collapsed
            .duplicate_keys
            .contains(&(sel.project.clone(), sel.dbnum))
        {
            continue;
        }
        let Some(candidate) = by_path.remove(&sel.leaf_path) else {
            continue;
        };
        let project_key = candidate.project.trim().to_ascii_lowercase();
        if let Some(previous) =
            seen_project_dbnum.insert((project_key, candidate.dbnum), candidate.path.clone())
        {
            blockers.push(
                CatalogueBlocker::new(format!(
                    "项目 {} 内 CATA/DICT dbnum={} 有多个文件: {} / {}",
                    candidate.project,
                    candidate.dbnum,
                    previous.display(),
                    candidate.path.display()
                ))
                .with_dbnum(candidate.dbnum)
                .with_project(candidate.project.clone()),
            );
        }
        by_dbnum.entry(candidate.dbnum).or_default().push(candidate);
    }

    let mut selected = Vec::new();
    let mut shadowed = Vec::new();
    for (dbnum, mut group) in by_dbnum {
        if group.len() == 1 {
            selected.push(group.pop().expect("one candidate"));
            continue;
        }
        group.sort_by_key(|candidate| {
            rank.get(&candidate.project.trim().to_ascii_lowercase())
                .copied()
                .unwrap_or(usize::MAX)
        });
        let Some(winner_rank) = rank
            .get(&group[0].project.trim().to_ascii_lowercase())
            .copied()
        else {
            blockers.push(
                CatalogueBlocker::new(format!(
                    "跨项目 CATA/DICT dbnum={dbnum} 冲突，但候选归属项目名为空，\
                     排不进闭包项目顺序"
                ))
                .with_dbnum(dbnum),
            );
            continue;
        };
        let tied = group.iter().filter(|candidate| {
            rank.get(&candidate.project.trim().to_ascii_lowercase())
                .copied()
                == Some(winner_rank)
        });
        if tied.count() != 1 {
            blockers.push(
                CatalogueBlocker::new(format!("跨项目 CATA/DICT dbnum={dbnum} 优先级仍有歧义"))
                    .with_dbnum(dbnum),
            );
            continue;
        }
        selected.push(group.remove(0));
        shadowed.extend(group);
    }
    shadowed.extend(extract_shadowed);
    selected.sort_by_key(|candidate| candidate.dbnum);
    shadowed.sort_by_key(|candidate| candidate.dbnum);
    CatalogueSelection {
        selected,
        shadowed,
        blockers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(project: &str, dbnum: u32, path: &str) -> CatalogueCandidate {
        CatalogueCandidate {
            project: project.into(),
            dbnum,
            path: path.into(),
        }
    }

    #[test]
    fn phases_are_dependency_ordered() {
        assert!(DataPhase::Meta < DataPhase::Catalogue);
        assert!(DataPhase::Catalogue < DataPhase::Design);
        assert_eq!(DataPhase::of_db_type("DICT"), DataPhase::Meta);
        assert_eq!(DataPhase::of_db_type("COMM"), DataPhase::Meta);
        assert_eq!(DataPhase::of_db_type("MISC"), DataPhase::Meta);
        assert_eq!(DataPhase::of_db_type("CATA"), DataPhase::Catalogue);
        assert_eq!(DataPhase::of_db_type("DESI"), DataPhase::Design);
    }

    #[test]
    fn adopting_rows_from_a_superseded_epoch_reopens_the_data_phase() {
        let mut coordinator = PhaseCoordinator::default();
        let stale = coordinator.begin_discovery();
        coordinator.install_manifest(stale, [DataPhase::Meta, DataPhase::Design], false, []);
        let current = coordinator.begin_discovery();
        coordinator.install_manifest(current, [], false, []);
        assert!(coordinator.snapshot().data_ready);
        assert!(!coordinator.allows(DataPhase::Meta, stale));
        let adopted = coordinator.adopt_rows(
            current,
            [(DataPhase::Meta, false), (DataPhase::Meta, false), (DataPhase::Design, false)],
        );
        assert_eq!(adopted, 3);
        let after = coordinator.snapshot();
        assert_eq!(after.status, "running");
        assert_eq!(after.current_phase, Some("meta"));
        assert!(!after.data_ready);
        assert!(coordinator.allows(DataPhase::Meta, current));
        assert!(!coordinator.allows(DataPhase::Design, current));
        coordinator.reconcile_pending(current, [(DataPhase::Design, false)]);
        assert_eq!(coordinator.snapshot().current_phase, Some("design"));
        assert!(coordinator.take_rescan_requested());
    }

    #[test]
    fn model_retry_preserves_file_conflicts_other_failures_and_whole_phase_blocks() {
        let mut coord = PhaseCoordinator::default();
        let epoch = coord.begin_discovery();
        let blocker = PhaseBlocker::new(DataPhase::Design, "failed");
        coord.install_manifest(epoch, [], false, [
            blocker.clone().scoped_to(8000).with_failure_record("retry"),
            blocker.clone().scoped_to(7997).with_failure_record("other"),
            PhaseBlocker::new(DataPhase::Design, "conflict").scoped_to(8000),
            blocker.with_dbnum(8000).with_failure_record("whole"),
        ]);
        assert_eq!(coord.lift_model_retry_blockers(8000), 1);
        assert_eq!(coord.blockers().len(), 3);
        assert!(!coord.data_ready());
        assert!(coord.blockers().iter().all(|b| b.reason_ref.as_deref() != Some("retry")));
    }

    #[test]
    fn a_retried_library_sheds_only_its_own_scoped_blockers() {
        let mut coordinator = PhaseCoordinator::default();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [DataPhase::Meta, DataPhase::Meta, DataPhase::Design], false, []);
        coordinator.mark_failed(epoch, PhaseBlocker::new(DataPhase::Meta, "file locked").scoped_to(5100));
        coordinator.mark_failed(epoch, PhaseBlocker::new(DataPhase::Meta, "parse error").scoped_to(6002));
        coordinator.reconcile_pending(epoch, [(DataPhase::Design, false)]);
        assert!(!coordinator.allows_dbnum(DataPhase::Meta, epoch, Some(5100)));
        assert!(!coordinator.allows_dbnum(DataPhase::Design, epoch, Some(8000)));
        assert_eq!(coordinator.lift_scoped_blockers(0, 5100), 0);
        assert_eq!(coordinator.lift_scoped_blockers(epoch + 1, 5100), 0);
        assert_eq!(coordinator.adopt_rows(epoch, [(DataPhase::Meta, false)]), 1);
        assert_eq!(coordinator.lift_scoped_blockers(epoch, 5100), 1);
        assert!(coordinator.allows_dbnum(DataPhase::Meta, epoch, Some(5100)));
        assert!(!coordinator.allows_dbnum(DataPhase::Meta, epoch, Some(6002)));
        assert!(!coordinator.allows_dbnum(DataPhase::Design, epoch, Some(8000)));
    }

    #[test]
    fn model_gate_reconcile_and_room_barriers() {
        let mut coordinator = PhaseCoordinator::default();
        let epoch = coordinator.begin_discovery();
        assert!(!coordinator.model_generation_allowed());
        coordinator.install_manifest(epoch, [DataPhase::Meta, DataPhase::Design], false, []);
        assert!(coordinator.model_generation_allowed());
        assert!(!coordinator.mark_model_ready());
        let settled = coordinator.begin_discovery();
        coordinator.install_manifest(settled, [], false, []);
        coordinator.begin_startup_reconcile();
        assert!(!coordinator.mark_model_ready());
        coordinator.settle_startup_reconcile();
        coordinator.begin_startup_rooms();
        assert!(!coordinator.mark_model_ready());
        coordinator.settle_startup_rooms();
        assert!(coordinator.mark_model_ready());
        assert!(coordinator.postprocess_allowed());
    }

    #[test]
    fn catalogue_selection_priority_and_extract_collapse() {
        let result = select_catalogue_candidates(
            [
                candidate("Main", 7000, "main7000"),
                candidate("Catalogue", 7000, "cat7000"),
                candidate("Catalogue", 7001, "cat7001"),
            ],
            &["Main".into(), "Catalogue".into()],
            &["Catalogue".into(), "Main".into()],
        );
        assert!(result.blockers.is_empty());
        assert_eq!(result.selected[0].project, "Catalogue");
        assert_eq!(result.shadowed, vec![candidate("Main", 7000, "main7000")]);

        let extract_result = select_catalogue_candidates(
            [
                candidate("AMS", 7355, "ams000/ams7355"),
                candidate("AMS", 7355, "ams000/ams7355_0001"),
            ],
            &["AMS".into()],
            &[],
        );
        assert!(extract_result.blockers.is_empty());
        assert_eq!(extract_result.selected, vec![candidate("AMS", 7355, "ams000/ams7355_0001")]);
        assert_eq!(extract_result.shadowed, vec![candidate("AMS", 7355, "ams000/ams7355")]);
    }

    #[test]
    fn merge_blockers_and_shadowed_deduplicate_and_flip_status() {
        let mut coordinator = PhaseCoordinator::default();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [], false, []);
        assert_eq!(coordinator.snapshot().status, "data_ready");
        let b = || PhaseBlocker::new(DataPhase::Design, "err").with_dbnum(7998);
        assert_eq!(coordinator.merge_blockers(epoch, [b()]), 1);
        assert_eq!(coordinator.merge_blockers(epoch, [b()]), 0);
        assert_eq!(coordinator.snapshot().status, "blocked");
        assert_eq!(coordinator.merge_shadowed(epoch, ["a".into(), "a".into()]), 1);
    }

    #[test]
    fn room_resident_gate_blocks_design_while_allowing_meta() {
        let mut coordinator = PhaseCoordinator::default();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [DataPhase::Meta, DataPhase::Design], false, []);
        coordinator.begin_room_resident_gate();
        assert!(coordinator.allows_dbnum(DataPhase::Meta, epoch, Some(8191)));
        assert!(!coordinator.allows_dbnum(DataPhase::Design, epoch, Some(7997)));
        coordinator.release_room_resident_gate();
        coordinator.reconcile_pending(epoch, [(DataPhase::Design, false)]);
        let epoch2 = coordinator.begin_discovery();
        coordinator.install_manifest(epoch2, [DataPhase::Design], false, []);
        assert!(coordinator.allows_dbnum(DataPhase::Design, epoch2, Some(7997)));
    }

    #[test]
    fn mark_failed_ignores_epoch_zero_and_demotes_ready_status_on_scoped_blocker() {
        let mut steady = PhaseCoordinator::default();
        steady.mark_data_ready_without_manifest();
        assert!(steady.mark_model_ready());
        steady.mark_failed(0, PhaseBlocker::new(DataPhase::Design, "err").scoped_to(8000));
        let steady_snap = steady.snapshot();
        assert_eq!(steady_snap.status, "model_ready");
        assert!(steady_snap.data_ready);
        assert!(steady_snap.model_ready);

        let mut scoped = PhaseCoordinator::default();
        let epoch1 = scoped.begin_discovery();
        scoped.install_manifest(epoch1, [], false, []);
        assert!(scoped.mark_model_ready());
        scoped.mark_failed(epoch1, PhaseBlocker::new(DataPhase::Design, "err").scoped_to(8000));
        let scoped_snap = scoped.snapshot();
        assert_eq!(scoped_snap.status, "running");
        assert!(!scoped_snap.data_ready);
        assert!(!scoped_snap.model_ready);
        assert_eq!(scoped_snap.current_phase, Some("design"));

        let mut whole = PhaseCoordinator::default();
        let epoch2 = whole.begin_discovery();
        whole.install_manifest(epoch2, [DataPhase::Meta, DataPhase::Design], false, []);
        whole.mark_failed(epoch2, PhaseBlocker::new(DataPhase::Design, "whole design err"));
        let whole_snap = whole.snapshot();
        assert_eq!(whole_snap.current_phase, Some("meta"));
        assert_eq!(whole_snap.status, "running");
        assert!(!whole_snap.data_ready);
        assert!(!whole_snap.model_ready);
    }
}
