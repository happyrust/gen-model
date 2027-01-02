use super::{
    ComputedGeometry, GateBusy, RealtimeCacheKey, RealtimeError, RealtimeHistoryRequest,
    RealtimeHistoryState, RealtimeOutcome, RealtimeSelector, ServiceCalculator,
    conditional_response, encode_geometry, run_blocking, validate_request,
};
use crate::history::{
    cancel::CancelToken,
    historical_model::source_service,
    history_manifest::{check_geometry_revision, validate_units},
    realtime::{CachedHistoryResponse, RealtimeQueryParams},
};
use e3d_io::refno::RefNo;
use std::{sync::Arc, time::Instant};

const MAX_BATCH_UNITS: usize = 16;

#[derive(Debug)]
pub enum BatchOutcome {
    Items(Vec<Arc<CachedHistoryResponse>>),
    Busy(GateBusy),
}

struct ManifestGeometry {
    dbnum: u32,
    sesno: u32,
    revision: String,
    units: Vec<RefNo>,
}

pub async fn query_manifest_geometry(
    req: RealtimeHistoryRequest,
    cancel: CancelToken,
    revision: String,
) -> Result<RealtimeOutcome, RealtimeError> {
    let validated = validate_request(&req.params)?;
    let RealtimeSelector::Sesno(sesno) = validated.selector else {
        return Err(RealtimeError::new(
            400,
            "INVALID_SELECTOR",
            "manifest requires sesno",
        ));
    };
    let query = ManifestGeometry {
        dbnum: validated.dbnum,
        sesno,
        revision,
        units: vec![validated.unit],
    };
    match query.run(cancel).await? {
        BatchOutcome::Busy(busy) => Ok(RealtimeOutcome::Busy(busy)),
        BatchOutcome::Items(mut items) => {
            let response = items
                .pop()
                .ok_or_else(|| RealtimeError::new(500, "internal", "missing geometry result"))?;
            Ok(conditional_response(response, &req.if_none_match))
        }
    }
}

pub async fn query_manifest_geometry_batch(
    dbnum: u32,
    sesno: u32,
    revision: String,
    unit_refnos: Vec<String>,
    cancel: CancelToken,
) -> Result<BatchOutcome, RealtimeError> {
    if !(1..=MAX_BATCH_UNITS).contains(&unit_refnos.len()) || revision.trim().is_empty() {
        return Err(RealtimeError::new(
            400,
            "INVALID_FIELD",
            "expected a manifest revision and 1 to 16 units",
        ));
    }
    let mut units = Vec::with_capacity(unit_refnos.len());
    for unit_refno in unit_refnos {
        let unit = validate_request(&RealtimeQueryParams {
            dbnum: Some(dbnum.to_string()),
            sesno: Some(sesno.to_string()),
            unit_refno: Some(unit_refno),
            time: None,
        })?
        .unit;
        if units.contains(&unit) {
            return Err(RealtimeError::new(
                400,
                "INVALID_REFNO",
                "duplicate unit_refno",
            ));
        }
        units.push(unit);
    }
    ManifestGeometry {
        dbnum,
        sesno,
        revision,
        units,
    }
    .run(cancel)
    .await
}

impl ManifestGeometry {
    async fn run(self, cancel: CancelToken) -> Result<BatchOutcome, RealtimeError> {
        let state = RealtimeHistoryState::global();
        let worker_cancel = cancel.clone();
        run_blocking(state.timeout, &cancel, move || {
            let service = source_service()
                .map_err(|e| RealtimeError::new(503, "SOURCE_NOT_FOUND", format!("{e:#}")))?;
            let time = validate_units(
                &service,
                self.dbnum,
                &self.units,
                self.sesno,
                &self.revision,
            )?;
            self.collect(
                state,
                &worker_cancel,
                time,
                |unit| {
                    ServiceCalculator::compute_with(
                        &service,
                        self.dbnum,
                        unit,
                        self.sesno,
                        &worker_cancel,
                    )
                },
                || {
                    Ok(check_geometry_revision(
                        &service,
                        self.dbnum,
                        &self.revision,
                    )?)
                },
            )
        })
        .await
    }

