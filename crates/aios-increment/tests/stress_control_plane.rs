use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Instant;

use aios_increment::{
    AppliedWatermark, BatchControlPlane, BatchIntent, ControlPlaneConfig, DataPhase,
    DiscoveredBatch, DispatchOutcome, FrozenBatch, LinkGateState, NodeOrigin, ParkCause,
    PhaseBlocker, RegenRoot,
};

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() % bound as u64) as usize
    }
}

#[derive(Default)]
struct StressMetrics {
    enqueued_events: usize,
    dispatched_batches: usize,
    absorbed_count: usize,
    completed_batches: usize,
    max_queue_len: usize,
    max_per_dbnum_rows: usize,
}

impl StressMetrics {
    fn observe_queue(&mut self, plane: &BatchControlPlane) {
        let rows = plane.snapshot();
        self.max_queue_len = self.max_queue_len.max(rows.len());
        let mut per_db: BTreeMap<u32, usize> = BTreeMap::new();
        for row in &rows {
            *per_db.entry(row.dbnum).or_default() += 1;
        }
        if let Some(max_rows) = per_db.values().copied().max() {
            self.max_per_dbnum_rows = self.max_per_dbnum_rows.max(max_rows);
        }
    }
}

fn assert_control_plane_invariants(plane: &BatchControlPlane) {
    let rows = plane.snapshot();
    let mut by_db: BTreeMap<u32, Vec<(String, &'static str, &'static str, i32, i32)>> =
        BTreeMap::new();
    for row in rows {
        assert!(
            !row.task_id.is_empty(),
            "queue row for dbnum {} must carry a non-empty task_id",
            row.dbnum
        );
        if row.intent != "reinitialize" {
            assert!(
                row.start_sesno <= row.end_sesno,
                "{} row dbnum={} has inverted range {}..={}",
                row.state,
                row.dbnum,
                row.start_sesno,
                row.end_sesno
            );
        }
        by_db.entry(row.dbnum).or_default().push((
            row.task_id,
            row.state,
            row.intent,
            row.start_sesno,
            row.end_sesno,
        ));
    }
    for (dbnum, entries) in by_db {
        assert!(
            entries.len() <= 2,
            "dbnum {dbnum} exceeded max 2 active rows: {entries:?}"
        );
        let running_count = entries.iter().filter(|e| e.1 == "running").count();
        let queued_count = entries.iter().filter(|e| e.1 == "queued").count();
        assert!(
            running_count <= 1 && queued_count <= 1,
            "dbnum {dbnum} has duplicate state slots: {entries:?}"
        );
        if entries.len() == 2 {
            assert_ne!(
                entries[0].0, entries[1].0,
                "dbnum {dbnum} running and queued rows must not share task_id"
            );
        }
    }
}

fn make_batch(
    dbnum: u32,
    db_type: &str,
    epoch_id: u64,
    intent: BatchIntent,
    model_start_sesno: Option<i32>,
    applied_sesno: i32,
    file_latest_sesno: i32,
) -> DiscoveredBatch {
    DiscoveredBatch {
        project: "StressProj".into(),
        dbnum,
        db_type: db_type.into(),
        phase: DataPhase::of_db_type(db_type),
        epoch_id,
        intent,
        model_start_sesno,
        path: PathBuf::from(format!("StressProj/ams000/ams{dbnum}_0001")),
        file_name: format!("ams{dbnum}_0001"),
        applied_sesno,
        file_latest_sesno,
        previous_observed_sesno: applied_sesno,
        first_pending_sesno_time: None,
        file_latest_sesno_time: None,
        reinit_requested: intent == BatchIntent::Reinitialize,
        regen_roots: Vec::new(),
        catalogue_stamps: BTreeMap::new(),
    }
}

