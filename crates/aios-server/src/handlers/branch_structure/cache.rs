//! 同一版项目的查询准备和网格按空间快照共享。互斥锁内只交换 Arc。
use super::*;
use rayon::prelude::*;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
const MAX_BYTES: usize = 256 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(120);
pub(super) struct Prepared {
    pub work: Vec<Work>,
    pub skipped: Vec<String>,
    pub warnings: Vec<String>,
    pub truncated: bool,
    pub sessions: Session,
}
pub(super) struct Work {
    pub segment: Segment,
    pub source: Vec<LeafMesh>,
    pub targets: Vec<Target>,
    pub bounds: Bounds,
}
pub(super) struct Geometry {
    pub leaves: Vec<LeafMesh>,
    pub projection: std::sync::OnceLock<mesh::branch_slab::Projection>,
}
enum Value {
    Plan(Arc<Prepared>),
    Target(Arc<Geometry>),
}
struct Entry {
    value: Value,
    bytes: usize,
    last: Instant,
}
#[derive(Default)]
struct Pool {
    items: HashMap<(String, u64), Entry>,
    bytes: usize,
}
static CACHE: LazyLock<Mutex<Pool>> = LazyLock::new(Default::default);
fn weight(leaves: &[LeafMesh]) -> usize {
    // 含世界顶点、三角形、加速树和投影，按顶点不共享的最坏情况预留空间。
    leaves
        .iter()
        .map(|l| 1024 + l.mesh.vertices().len() * 32 + l.triangle_count() * 512)
        .sum()
}
impl Pool {
    fn prune(&mut self, now: Instant) {
        self.items
            .retain(|_, e| now.saturating_duration_since(e.last) < TTL);
        self.bytes = self.items.values().map(|e| e.bytes).sum();
    }
    fn insert(&mut self, key: (String, u64), value: Value, bytes: usize) {
        let now = Instant::now();
        if bytes > MAX_BYTES {
            return;
        }
        if let Some(e) = self.items.remove(&key) {
            self.bytes -= e.bytes
        }
        while self.bytes + bytes > MAX_BYTES {
            let Some(k) = self
                .items
                .iter()
                .min_by_key(|(_, e)| e.last)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(e) = self.items.remove(&k) {
                self.bytes -= e.bytes
            }
        }
        self.bytes += bytes;
        self.items.insert(
            key,
            Entry {
                value,
                bytes,
                last: now,
            },
        );
    }
    fn get(&mut self, snapshot: &str, id: u64) -> Option<&Value> {
        let e = self.items.get_mut(&(snapshot.to_string(), id))?;
        if e.last.elapsed() >= TTL {
            return None;
        }
        e.last = Instant::now();
        Some(&e.value)
    }
}
fn pool() -> std::sync::MutexGuard<'static, Pool> {
    CACHE.lock().unwrap_or_else(|e| e.into_inner())
}
pub(super) fn retained_bytes() -> usize {
    pool().bytes
}
pub(super) fn lookup(snapshot: &str) -> Option<Arc<Prepared>> {
    let mut p = pool();
    p.prune(Instant::now());
    match p.get(snapshot, 0)? {
        Value::Plan(v) => Some(v.clone()),
        _ => None,
    }
}
pub(super) fn save(snapshot: &str, v: Arc<Prepared>) {
    let bytes = 2048
        + v.sessions.len() * 64
        + v.skipped
            .iter()
            .chain(&v.warnings)
            .map(|m| m.len() + 64)
            .sum::<usize>()
        + v.work
            .iter()
            .map(|w| {
                1024 + weight(&w.source)
                    + w.targets
                        .iter()
                        .map(|t| {
                            std::mem::size_of::<Target>()
                                + t.noun.len()
                                + t.basis.site.as_ref().map_or(0, String::len)
                                + t.basis.zone.as_ref().map_or(0, String::len)
                                + 144
                        })
                        .sum::<usize>()
            })
            .sum::<usize>();
    if !v.truncated && v.work.iter().all(|w| w.segment.warnings.is_empty()) {
        pool().insert((snapshot.to_owned(), 0), Value::Plan(v), bytes)
    }
}
#[derive(Default, Serialize)]
pub(super) struct Stats {
    pub prepared_hit: bool,
    pub target_hits: usize,
    pub target_loads: usize,
    pub database_batches: usize,
    pub pairs: usize,
    pub pruned: usize,
    pub candidate_count: usize,
    pub retained_bytes: usize,
}
struct State {
    segment: Segment,
    rank: Ranked,
    cursor: usize,
    todo: Vec<usize>,
}
pub(super) async fn batch(
    plan: Arc<Prepared>,
    attrs: Attrs,
    key: &str,
    from: usize,
    end: usize,
    radius: f32,
    stats: &mut Stats,
) -> Result<(Vec<Segment>, bool), SpatialApiError> {
    let mut states: Vec<_> = plan.work[from..end]
        .iter()
        .map(|w| {
            stats.candidate_count += w.targets.len();
            State {
                segment: w.segment.clone(),
                rank: Ranked::default(),
                cursor: 0,
                todo: Vec::new(),
            }
        })
        .collect();
    let mut truncated = false;
    let mut visited = HashSet::new();
    let mut failed = HashMap::<Id, String>::new();
    loop {
        let mut pending = Vec::new();
        let mut loaded = HashMap::<Id, Arc<Geometry>>::new();
        let mut queued = HashSet::new();
        for (i, s) in states.iter_mut().enumerate() {
            let w = &plan.work[i + from];
            if w.source.is_empty() {
                continue;
            }
            s.todo.clear();
            // 小窗口批读。每轮用上轮最优值剪枝，避免为了并行把半径内所有墙板读进来。
            while s.cursor < w.targets.len() && s.todo.len() < 4 {
                let index = s.cursor;
                s.cursor += 1;
                let t = &w.targets[index];
                if mesh::aabb_min_distance(&w.bounds, &t.bounds)
                    > s.rank.threshold(t, radius) + mesh::ERROR_BOUND_MM
                {
                    stats.pruned += 1;
                    continue;
                }
                if !visited.contains(&t.id) && visited.len() >= LIMIT {
                    truncated = true;
                    s.segment.warnings.push("候选超限，请缩小半径".into());
                    s.cursor = w.targets.len();
                    break;
                }
                visited.insert(t.id);
                s.todo.push(index);
                if !queued.insert(t.id) || failed.contains_key(&t.id) {
                    continue;
                }
                if let Some(Value::Target(v)) = pool().get(key, t.id.0) {
                    loaded.insert(t.id, v.clone());
                    stats.target_hits += 1
                } else {
                    pending.push(t.id)
                }
            }
        }
        if states.iter().all(|s| s.todo.is_empty()) {
            break;
        }
        if !pending.is_empty() {
            stats.target_loads += pending.len();
            stats.database_batches += 1;
            let rows = mesh::fetch_leaf_batch(&aios_core::SUL_DB, &pending).await;
            let mut chunks = Vec::new();
            match rows {
                Ok(rows) => chunks.extend(pending.into_iter().zip(rows)),
                Err(_) => {
                    for r in pending {
                        stats.database_batches += 1;
                        match mesh::fetch_leaf_rows(&aios_core::SUL_DB, r).await {
                            Ok(rows) => chunks.push((r, rows)),
                            Err(_) => {
                                failed.insert(r, "目标网格记录读取失败".into());
                            }
                        }
                    }
                }
            }
            let a = attrs.clone();
            let p = plan.clone();
            let built = tokio::task::spawn_blocking(move || {
                chunks
                    .into_par_iter()
                    .map(|(id, rows)| {
                        (
                            id,
                            load(&rows, a.as_ref(), &p.sessions).map(|leaves| {
                                Arc::new(Geometry {
                                    leaves,
                                    projection: Default::default(),
                                })
                            }),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .map_err(task_error)?;
            for (id, result) in built {
                match result {
                    Ok(v) => {
                        pool().insert(
                            (key.to_string(), id.0),
                            Value::Target(v.clone()),
                            weight(&v.leaves) + 512,
                        );
                        loaded.insert(id, v);
                    }
                    Err(e) => {
                        failed.insert(id, e);
                    }
                }
            }
        }
        let p = plan.clone();
        let solved = tokio::task::spawn_blocking(move || {
            let pairs = states
                .par_iter_mut()
                .enumerate()
                .map(|(i, s)| {
                    let w = &p.work[from + i];
                    let mut count = 0;
                    for index in &s.todo {
                        let t = &w.targets[*index];
                        if mesh::aabb_min_distance(&w.bounds, &t.bounds)
                            > s.rank.threshold(t, radius) + mesh::ERROR_BOUND_MM
                        {
                            continue;
                        }
                        if let Some(e) = failed.get(&t.id) {
                            s.segment.warnings.push(format!("{} {e}", t.id));
                            continue;
                        }
                        let v = &loaded[&t.id];
                        count += 1;
                        solve(
                            &w.source,
                            &v.leaves,
                            t,
                            radius,
                            &mut s.rank,
                            &mut s.segment.warnings,
                            Some(&v.projection),
                        );
                    }
                    count
                })
                .sum::<usize>();
            (states, failed, pairs)
        })
        .await
        .map_err(task_error)?;
        (states, failed) = (solved.0, solved.1);
        stats.pairs += solved.2;
    }
    stats.pruned = stats.candidate_count.saturating_sub(stats.pairs);
    stats.retained_bytes = pool().bytes;
    Ok((
        states
            .into_iter()
            .map(|mut s| {
                s.segment.readings = s.rank.finish();
                s.segment
            })
            .collect(),
        truncated,
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn value() -> Value {
        Value::Target(Arc::new(Geometry {
            leaves: vec![],
            projection: Default::default(),
        }))
    }
    #[test]
    fn project_version_expiry_and_budget() {
        let mut p = Pool::default();
        p.insert(("A".into(), 7), value(), 50);
        assert!(p.get("B", 7).is_none());
        p.insert(("B".into(), 7), value(), MAX_BYTES);
        assert!(p.get("A", 7).is_none());
        assert!(p.get("B", 7).is_some());
        p.prune(Instant::now() + TTL);
        assert_eq!(p.bytes, 0);
    }
}