    fn collect(
        &self,
        state: &RealtimeHistoryState,
        cancel: &CancelToken,
        time: Option<String>,
        mut compute: impl FnMut(RefNo) -> Result<ComputedGeometry, RealtimeError>,
        verify: impl FnOnce() -> Result<(), RealtimeError>,
    ) -> Result<BatchOutcome, RealtimeError> {
        let mut permit = None;
        let mut items = Vec::with_capacity(self.units.len());
        let mut pending = Vec::new();
        for &unit in &self.units {
            if cancel.is_cancelled() {
                return Err(RealtimeError::cancelled());
            }
            let key = RealtimeCacheKey {
                dbnum: self.dbnum,
                unit: (unit.word0, unit.word1),
                sesno: self.sesno,
                fingerprint: format!("manifest:{}", self.revision),
            };
            if let Some(cached) = state.cache.get(&key) {
                items.push(cached);
                continue;
            }
            if permit.is_none() {
                match state.gate.try_acquire() {
                    Ok(slot) => permit = Some(slot),
                    Err(busy) => return Ok(BatchOutcome::Busy(busy)),
                }
            }
            state.cache.record_miss();
            let started = Instant::now();
            let computed = compute(unit)?;
            if cancel.is_cancelled() {
                return Err(RealtimeError::cancelled());
            }
            if computed.failed != 0 {
                return Err(RealtimeError::new(
                    422,
                    "HISTORY_INCOMPLETE",
                    format!("{} 个构件生成失败", computed.failed),
                ));
            }
            let response = encode_geometry(&key, time.clone(), computed, started)?;
            pending.push((key, Arc::clone(&response)));
            items.push(response);
        }
        verify()?;
        if cancel.is_cancelled() {
            return Err(RealtimeError::cancelled());
        }
        for (key, response) in pending {
            state.cache.insert(key, 200, response);
        }
        Ok(BatchOutcome::Items(items))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::realtime::{RealtimeGate, RealtimeResultCache};
    use serde_json::Value;
    use std::time::Duration;

    fn state() -> RealtimeHistoryState {
        RealtimeHistoryState::new(
            RealtimeGate::new(1),
            Arc::new(RealtimeResultCache::new(8)),
            Duration::from_secs(2),
            Arc::new(ServiceCalculator),
        )
    }

    fn query(ids: &[u32]) -> ManifestGeometry {
        ManifestGeometry {
            dbnum: 8000,
            sesno: 42,
            revision: "fixture".into(),
            units: ids.iter().map(|&id| RefNo::new(24384, id)).collect(),
        }
    }

    #[tokio::test]
    async fn rejects_invalid_batches_before_accessing_the_project() {
        let unit = "24384_23257";
        for (sesno, revision, ids, expected) in [
            (1, "rev", vec![], "INVALID_FIELD"),
            (1, "rev", vec![unit; 17], "INVALID_FIELD"),
            (1, " ", vec![unit], "INVALID_FIELD"),
            (0, "rev", vec![unit], "INVALID_SELECTOR"),
            (1, "rev", vec![unit, "24384/023257"], "INVALID_REFNO"),
            (1, "rev", vec![unit, "23717_2"], "INVALID_REFNO"),
            (1, "rev", vec!["wrong"], "INVALID_REFNO"),
        ] {
            let result = query_manifest_geometry_batch(
                8000,
                sesno,
                revision.into(),
                ids.into_iter().map(String::from).collect(),
                CancelToken::new(),
            )
            .await
            .unwrap_err();
            assert_eq!((result.status, result.code), (400, expected));
        }
    }

    #[tokio::test]
    async fn accepts_sixteen_unique_units_and_honours_cancellation_before_reading() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let ids = (1..=16).map(|id| format!("24384_{id}")).collect();
        let error = query_manifest_geometry_batch(8000, 645, "revision".into(), ids, cancel)
            .await
            .unwrap_err();
        assert_eq!((error.status, error.code), (504, "HISTORY_QUERY_TIMEOUT"));
    }

    #[test]
    fn mixed_hits_preserve_request_order_and_all_hits_bypass_a_full_gate() {
        let state = state();
        let cancel = CancelToken::new();
        let load = |ids: &[u32]| {
            query(ids)
                .collect(
                    &state,
                    &cancel,
                    None,
                    |id| {
                        Ok(ComputedGeometry {
                            visited: id.word1 as usize,
                            ..Default::default()
                        })
                    },
                    || Ok(()),
                )
                .unwrap()
        };
        let BatchOutcome::Items(first) = load(&[3]) else {
            panic!("busy")
        };
        let BatchOutcome::Items(all) = load(&[7, 3, 9]) else {
            panic!("busy")
        };
        assert_eq!(all.len(), 3);
        assert_eq!(first[0].body, all[1].body);
        assert!(matches!(
            conditional_response(all[1].clone(), std::slice::from_ref(&first[0].geometry_key)),
            RealtimeOutcome::NotModified { sesno: 42, .. }
        ));
        for (item, id) in all.iter().zip([7, 3, 9]) {
            let json: Value = serde_json::from_slice(&item.body).unwrap();
            assert_eq!(json["unit_refno"], format!("24384_{id}"));
            assert_eq!(json["stats"]["visited"], id);
            assert_eq!(json["sesno"], 42);
            assert_eq!(json["dbnum"], 8000);
        }
        assert_eq!(state.cache().stats().misses, 3);
        let _occupied = state.gate().try_acquire().unwrap();
        let BatchOutcome::Items(warm) = load(&[9, 7, 3]) else {
            panic!("cached")
        };
        assert_eq!(warm, [all[2].clone(), all[0].clone(), all[1].clone()]);
        assert!(matches!(load(&[9, 15]), BatchOutcome::Busy(_)));
        let error = query(&[9, 7])
            .collect(
                &state,
                &cancel,
                None,
                |_| unreachable!("both responses are cached"),
                || Err(RealtimeError::new(503, "SOURCE_CHANGED", "changed")),
            )
            .unwrap_err();
        assert_eq!(error.code, "SOURCE_CHANGED");
    }

    #[test]
    fn incomplete_cancelled_or_changed_batches_do_not_publish_partial_geometry() {
        for expected in [
            "HISTORY_INCOMPLETE",
            "SOURCE_CHANGED",
            "HISTORY_QUERY_TIMEOUT",
        ] {
            let state = state();
            let cancel = CancelToken::new();
            let err = query(&[1, 2])
                .collect(
                    &state,
                    &cancel,
                    None,
                    |unit| {
                        if unit.word1 == 2 && expected == "HISTORY_QUERY_TIMEOUT" {
                            cancel.cancel();
                        }
                        Ok(ComputedGeometry {
                            failed: usize::from(
                                unit.word1 == 2 && expected == "HISTORY_INCOMPLETE",
                            ),
                            ..Default::default()
                        })
                    },
                    || {
                        if expected == "SOURCE_CHANGED" {
                            return Err(RealtimeError::new(503, "SOURCE_CHANGED", "changed"));
                        }
                        Ok(())
                    },
                )
                .unwrap_err();
            assert_eq!(err.code, expected);
            assert_eq!(state.cache().stats().entries, 0);
            assert_eq!(state.gate().in_flight(), 0);
        }
    }
}
