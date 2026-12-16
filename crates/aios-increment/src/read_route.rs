use serde::Serialize;

use crate::data_face::{DataFace, StoreMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelReadSource {
    Memory,
    Database,
}

impl ModelReadSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Database => "database",
        }
    }

    pub fn records_source_label(self) -> &'static str {
        match self {
            Self::Memory => "model-memory",
            Self::Database => "model-database",
        }
    }

    pub fn is_database(self) -> bool {
        matches!(self, Self::Database)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryReason {
    ReadThrough,
    DataWatermarkUnestablished,
    InitializationPublishing,
    ModelLagging,
    ModelWatermarkUnavailable,
    WatermarksInconsistent,
}

impl MemoryReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadThrough => "read-through",
            Self::DataWatermarkUnestablished => "data_watermark_unestablished",
            Self::InitializationPublishing => "initialization_publishing",
            Self::ModelLagging => "model_lagging",
            Self::ModelWatermarkUnavailable => "model_watermark_unavailable",
            Self::WatermarksInconsistent => "watermarks_inconsistent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ModelReadRoute {
    pub dbnum: u32,
    pub source: ModelReadSource,
    pub reason: Option<MemoryReason>,
}

impl ModelReadRoute {
    pub fn is_database(&self) -> bool {
        self.source.is_database()
    }

    pub fn allows_durable_fallback(&self) -> bool {
        matches!(
            self.reason,
            Some(MemoryReason::DataWatermarkUnestablished)
                | Some(MemoryReason::ModelLagging)
                | Some(MemoryReason::InitializationPublishing)
        )
    }

