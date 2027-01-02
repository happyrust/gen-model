use super::{
    Archive, blocking,
    engine::literal,
    scheduler::{Job, State, checked_stop},
    store::{Generation, stage_meshes, unique},
};
use aios_database::{
    e3d_direct::element_attributes::ElementAttributeService,
    history::archive_capture::{self, Source},
    store_ops::dbnum_state,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone, Copy)]
pub(super) enum Mode<'a> {
    Online(&'a Job),
    Export { bounded: bool },
}

impl Archive {
    pub(super) async fn capture_range(
        self: &Arc<Self>,
        dbnum: u32,
        source: &Source,
        stop: usize,
        atts: &ElementAttributeService,
        selected: Option<&Generation>,
        mode: Mode<'_>,
    ) -> Result<()> {
        let (task, target) = match mode {
            Mode::Online(job) => (Some(job.id.clone()), job.target_generation.as_ref()),
            Mode::Export { .. } => (None, None),
        };
        let mut generation = target
            .cloned()
            .unwrap_or_else(|| format!("db{dbnum}-{}", unique()));
        let mut skip = 0;
        let mut prior = None;
        if let Some(old) = selected {
            let k = old.generation.clone();
            let chain = self.with_store(move |db| db.chain(&k)).await?;
            if matches!(mode, Mode::Export { bounded: true })
                && stop < chain.len()
                && source.sessions.starts_with(&chain)
            {
                bail!("指定保存早于已有归档终点，请查询已归档历史");
            }
            if can_append(old, &chain, source, stop) && {
                let key = old.generation.clone();
                let history = self.with_store(move |db| db.proofs(&key)).await?;
                let prefix = chain.clone();
                blocking(move || archive_capture::prefix_matches(dbnum, &prefix, &history)).await?
            } {
                let mut same = true;
                if old.source_revision != source.revision {
                    let stored_key = old.generation.clone();
                    let end = old.last_sesno;
                    let stored = self.with_store(move |db| db.load(&stored_key, end)).await?;
                    let now = archive_capture::capture(dbnum, end, atts).await?;
                    ensure!(now["revision"] == source.revision, "核对时源库变化，请重试");
                    same = equivalent_tail(&stored, &now);
                    prior = Some(stored);
                }
                if same && stop == chain.len() && old.source_revision != source.revision {
                    let generation = literal(&old.generation);
                    let rev = literal(&source.revision);
                    let job = task.clone();
                    self.with_store(move |db| {
                        if let Some(id) = job {db.running(&id)?;}
                        db.db.exec(&format!("UPDATE hist.source_generations SET source_revision={rev} WHERE generation={generation} AND current"))
                    }).await?;
                }
                if same {
                    generation = old.generation.clone();
                    skip = chain.len();
                }
            }
        }
        if skip == 0 {
            ensure!(
                target.is_none() || selected.is_none(),
                "归档来源已变化，不能续写旧任务"
            );
            prior = None;
        }
        if let Some(id) = task.clone() {
            let key = generation.clone();
            self.with_store(move |db| db.begin_capture(&id, &key, skip, stop))
                .await?;
        } else {
            println!(
                "库 {dbnum}，归档 {generation}，源链 {}，目标 {stop}，已完成 {skip}",
                source.sessions.len()
            );
        }
        if skip > 0 && prior.is_none() && skip < stop {
            let k = generation.clone();
            let last = source.sessions[skip - 1];
            prior = Some(self.with_store(move |db| db.load(&k, last)).await?);
        }
        let archive_root = self.root.clone();
        let mesh_dir = source.mesh_dir.clone();
        for (i, &n) in source.sessions[..stop].iter().enumerate().skip(skip) {
            if let Some(id) = &task
                && self.job(id.clone()).await?.state != State::Running
            {
                return Ok(());
            }
            super::store::check_capacity(&archive_root)?;
            let started = std::time::Instant::now();
            let frame = archive_capture::capture_after(dbnum, n, atts, prior.as_ref())
                .await
                .with_context(|| format!("库 {dbnum} 保存 {n} 采集失败"))?;
            ensure!(
                frame["revision"] == source.revision,
                "采集时源库变化，等待下一次重试"
            );
            let root = archive_root.clone();
            let dir = mesh_dir.clone();
            let (frame, mesh) = blocking(move || {
                let mesh = stage_meshes(&root, &dir, &frame)?;
                Ok((frame, mesh))
            })
            .await?;
            let captured = started.elapsed().as_millis();
            let mesh_count = mesh.len();
            if task.is_some() {
                let latest = dbnum_state::read_committed(dbnum)
                    .await?
                    .filter(|r| r.dbnum == dbnum)
                    .context("登记库已移除")?;
                ensure!(
                    checked_stop(&latest, source)? >= stop,
                    "已应用水位发生回退，停止归档"
                );
            }
            let job = task.clone();
            let key = generation.clone();
            let origin = source.generation.clone();
            let interval = self.interval;
            let frame = self
                .with_store(move |db| {
                    if let Some(id) = &job {
                        db.running(id)?;
                    }
                    db.put(&key, &origin, &frame, prior.as_ref(), &mesh, interval)?;
                    if let Some(id) = job {
                        let job = db
                            .jobs
                            .iter_mut()
                            .find(|j| j.id == id)
                            .context("已提交任务不存在")?;
                        job.done = i + 1;
                    }
                    Ok(frame)
                })
                .await?;
            if task.is_none() {
                let count = |k: &str| frame[k].as_array().map_or(0, Vec::len);
                println!(
                    "published {}/{} sesno={n} nodes={} units={} meshes={} changes={} capture_ms={} total_ms={}",
                    i + 1,
                    stop,
                    count("nodes"),
                    count("units"),
                    mesh_count,
                    count("changes"),
                    captured,
                    started.elapsed().as_millis()
                );
            }
            prior = Some(frame);
        }
        Ok(())
    }
}

fn can_append(g: &Generation, chain: &[u32], src: &Source, stop: usize) -> bool {
    !chain.is_empty()
        && chain.len() == g.sessions
        && chain.len() <= stop
        && src.generation == g.source_key
        && src.sessions.starts_with(chain)
}
fn equivalent_tail(a: &Value, b: &Value) -> bool {
    [
        "dbnum",
        "sesno",
        "previous",
        "session_time",
        "comment",
        "user",
        "nodes",
        "attributes",
        "changes",
        "meshes",
    ]
    .iter()
    .all(|k| a[*k] == b[*k])
        && a["units"]
            .as_array()
            .zip(b["units"].as_array())
            .is_some_and(|(x, y)| {
                x.len() == y.len()
                    && x.iter().zip(y).all(|(l, r)| {
                        l["unit_refno"] == r["unit_refno"]
                            && l["geometry"]["geometryKey"] == r["geometry"]["geometryKey"]
                    })
            })
}