#[test]
fn stress_massive_same_dbnum_burst_coalescing() {
    let started = Instant::now();
    let plane = BatchControlPlane::new(ControlPlaneConfig {
        startup_autorun: true,
        ..Default::default()
    });
    plane.mark_data_ready_without_manifest();

    const DB_COUNT: u32 = 64;
    const SESSIONS_PER_DB: i32 = 400;
    let mut next_id = 0usize;
    let mut make_id = || {
        next_id += 1;
        format!("stress-burst-{next_id}")
    };

    let mut applied: BTreeMap<u32, i32> = (8000..8000 + DB_COUNT).map(|db| (db, 0)).collect();
    let mut metrics = StressMetrics::default();
    let mut expected_roots: BTreeMap<u32, BTreeSet<String>> = BTreeMap::new();
    let mut expected_stamps: BTreeMap<u32, BTreeMap<u32, u32>> = BTreeMap::new();
    let mut executed_roots: BTreeMap<u32, BTreeSet<String>> = BTreeMap::new();
    let mut executed_stamps: BTreeMap<u32, BTreeMap<u32, u32>> = BTreeMap::new();
    let mut running: BTreeMap<u32, FrozenBatch> = BTreeMap::new();

    for wave in 0..8i32 {
        let wave_end = (wave + 1) * 50;
        for sesno in (wave * 50 + 1)..=wave_end {
            for offset in 0..DB_COUNT {
                let dbnum = 8000 + offset;
                let cur_applied = applied[&dbnum];
                let mut found = make_batch(
                    dbnum,
                    "DESI",
                    0,
                    BatchIntent::ApplyWindow,
                    None,
                    cur_applied,
                    sesno,
                );
                if sesno % 25 == 0 {
                    let refno = format!("24384/{dbnum}_{sesno}");
                    found.regen_roots.push(RegenRoot {
                        refno: refno.clone(),
                        noun: "EQUI".into(),
                    });
                    expected_roots.entry(dbnum).or_default().insert(refno);
                }
                if sesno % 40 == 0 {
                    let cata_db = 5050 + (offset % 4);
                    let cata_ses = sesno as u32 + offset;
                    found.catalogue_stamps.insert(cata_db, cata_ses);
                    let entry = expected_stamps
                        .entry(dbnum)
                        .or_default()
                        .entry(cata_db)
                        .or_insert(0);
                    *entry = (*entry).max(cata_ses);
                }
                let _ = plane.enqueue(&found, false, "2026-12-07T18:00:00+08:00", &mut make_id);
                metrics.enqueued_events += 1;

                if sesno % 45 == 0 {
                    let _ = plane.tag_node_origin(
                        dbnum,
                        NodeOrigin {
                            refno: format!("24384/{dbnum}"),
                            requested_at: "2026-12-07T18:00:00+08:00".into(),
                            prerequisites: Vec::new(),
                        },
                    );
                }
            }

            if sesno % 17 == 0 {
                let (outcome, _) = plane.next_dispatch(running.is_empty(), &LinkGateState::Open, |_| false);
                if let DispatchOutcome::Frozen { job, .. } = outcome {
                    metrics.dispatched_batches += 1;
                    running.insert(job.dbnum, job);
                }
            }
            if sesno % 23 == 0 {
                let active_dbs: Vec<u32> = running.keys().copied().collect();
                for dbnum in active_dbs {
                    if let Some(job) = running.get_mut(&dbnum) {
                        let (absorbed, _) = plane.record_frozen_end(dbnum, sesno, None);
                        if !absorbed.is_empty() {
                            metrics.absorbed_count += 1;
                        }
                        job.apply_frozen_end(sesno, &absorbed);
                    }
                }
            }
            metrics.observe_queue(&plane);
        }

        if wave % 2 == 1 {
            for offset in 0..DB_COUNT {
                let dbnum = 8000 + offset;
                let refno = format!("24384/{dbnum}_wave_{wave}");
                let mut model_only = make_batch(
                    dbnum,
                    "DESI",
                    0,
                    BatchIntent::ModelOnly,
                    Some(wave_end),
                    applied[&dbnum],
                    wave_end,
                );
                model_only.regen_roots.push(RegenRoot {
                    refno: refno.clone(),
                    noun: "PIPE".into(),
                });
                expected_roots.entry(dbnum).or_default().insert(refno);
                let _ = plane.enqueue(&model_only, false, "2026-12-07T18:00:00+08:00", &mut make_id);
                metrics.enqueued_events += 1;
            }
        }

        let to_finish: Vec<u32> = running.keys().take((DB_COUNT / 2) as usize).copied().collect();
        for dbnum in to_finish {
            if let Some(job) = running.remove(&dbnum) {
                for r in &job.regen_roots {
                    executed_roots.entry(dbnum).or_default().insert(r.refno.clone());
                }
                for (&c_db, &c_ses) in &job.catalogue_stamps {
                    let entry = executed_stamps.entry(dbnum).or_default().entry(c_db).or_insert(0);
                    *entry = (*entry).max(c_ses);
                }
                if job.end_sesno > applied[&dbnum] {
                    applied.insert(dbnum, job.end_sesno);
                }
                plane.finish(dbnum);
                metrics.completed_batches += 1;
            }
        }
        assert_control_plane_invariants(&plane);
    }

    loop {
        if let Some(dbnum) = running.keys().next().copied() {
            let mut job = running.remove(&dbnum).unwrap();
            let (absorbed, _) = plane.record_frozen_end(dbnum, SESSIONS_PER_DB, None);
            if !absorbed.is_empty() {
                metrics.absorbed_count += 1;
            }
            job.apply_frozen_end(SESSIONS_PER_DB, &absorbed);
            for r in &job.regen_roots {
                executed_roots.entry(dbnum).or_default().insert(r.refno.clone());
            }
            for (&c_db, &c_ses) in &job.catalogue_stamps {
                let entry = executed_stamps.entry(dbnum).or_default().entry(c_db).or_insert(0);
                *entry = (*entry).max(c_ses);
            }
            applied.insert(dbnum, job.end_sesno.max(applied[&dbnum]));
            plane.finish(dbnum);
            metrics.completed_batches += 1;
            continue;
        }
        let (outcome, _) = plane.next_dispatch(true, &LinkGateState::Open, |_| false);
        match outcome {
            DispatchOutcome::Frozen { job, .. } => {
                metrics.dispatched_batches += 1;
                running.insert(job.dbnum, job);
            }
            DispatchOutcome::Idle => break,
            DispatchOutcome::HeadNeedsExclusive => unreachable!("no exclusive filter supplied"),
        }
    }

    assert_control_plane_invariants(&plane);
    assert!(plane.snapshot().is_empty(), "all batches must drain");
    for offset in 0..DB_COUNT {
        let dbnum = 8000 + offset;
        assert_eq!(applied[&dbnum], SESSIONS_PER_DB, "dbnum {dbnum} watermark converged");
        assert_eq!(
            executed_roots.get(&dbnum),
            expected_roots.get(&dbnum),
            "dbnum {dbnum} regen_roots lost during coalescing"
        );
        assert_eq!(
            executed_stamps.get(&dbnum),
            expected_stamps.get(&dbnum),
            "dbnum {dbnum} catalogue_stamps lost during coalescing"
        );
    }
    let compression_ratio =
        1.0 - (metrics.dispatched_batches as f64 / metrics.enqueued_events as f64);
    assert!(
        metrics.dispatched_batches <= (DB_COUNT as usize) * 8,
        "expected strong coalescing, dispatched {} from {} enqueues",
        metrics.dispatched_batches,
        metrics.enqueued_events
    );
    assert!(
        compression_ratio > 0.95,
        "compression ratio {compression_ratio:.4} below 0.95"
    );
    assert!(metrics.max_per_dbnum_rows <= 2);

    println!(
        "[stress_massive_same_dbnum_burst_coalescing] enqueued={} dispatched={} absorbed={} completed={} max_queue={} max_per_db={} compression={:.2}% elapsed_ms={}",
        metrics.enqueued_events,
        metrics.dispatched_batches,
        metrics.absorbed_count,
        metrics.completed_batches,
        metrics.max_queue_len,
        metrics.max_per_dbnum_rows,
        compression_ratio * 100.0,
        started.elapsed().as_millis()
    );
}