    pub fn columns(&self) -> serde_json::Value {
        serde_json::json!({
            "model_source": self.source.as_str(),
            "model_source_reason": self.reason.map(MemoryReason::as_str),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelPublicationPolicy {
    ProjectionOnly,
    ProcessStore { durable: bool },
}

impl ModelPublicationPolicy {
    pub fn uses_process_store(self) -> bool {
        matches!(self, Self::ProcessStore { .. })
    }

    pub fn durable(self) -> bool {
        matches!(self, Self::ProcessStore { durable: true })
    }
}

pub fn publication_policy_for(
    memory_only: bool,
    data_face: DataFace,
    store_mode: StoreMode,
) -> ModelPublicationPolicy {
    if memory_only && !(data_face.is_read_through() && !store_mode.is_durable()) {
        ModelPublicationPolicy::ProjectionOnly
    } else {
        ModelPublicationPolicy::ProcessStore {
            durable: store_mode.is_durable(),
        }
    }
}

pub fn route(
    dbnum: u32,
    data_face: DataFace,
    applied_sesno: i32,
    model_sesno: i32,
    initialization_publishing: bool,
) -> ModelReadRoute {
    let reason = if data_face.is_read_through() {
        Some(MemoryReason::ReadThrough)
    } else if applied_sesno <= 0 {
        Some(MemoryReason::DataWatermarkUnestablished)
    } else if model_sesno > applied_sesno {
        Some(MemoryReason::WatermarksInconsistent)
    } else if initialization_publishing {
        Some(MemoryReason::InitializationPublishing)
    } else if model_sesno < applied_sesno {
        Some(MemoryReason::ModelLagging)
    } else {
        None
    };
    ModelReadRoute {
        dbnum,
        source: if reason.is_some() {
            ModelReadSource::Memory
        } else {
            ModelReadSource::Database
        },
        reason,
    }
}

pub fn route_with_optional_model_watermark(
    dbnum: u32,
    data_face: DataFace,
    applied_sesno: i32,
    model_sesno: Option<i32>,
    initialization_publishing: bool,
) -> ModelReadRoute {
    match model_sesno {
        Some(model_sesno) => route(
            dbnum,
            data_face,
            applied_sesno,
            model_sesno,
            initialization_publishing,
        ),
        None if data_face.is_read_through() => route(
            dbnum,
            data_face,
            applied_sesno,
            0,
            initialization_publishing,
        ),
        None if applied_sesno <= 0 => route(
            dbnum,
            data_face,
            applied_sesno,
            0,
            initialization_publishing,
        ),
        None if initialization_publishing => route(dbnum, data_face, applied_sesno, 0, true),
        None => ModelReadRoute {
            dbnum,
            source: ModelReadSource::Memory,
            reason: Some(MemoryReason::ModelWatermarkUnavailable),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_needs_ingest_watermark_no_task_in_flight_and_two_equal_watermarks() {
        let ok = route(8000, DataFace::Ingest, 285, 285, false);
        assert_eq!(ok.source, ModelReadSource::Database);
        assert_eq!(ok.reason, None);
        assert!(ok.is_database());
        assert_eq!(
            route(8000, DataFace::Ingest, 285, 300, false).source,
            ModelReadSource::Memory
        );
    }

    #[test]
    fn every_memory_reason_has_its_own_name() {
        assert_eq!(
            route(8000, DataFace::ReadThrough, 285, 285, false).reason,
            Some(MemoryReason::ReadThrough)
        );
        assert_eq!(
            route(8000, DataFace::Ingest, 0, 0, false).reason,
            Some(MemoryReason::DataWatermarkUnestablished)
        );
        assert_eq!(
            route(8000, DataFace::Ingest, 285, 285, true).reason,
            Some(MemoryReason::InitializationPublishing)
        );
        assert_eq!(
            route(8000, DataFace::Ingest, 285, 284, false).reason,
            Some(MemoryReason::ModelLagging)
        );
        assert_eq!(
            route(8000, DataFace::Ingest, 285, 300, false).reason,
            Some(MemoryReason::WatermarksInconsistent)
        );
        let mut names = std::collections::BTreeSet::new();
        for reason in [
            MemoryReason::ReadThrough,
            MemoryReason::DataWatermarkUnestablished,
            MemoryReason::InitializationPublishing,
            MemoryReason::ModelLagging,
            MemoryReason::ModelWatermarkUnavailable,
            MemoryReason::WatermarksInconsistent,
        ] {
            assert!(!reason.as_str().is_empty());
            assert!(
                names.insert(reason.as_str()),
                "理由字面值不许撞: {}",
                reason.as_str()
            );
        }
    }

    #[test]
    fn there_is_no_room_reason_anymore() {
        let source = include_str!("read_route.rs");
        let production = source.split_once("#[cfg(test)]").expect("test boundary").0;
        assert!(
            !production.contains(concat!("room_", "lagging")),
            "{production}"
        );
        assert!(!production.contains(concat!("Room", "Lagging")), "{production}");
        assert!(
            !production.contains(concat!("room_", "sesno")),
            "{production}"
        );
    }

    #[test]
    fn read_through_wins_over_the_other_reasons() {
        assert_eq!(
            route(8000, DataFace::ReadThrough, 0, 0, true).reason,
            Some(MemoryReason::ReadThrough)
        );
    }

    #[test]
    fn a_task_in_flight_is_named_before_a_lagging_model() {
        assert_eq!(
            route(8000, DataFace::Ingest, 285, 200, true).reason,
            Some(MemoryReason::InitializationPublishing)
        );
    }

    #[test]
    fn a_complete_durable_snapshot_falls_back_per_root_even_while_a_task_is_in_flight() {
        let in_flight_equal = route(8000, DataFace::Ingest, 285, 285, true);
        assert_eq!(
            in_flight_equal.reason,
            Some(MemoryReason::InitializationPublishing)
        );
        assert!(in_flight_equal.allows_durable_fallback());
        assert!(route(8000, DataFace::Ingest, 285, 284, true).allows_durable_fallback());
        assert!(route(8000, DataFace::Ingest, 285, 284, false).allows_durable_fallback());
        assert!(route(8000, DataFace::Ingest, 0, 0, false).allows_durable_fallback());
        assert!(route(8000, DataFace::Ingest, 0, 0, true).allows_durable_fallback());
        let in_flight_inconsistent = route(8000, DataFace::Ingest, 285, 300, true);
        assert_eq!(
            in_flight_inconsistent.reason,
            Some(MemoryReason::WatermarksInconsistent)
        );
        assert!(!in_flight_inconsistent.allows_durable_fallback());
        let database = route(8000, DataFace::Ingest, 285, 285, false);
        assert!(database.is_database());
        assert!(!database.allows_durable_fallback());
        assert!(!route(8000, DataFace::ReadThrough, 285, 284, false).allows_durable_fallback());
        assert!(!route(8000, DataFace::ReadThrough, 285, 284, true).allows_durable_fallback());
        assert!(!route(8000, DataFace::Ingest, 285, 300, false).allows_durable_fallback());
        assert!(
            !route_with_optional_model_watermark(8000, DataFace::Ingest, 285, None, false)
                .allows_durable_fallback()
        );
    }

    #[test]
    fn inconsistent_watermarks_are_judged_before_a_task_in_flight() {
        let source = include_str!("read_route.rs");
        let body = source
            .split_once(concat!("pub fn ", "route("))
            .expect("route 未找到")
            .1
            .split_once(concat!("pub fn ", "route_with_optional_model_watermark("))
            .expect("route 之后应当是 route_with_optional_model_watermark")
            .0;
        let inconsistent = body
            .find("else if model_sesno > applied_sesno")
            .expect("倒挂那一支还在");
        let in_flight = body
            .find("else if initialization_publishing")
            .expect("在飞那一支还在");
        let lagging = body
            .find("else if model_sesno < applied_sesno")
            .expect("落后那一支还在");
        assert!(
            inconsistent < in_flight && in_flight < lagging,
            "判据顺序必须是 倒挂 → 在飞 → 落后: {body}"
        );
    }

    #[test]
    fn records_labels_are_the_two_values_plant_ui_already_accepts() {
        assert_eq!(
            ModelReadSource::Memory.records_source_label(),
            "model-memory"
        );
        assert_eq!(
            ModelReadSource::Database.records_source_label(),
            "model-database"
        );
    }

    #[test]
    fn publication_policy_separates_read_source_from_process_store_target() {
        for mode in [StoreMode::RocksDb, StoreMode::SurrealKv] {
            assert_eq!(
                publication_policy_for(false, DataFace::Ingest, mode),
                ModelPublicationPolicy::ProcessStore { durable: true }
            );
            assert_eq!(
                publication_policy_for(true, DataFace::Ingest, mode),
                ModelPublicationPolicy::ProjectionOnly,
            );
        }
        assert_eq!(
            publication_policy_for(true, DataFace::ReadThrough, StoreMode::Mem),
            ModelPublicationPolicy::ProcessStore { durable: false }
        );
    }

    #[test]
    fn columns_expose_source_and_reason() {
        let value = route(8000, DataFace::Ingest, 285, 285, true).columns();
        assert_eq!(value["model_source"], "memory");
        assert_eq!(value["model_source_reason"], "initialization_publishing");
        let value = route(8000, DataFace::Ingest, 285, 285, false).columns();
        assert_eq!(value["model_source"], "database");
        assert!(value["model_source_reason"].is_null());
        let value = route(8000, DataFace::Ingest, 285, 280, false).columns();
        assert_eq!(value["model_source"], "memory");
        assert_eq!(value["model_source_reason"], "model_lagging");
    }
}
