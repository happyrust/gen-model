use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::batch_queue::{BatchIntent, Enqueued};
use crate::phase::DataPhase;
use crate::scope::WatchPolicy;

#[derive(Debug, Clone, Default)]
pub struct ControlPlaneConfig {
    pub startup_autorun: bool,
    pub paused: bool,
    pub watch_policy: WatchPolicy,
    pub debug_dbnums: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct AppliedWatermark {
    pub dbnum: u32,
    pub initialized: bool,
    pub owner_project: String,
    pub db_type: String,
    pub file_path: String,
    pub applied_sesno: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkGateState {
    Open,
    Unknown,
    Down { since_rfc3339: Option<String>, display: String },
    Settling {
        since_rfc3339: String,
        until_rfc3339: String,
        display: String,
    },
}

impl LinkGateState {
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Open)
    }

    pub fn display_wait(&self) -> Option<&str> {
        match self {
            Self::Open => None,
            Self::Unknown => Some("库连接还没探到，连上后开工"),
            Self::Down { display, .. } | Self::Settling { display, .. } => Some(display.as_str()),
        }
    }

    pub fn view(&self) -> Option<serde_json::Value> {
        match self {
            Self::Open => None,
            Self::Unknown => Some(serde_json::json!({ "reason": "unknown" })),
            Self::Down { since_rfc3339, .. } => {
                let mut view = serde_json::json!({ "reason": "down" });
                if let Some(since) = since_rfc3339 {
                    view["since"] = serde_json::json!(since);
                }
                Some(view)
            }
            Self::Settling {
                since_rfc3339,
                until_rfc3339,
                ..
            } => Some(serde_json::json!({
                "reason": "settling",
                "since": since_rfc3339,
                "until": until_rfc3339,
            })),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RegenRoot {
    pub refno: String,
    pub noun: String,
}

#[derive(Debug, Clone)]
pub struct DiscoveredBatch {
    pub project: String,
    pub dbnum: u32,
    pub db_type: String,
    pub phase: DataPhase,
    pub epoch_id: u64,
    pub intent: BatchIntent,
    pub model_start_sesno: Option<i32>,
    pub path: PathBuf,
    pub file_name: String,
    pub applied_sesno: i32,
    pub file_latest_sesno: i32,
    pub previous_observed_sesno: i32,
    pub first_pending_sesno_time: Option<String>,
    pub file_latest_sesno_time: Option<String>,
    pub reinit_requested: bool,
    pub regen_roots: Vec<RegenRoot>,
    pub catalogue_stamps: BTreeMap<u32, u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NodeOrigin {
    pub refno: String,
    pub requested_at: String,
    pub prerequisites: Vec<(u32, String)>,
}

impl NodeOrigin {
    pub fn detail(&self) -> serde_json::Value {
        serde_json::json!({
            "kind": "node_generate",
            "refno": self.refno,
            "requested_at": self.requested_at,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AbsorbedQueuedMeta {
    pub model_start_sesno: Option<i32>,
    pub epoch_id: Option<u64>,
    pub regen_roots: Vec<RegenRoot>,
    pub catalogue_stamps: BTreeMap<u32, u32>,
    pub node_origin: Option<NodeOrigin>,
}

impl AbsorbedQueuedMeta {
    pub fn is_empty(&self) -> bool {
        self.epoch_id.is_none()
            && self.model_start_sesno.is_none()
            && self.regen_roots.is_empty()
            && self.catalogue_stamps.is_empty()
            && self.node_origin.is_none()
    }
}

/// 重建的来源独立于窗口范围。回退观察和启动时看到的旧标记都要在冻结点复核。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReinitCause {
    Rollback,
    Manual,
    InterruptedWrite,
    SourceReplacement,
}

impl ReinitCause {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rollback => "rollback",
            Self::Manual => "manual",
            Self::InterruptedWrite => "interrupted_write",
            Self::SourceReplacement => "source_replacement",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FrozenBatch {
    pub task_id: String,
    pub project: String,
    pub dbnum: u32,
    pub db_type: String,
    pub phase: DataPhase,
    pub epoch_id: u64,
    pub intent: BatchIntent,
    pub model_start_sesno: Option<i32>,
    pub path: PathBuf,
    pub file_name: String,
    pub start_sesno: i32,
    pub end_sesno: i32,
    pub previous_observed_sesno: i32,
    pub frozen_source_token: Option<String>,
    pub reinit_cause: Option<ReinitCause>,
    pub regen_roots: Vec<RegenRoot>,
    pub catalogue_stamps: BTreeMap<u32, u32>,
}

/// 借用批次内唯一的请求数据。重初始化原因本身不会产生模型请求。
pub struct ModelRequest<'a> {
    pub start_sesno: i32,
    pub regen_roots: &'a [RegenRoot],
    pub catalogue_stamps: &'a BTreeMap<u32, u32>,
}

impl FrozenBatch {
    pub fn model_request(&self) -> Option<ModelRequest<'_>> {
        let floor = self.intent.model_floor(self.model_start_sesno);
        if floor.is_none() && self.regen_roots.is_empty() && self.catalogue_stamps.is_empty() {
            return None;
        }
        Some(ModelRequest {
            start_sesno: floor.unwrap_or(self.end_sesno),
            regen_roots: &self.regen_roots,
            catalogue_stamps: &self.catalogue_stamps,
        })
    }

    /// 使用本轮写入标记落下之前读到的状态。较早的同库任务可能已修复启动时的脏库。
    pub fn verify_write_state(&mut self, marker: Option<&crate::write_state::WriteState>) {
        if let Some(marker) = marker.filter(|state| state.is_writing()) {
            self.intent = crate::write_state::recovery_batch_intent(marker.intent);
            self.reinit_cause = Some(ReinitCause::InterruptedWrite);
            // 修改数据恢复方式，未消费的模型起点、根和目录版本仍归本任务。
        } else if self.reinit_cause == Some(ReinitCause::InterruptedWrite) {
            self.reinit_cause = None;
        }
    }

    pub fn requests_full_model(&self) -> bool {
        self.intent.requests_full_model(self.model_start_sesno)
    }

    pub fn has_model_request(&self) -> bool {
        self.model_request().is_some()
    }

    pub fn apply_frozen_end(&mut self, end_sesno: i32, absorbed: &AbsorbedQueuedMeta) {
        self.end_sesno = end_sesno;
        self.model_start_sesno = crate::batch_queue::earliest_floor(
            self.intent.model_floor(self.model_start_sesno),
            absorbed.model_start_sesno,
        );
        if let Some(epoch_id) = absorbed.epoch_id {
            self.epoch_id = epoch_id;
        }
        if !absorbed.regen_roots.is_empty() {
            self.regen_roots.extend(absorbed.regen_roots.iter().cloned());
            self.regen_roots.sort();
            self.regen_roots.dedup();
        }
        crate::control_plane::merge_catalogue_stamps(
            &mut self.catalogue_stamps,
            &absorbed.catalogue_stamps,
        );
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct EnqueuedBatchInfo {
    pub task_id: String,
    pub dbnum: u32,
    pub db_type: String,
    pub phase: &'static str,
    pub epoch_id: u64,
    pub intent: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reinit_trigger: Option<&'static str>,
    pub model_start_sesno: Option<i32>,
    pub position: usize,
    pub start_sesno: i32,
    pub end_sesno: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptedRow {
    pub dbnum: u32,
    pub task_id: String,
    pub phase: DataPhase,
    pub held: bool,
    pub from_epoch: u64,
}

#[derive(Debug, Clone)]
pub struct EnqueueOutcome {
    pub outcome: Enqueued,
    pub info: EnqueuedBatchInfo,
    pub entered_epoch: bool,
}

#[derive(Debug)]
pub enum DispatchOutcome {
    Frozen { job: FrozenBatch, exclusive: bool },
    HeadNeedsExclusive,
    Idle,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ManualEnqueueOptions {
    pub reinitialize: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ManualEnqueueReceipt {
    pub project: String,
    #[serde(default)]
    pub mdb: String,
    #[serde(default)]
    pub namespace: String,
    pub scanned: usize,
    pub enqueued: Vec<EnqueuedBatchInfo>,
    pub merged: Vec<EnqueuedBatchInfo>,
    pub already_covered: Vec<u32>,
    pub blocked: Vec<BlockedDbnum>,
    #[serde(default)]
    pub shadowed: Vec<ShadowedCandidate>,
    pub up_to_date: usize,
    #[serde(default)]
    pub model_retry_released: Vec<ModelRetryReleased>,
    pub unselected: Vec<u32>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ModelRetryReleased {
    pub dbnum: u32,
    pub cause: Option<&'static str>,
    pub streak: u32,
    pub parked: bool,
    pub whole_library_failed_runs: u32,
    pub backoff_cleared_roots: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockedDbnum {
    pub dbnum: u32,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShadowedCandidate {
    pub project: String,
    pub dbnum: u32,
    pub file_path: String,
    pub selected_project: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueueRow {
    pub task_id: String,
    pub dbnum: u32,
    pub db_type: String,
    pub phase: &'static str,
    pub epoch_id: u64,
    pub blocked_by_phase: Option<&'static str>,
    pub intent: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reinit_trigger: Option<&'static str>,
    pub model_start_sesno: Option<i32>,
    pub state: &'static str,
    pub start_sesno: i32,
    pub end_sesno: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DbnumIngestState {
    Queued { state: &'static str },
    DataFaceInitializing { phase: Option<&'static str> },
    Settled,
}

#[derive(Debug, Clone, Default)]
pub struct TaskRowCells {
    pub stage: Option<String>,
    pub created_at: Option<String>,
    pub stage_started_at: Option<String>,
    pub stage_last_progress_at: Option<String>,
    pub started_at: Option<String>,
    pub data_progress: Option<serde_json::Value>,
    pub dependency_write_progress: Option<serde_json::Value>,
    pub units_done: Option<u32>,
    pub total_units: Option<u32>,
    pub units_failed: Option<u32>,
}

#[must_use]
#[derive(Debug, Clone)]
pub enum ControlEffect {
    InsertQueuedTask {
        task_id: String,
        project: String,
        dbnum: u32,
        db_type: String,
        start_sesno: i32,
        start_sesno_time: Option<String>,
        end_sesno: i32,
        end_sesno_time: Option<String>,
    },
    ReplaceQueuedRange {
        task_id: String,
        start_sesno: i32,
        start_sesno_time: Option<String>,
        end_sesno: i32,
        end_sesno_time: Option<String>,
    },
    LinkSupersession {
        task_id: String,
    },
    SetTaskDetail {
        task_id: String,
        detail: serde_json::Value,
    },
    MarkTaskStarted {
        task_id: String,
    },
    SetFrozenRange {
        task_id: String,
        end_sesno: i32,
        end_sesno_time: Option<String>,
    },
    SetQueuedStart {
        task_id: String,
        start_sesno: i32,
        start_sesno_time: Option<String>,
    },
    FinishTaskSucceeded {
        task_id: String,
        result: serde_json::Value,
        publish_event: bool,
    },
    WakeWorkers,
    LogInfo(String),
    LogWarn(String),
    LogError(String),
    PrintLine(String),
}