#[test]
fn stress_freeze_point_coalescing_and_epoch_barrier_storm() {
    let started = Instant::now();
    let plane = BatchControlPlane::new(ControlPlaneConfig {
        startup_autorun: true,
        ..Default::default()
    });

    let mut next_id = 0usize;
    let mut make_id = || {
        next_id += 1;
        format!("epoch-storm-{next_id}")
    };

    let dbs: Vec<(u32, &str, DataPhase)> = (0..32)
        .map(|i| {
            let dbnum = 8100 + i;
            if i < 4 {
                (dbnum, "SYST", DataPhase::Meta)
            } else if i < 12 {
                (dbnum, "CATA", DataPhase::Catalogue)
            } else {
                (dbnum, "DESI", DataPhase::Design)
            }
        })
        .collect();

    let mut applied: BTreeMap<u32, i32> = dbs.iter().map(|&(d, _, _)| (d, 10)).collect();
    let mut ops = 0usize;
    let mut absorbed_total = 0usize;
    let mut retired_total = 0usize;

    for epoch_round in 1..=40u64 {
        let epoch_id = plane.begin_discovery();
        let _ = plane.adopt_stale_rows(epoch_id);

        for &(dbnum, db_type, _) in &dbs {
            let base = applied[&dbnum];
            let target = base + ((epoch_round % 5) as i32) + 2;
            let mut found = make_batch(dbnum, db_type, epoch_id, BatchIntent::ApplyWindow, None, base, target);
            found.regen_roots.push(RegenRoot {
                refno: format!("24384/{dbnum}_{epoch_round}"),
                noun: "BOX".into(),
            });
            found.catalogue_stamps.insert(5052, (epoch_round * 10) as u32);
            let _ = plane.enqueue(&found, false, "2026-12-07T18:00:00+08:00", &mut make_id);
            ops += 1;
        }
        let installed = plane.install_manifest(
            epoch_id,
            dbs.iter().map(|&(_, _, p)| p),
            false,
            Vec::<PhaseBlocker>::new(),
        );
        assert!(installed, "epoch {epoch_id} manifest must install cleanly");

        let mut active_epoch_phases: BTreeMap<u32, (FrozenBatch, DataPhase)> = BTreeMap::new();
        let mut cur_epoch = epoch_id;
        let mut tested_reinit_guard = false;
        loop {
            let (outcome, _) = plane.next_dispatch(
                active_epoch_phases.is_empty(),
                &LinkGateState::Open,
                |b| b.phase == DataPhase::Meta,
            );
            let DispatchOutcome::Frozen { mut job, .. } = outcome else {
                let remaining = plane.snapshot();
                if remaining.is_empty() {
                    break;
                }
                cur_epoch = plane.begin_discovery();
                let _ = plane.adopt_stale_rows(cur_epoch);
                let _ = plane.install_manifest(
                    cur_epoch,
                    remaining.iter().map(|r| DataPhase::of_db_type(&r.db_type)),
                    false,
                    Vec::<PhaseBlocker>::new(),
                );
                continue;
            };
            ops += 1;
            let snapshot = plane.initialization_snapshot();
            if job.epoch_id == snapshot.epoch_id && job.phase == DataPhase::Design {
                assert!(
                    plane.allows_phase(DataPhase::Design, job.epoch_id),
                    "design batch dispatched while active epoch disallowed Design phase"
                );
                assert!(
                    snapshot
                        .phases
                        .get("meta")
                        .is_none_or(|c| c.pending == 0 && c.running == 0),
                    "design batch dispatched while active epoch still had pending/running meta"
                );
                assert!(
                    snapshot
                        .phases
                        .get("catalogue")
                        .is_none_or(|c| c.pending == 0 && c.running == 0),
                    "design batch dispatched while active epoch still had pending/running catalogue"
                );
            }

            let next_end = job.end_sesno + 3;
            let mut followup = make_batch(
                job.dbnum,
                &job.db_type,
                cur_epoch,
                BatchIntent::ApplyWindow,
                None,
                applied[&job.dbnum],
                next_end,
            );
            followup.regen_roots.push(RegenRoot {
                refno: format!("24384/{}_followup_{epoch_round}", job.dbnum),
                noun: "EQUI".into(),
            });
            followup.catalogue_stamps.insert(5053, (epoch_round * 10 + 1) as u32);
            let _ = plane.enqueue(&followup, false, "2026-12-07T18:00:00+08:00", &mut make_id);
            ops += 1;

            let (absorbed, _) = plane.record_frozen_end(job.dbnum, next_end, None);
            ops += 1;
            if !absorbed.is_empty() {
                absorbed_total += 1;
            }
            job.apply_frozen_end(next_end, &absorbed);
            applied.insert(job.dbnum, job.end_sesno.max(applied[&job.dbnum]));
            let phase = job.phase;
            active_epoch_phases.insert(job.dbnum, (job, phase));

            if epoch_round % 10 == 0 && job_is_desi(phase) && !tested_reinit_guard {
                tested_reinit_guard = true;
                let dbnum = active_epoch_phases.keys().next().copied().unwrap();
                let mut reinit = make_batch(
                    dbnum,
                    "DESI",
                    cur_epoch,
                    BatchIntent::Reinitialize,
                    Some(0),
                    applied[&dbnum],
                    applied[&dbnum],
                );
                reinit.catalogue_stamps.insert(5059, 999);
                let _ = plane.enqueue(&reinit, false, "2026-12-07T18:00:00+08:00", &mut make_id);
                let _ = plane.record_frozen_end(dbnum, applied[&dbnum] + 10, None);
                assert!(
                    plane
                        .snapshot()
                        .iter()
                        .any(|r| r.dbnum == dbnum && r.state == "queued" && r.intent == "reinitialize"),
                    "record_frozen_end must never absorb a queued reinitialize row"
                );
                ops += 2;
            }

            for finish_db in active_epoch_phases.keys().copied().collect::<Vec<_>>() {
                let _ = active_epoch_phases.remove(&finish_db);
                plane.finish(finish_db);
                ops += 1;
            }
        }

        let extra_db = 8115u32;
        let cur = applied[&extra_db];
        let stale = make_batch(extra_db, "DESI", epoch_id, BatchIntent::ApplyWindow, None, cur - 1, cur);
        let enq = plane.enqueue(&stale, false, "2026-12-07T18:00:00+08:00", &mut make_id);
        let retired = plane.retire_covered_window(
            &enq.0.info.task_id,
            &AppliedWatermark {
                dbnum: extra_db,
                initialized: true,
                owner_project: "StressProj".into(),
                db_type: "DESI".into(),
                file_path: format!("StressProj/ams000/ams{extra_db}_0001"),
                applied_sesno: cur,
            },
        );
        if retired.0 {
            retired_total += 1;
        }
        ops += 2;
        assert_control_plane_invariants(&plane);
    }

    let mut redisco = 0usize;
    loop {
        plane.arm_phase();
        let (outcome, _) = plane.next_dispatch(true, &LinkGateState::Open, |_| false);
        let DispatchOutcome::Frozen { job, .. } = outcome else {
            let remaining = plane.snapshot();
            if remaining.is_empty() {
                break;
            }
            redisco += 1;
            assert!(redisco <= 32, "epoch barrier drain stuck with {remaining:?}");
            let drain_epoch = plane.begin_discovery();
            let _ = plane.adopt_stale_rows(drain_epoch);
            let _ = plane.install_manifest(
                drain_epoch,
                remaining.iter().map(|r| DataPhase::of_db_type(&r.db_type)),
                false,
                Vec::<PhaseBlocker>::new(),
            );
            continue;
        };
        plane.finish(job.dbnum);
    }
    assert!(plane.snapshot().is_empty());
    assert!(ops >= 4000, "expected >=4000 storm ops, ran {ops}");
    assert!(absorbed_total > 500, "expected heavy freeze-point absorption, got {absorbed_total}");
    println!(
        "[stress_freeze_point_coalescing_and_epoch_barrier_storm] ops={ops} absorbed={absorbed_total} retired={retired_total} elapsed_ms={}",
        started.elapsed().as_millis()
    );
}

fn job_is_desi(phase: DataPhase) -> bool {
    phase == DataPhase::Design
}

#[test]
fn stress_fault_park_revival_and_reinit_priority_storm() {
    let started = Instant::now();
    let plane = BatchControlPlane::new(ControlPlaneConfig {
        startup_autorun: true,
        ..Default::default()
    });
    plane.mark_data_ready_without_manifest();

    let mut next_id = 0usize;
    let mut make_id = || {
        next_id += 1;
        format!("fault-storm-{next_id}")
    };

    let faulty_dbs: Vec<u32> = (8200..8220).collect();
    let healthy_dbs: Vec<u32> = (8220..8240).collect();
    let now = Instant::now();

    for &dbnum in &faulty_dbs {
        let (streak, _) = plane.record_batch_failure(
            dbnum,
            100,
            "simulated parse failure",
            ParkCause::DataBatch,
            DataPhase::Design,
            now,
            "2026-12-07T18:00:00+08:00",
        );
        assert_eq!(streak, 1);
        assert!(plane.batch_failure_parked(dbnum, 100).is_some());
        assert!(plane.is_batch_failure_blocked_for_end(dbnum, 100, now));
    }

    let mut healthy_completed = 0usize;
    for round in 1..=50i32 {
        for &dbnum in &healthy_dbs {
            let found = make_batch(dbnum, "DESI", 0, BatchIntent::ApplyWindow, None, round - 1, round);
            let _ = plane.enqueue(&found, false, "2026-12-07T18:00:00+08:00", &mut make_id);
        }
        for &dbnum in &faulty_dbs {
            assert!(
                plane.is_batch_failure_blocked_for_end(dbnum, 100, now),
                "faulty db {dbnum} park gate closed early at round {round}"
            );
        }
        loop {
            let (outcome, _) = plane.next_dispatch(true, &LinkGateState::Open, |_| false);
            let DispatchOutcome::Frozen { job, .. } = outcome else {
                break;
            };
            assert!(
                healthy_dbs.contains(&job.dbnum),
                "faulty parked db {} should not have been dispatched yet",
                job.dbnum
            );
            plane.finish(job.dbnum);
            healthy_completed += 1;
        }
    }
    assert_eq!(healthy_completed, 20 * 50);

    let mut expected_reinit_dbs = BTreeSet::new();
    for (idx, &dbnum) in faulty_dbs.iter().enumerate() {
        assert!(
            !plane.is_batch_failure_blocked_for_end(dbnum, 101, now),
            "newer session end_sesno=101 must bypass stale park on end=100"
        );
        if idx % 2 == 0 {
            let found = make_batch(dbnum, "DESI", 0, BatchIntent::ApplyWindow, None, 99, 101);
            let _ = plane.enqueue(&found, false, "2026-12-07T18:00:00+08:00", &mut make_id);
        } else {
            let apply_first = make_batch(dbnum, "DESI", 0, BatchIntent::ApplyWindow, None, 99, 101);
            let _ = plane.enqueue(&apply_first, false, "2026-12-07T18:00:00+08:00", &mut make_id);
            let reinit = make_batch(dbnum, "DESI", 0, BatchIntent::Reinitialize, Some(0), 99, 101);
            let _ = plane.enqueue(&reinit, false, "2026-12-07T18:00:00+08:00", &mut make_id);
            let queued: Vec<_> = plane
                .snapshot()
                .into_iter()
                .filter(|r| r.dbnum == dbnum && r.state == "queued")
                .collect();
            assert_eq!(queued.len(), 1);
            assert_eq!(queued[0].intent, "reinitialize");
            expected_reinit_dbs.insert(dbnum);
        }
        plane.reset_batch_failure(dbnum);
        assert!(plane.batch_failure_parked(dbnum, 100).is_none());
        assert!(plane.batch_failure_parked(dbnum, 101).is_none());
    }

    let mut revived = 0usize;
    while let (DispatchOutcome::Frozen { job, .. }, _) =
        plane.next_dispatch(true, &LinkGateState::Open, |_| false)
    {
        assert!(faulty_dbs.contains(&job.dbnum));
        if expected_reinit_dbs.contains(&job.dbnum) {
            assert_eq!(job.intent, BatchIntent::Reinitialize);
        } else {
            assert_eq!(job.intent, BatchIntent::ApplyWindow);
        }
        plane.finish(job.dbnum);
        revived += 1;
    }
    assert_eq!(revived, faulty_dbs.len());
    assert!(plane.snapshot().is_empty());
    assert_control_plane_invariants(&plane);

    println!(
        "[stress_fault_park_revival_and_reinit_priority_storm] healthy_completed={healthy_completed} revived={revived} elapsed_ms={}",
        started.elapsed().as_millis()
    );
}

#[test]
fn stress_randomized_deterministic_model_fuzz() {
    let started = Instant::now();
    let plane = BatchControlPlane::new(ControlPlaneConfig {
        startup_autorun: true,
        ..Default::default()
    });
    plane.mark_data_ready_without_manifest();

    let mut rng = SplitMix64(0x2026_1207_CAFE_BABE);
    let mut next_id = 0usize;
    let mut make_id = || {
        next_id += 1;
        format!("fuzz-{next_id}")
    };

    const FUZZ_DBS: &[u32] = &[
        8300, 8301, 8302, 8303, 8304, 8305, 8306, 8307, 8308, 8309, 8310, 8311,
    ];
    let db_type_of = |dbnum: u32| match dbnum % 3 {
        0 => "SYST",
        1 => "CATA",
        _ => "DESI",
    };
    let mut applied: BTreeMap<u32, i32> = FUZZ_DBS.iter().map(|&d| (d, 10)).collect();
    let mut file_latest: BTreeMap<u32, i32> = FUZZ_DBS.iter().map(|&d| (d, 10)).collect();
    let mut epoch = 0u64;

    for step in 0..10_000usize {
        let choice = rng.next_usize(100);
        let dbnum = FUZZ_DBS[rng.next_usize(FUZZ_DBS.len())];
        let db_type = db_type_of(dbnum);
        if choice < 45 {
            let cur_applied = applied[&dbnum];
            let next_latest = if rng.next_usize(5) == 0 {
                file_latest[&dbnum]
            } else {
                let v = file_latest[&dbnum] + 1 + rng.next_usize(4) as i32;
                file_latest.insert(dbnum, v);
                v
            };
            let intent = match rng.next_usize(10) {
                0 => BatchIntent::Reinitialize,
                1..=2 => BatchIntent::ModelOnly,
                _ => BatchIntent::ApplyWindow,
            };
            let model_start = match intent {
                BatchIntent::Reinitialize => Some(0),
                BatchIntent::ModelOnly => Some(if rng.next_usize(2) == 0 { 0 } else { cur_applied }),
                BatchIntent::ApplyWindow => None,
            };
            let mut batch = make_batch(dbnum, db_type, epoch, intent, model_start, cur_applied, next_latest);
            if rng.next_usize(3) == 0 {
                batch.regen_roots.push(RegenRoot {
                    refno: format!("24384/{step}"),
                    noun: "EQUI".into(),
                });
            }
            if rng.next_usize(4) == 0 {
                batch.catalogue_stamps.insert(5052, (step % 500 + 1) as u32);
            }
            let hold = rng.next_usize(12) == 0;
            let _ = plane.enqueue(&batch, hold, "2026-12-07T18:00:00+08:00", &mut make_id);
        } else if choice < 65 {
            let (outcome, _) = plane.next_dispatch(
                plane.running_data_dbnums().is_empty(),
                &LinkGateState::Open,
                |b| b.intent == BatchIntent::Reinitialize,
            );
            if let DispatchOutcome::Frozen { job, .. } = outcome {
                let _ = plane.record_frozen_end(job.dbnum, job.end_sesno, None);
            }
        } else if choice < 78 {
            let running = plane.running_data_dbnums();
            if let Some(&r_db) = running.iter().next() {
                let cur_latest = file_latest[&r_db];
                let _ = plane.record_frozen_end(r_db, cur_latest, None);
            }
        } else if choice < 90 {
            let running = plane.running_data_dbnums();
            if let Some(&r_db) = running.iter().next() {
                if let Some(row) = plane
                    .snapshot()
                    .into_iter()
                    .find(|r| r.dbnum == r_db && r.state == "running")
                {
                    if row.end_sesno > applied[&r_db] {
                        applied.insert(r_db, row.end_sesno);
                    }
                }
                plane.finish(r_db);
            }
        } else if choice < 95 {
            let paused = rng.next_usize(2) == 0;
            let _ = plane.set_paused_in_memory(paused);
        } else {
            epoch = plane.begin_discovery();
            let _ = plane.adopt_stale_rows(epoch);
            let _ = plane.install_manifest(
                epoch,
                [DataPhase::Meta, DataPhase::Catalogue, DataPhase::Design],
                false,
                Vec::<PhaseBlocker>::new(),
            );
        }
        assert_control_plane_invariants(&plane);
    }

    let _ = plane.resume();
    for dbnum in FUZZ_DBS {
        let latest = file_latest[dbnum];
        let reset = make_batch(*dbnum, db_type_of(*dbnum), 0, BatchIntent::ApplyWindow, None, applied[dbnum], latest);
        let _ = plane.enqueue(&reset, false, "2026-12-07T18:00:00+08:00", &mut make_id);
    }
    // Match the worker: epoch-zero triggers release holds, then every phase transition
    // needs another discovery before the next phase can run.
    let rescan = || {
        let epoch = plane.begin_discovery();
        let _ = plane.install_manifest(epoch, [], false, []);
        let _ = plane.adopt_stale_rows(epoch);
    };
    rescan();
    let mut rescans = 0;
    let mut drained = 0usize;
    while drained < 500 {
        for r_db in plane.running_data_dbnums() {
            plane.finish(r_db);
            drained += 1;
        }
        let (outcome, _) = plane.next_dispatch(true, &LinkGateState::Open, |_| false);
        match outcome {
            DispatchOutcome::Frozen { job, .. } => {
                plane.finish(job.dbnum);
                drained += 1;
            }
            DispatchOutcome::Idle if plane.take_rescan_requested() => {
                rescans += 1;
                assert!(rescans <= 3, "the three phases must make progress");
                rescan();
            }
            DispatchOutcome::Idle => break,
            DispatchOutcome::HeadNeedsExclusive => unreachable!(),
        }
    }
    assert_control_plane_invariants(&plane);
    assert!(plane.snapshot().is_empty(), "fuzzed queue must drain completely: {:?}", plane.snapshot());

    println!(
        "[stress_randomized_deterministic_model_fuzz] steps=10000 drained={drained} elapsed_ms={}",
        started.elapsed().as_millis()
    );
}
