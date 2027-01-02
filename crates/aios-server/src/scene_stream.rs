//! Read-only, bounded snapshots of generated model records. No generation or backfill.
use crate::{
    ApiError, AppState,
    handlers::{self, ModelRecordsReq, ProjectReq, resolve_identity},
};
use axum::{Json, extract::State, http::header, response::IntoResponse};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_LEAF: usize = 512;
const LEAF_BYTES: u64 = 4 * 1024 * 1024;
const LIMIT: usize = 128 * 1024 * 1024;
const MAX_ROWS: usize = 250_000;
const MAX_BATCH: usize = 32;
const PACKET_LIMIT: usize = 32 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(300);
static NEXT: AtomicU64 = AtomicU64::new(0);
static SNAPSHOTS: Mutex<VecDeque<Arc<Snapshot>>> = Mutex::new(VecDeque::new());
static BUILD: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

#[derive(Deserialize)]
pub(crate) struct ManifestRequest {
    #[serde(flatten)]
    identity: ProjectReq,
    generation_root: String,
}

#[derive(Deserialize)]
pub(crate) struct BatchRequest {
    #[serde(flatten)]
    identity: ProjectReq,
    snapshot: String,
    tiles: Vec<usize>,
}

struct Snapshot {
    key: String,
    born: Instant,
    owner: [String; 3],
    epoch: u64,
    sessions: Value,
    parts: Vec<Vec<u8>>,
    bytes: usize,
}

struct Row {
    bounds: [f64; 6],
    cost: u64,
    count: usize,
    value: Value,
}

fn bad(message: &str) -> ApiError {
    ApiError::bad_request(message.to_owned())
}

fn bounds(item: &Value) -> Result<[f64; 6], ApiError> {
    let mut b = [0.; 6];
    for (i, x) in b.iter_mut().enumerate() {
        *x = item["world_aabb"][if i < 3 { "mins" } else { "maxs" }][i % 3]
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| bad("无效的世界包围盒"))?;
    }
    if (0..3).any(|i| b[i] > b[i + 3]) {
        return Err(bad("包围盒范围倒置"));
    }
    Ok(b)
}

fn union(rows: &[Row]) -> [f64; 6] {
    let mut b = rows[0].bounds;
    for r in rows.iter().skip(1) {
        for i in 0..3 {
            b[i] = b[i].min(r.bounds[i]);
            b[i + 3] = b[i + 3].max(r.bounds[i + 3]);
        }
    }
    b
}

// PSC1 uses a per-leaf dictionary of strings and object keys. Keep all model fields,
// including the segment ordinal, original f64 coordinates and unknown extensions.
#[derive(Default)]
struct Encoder {
    strings: HashMap<String, u32>,
    data: Vec<u8>,
}
fn word(data: &mut Vec<u8>, x: usize) {
    data.extend_from_slice(&(x as u32).to_le_bytes());
}
impl Encoder {
    fn symbol(&mut self, v: &str) {
        if let Some(id) = self.strings.get(v) {
            word(&mut self.data, *id as usize);
        } else {
            let id = self.strings.len() as u32;
            self.strings.insert(v.to_owned(), id);
            word(&mut self.data, id as usize);
            word(&mut self.data, v.len());
            self.data.extend_from_slice(v.as_bytes());
        }
    }
    fn value(&mut self, v: &Value) {
        match v {
            Value::Null => self.data.push(0),
            Value::Bool(false) => self.data.push(1),
            Value::Bool(true) => self.data.push(2),
            Value::Number(n) => {
                if let Some(x) = n.as_u64() {
                    self.data.push(3);
                    self.data.extend(x.to_le_bytes())
                } else if let Some(x) = n.as_i64() {
                    self.data.push(4);
                    self.data.extend(x.to_le_bytes())
                } else {
                    self.data.push(5);
                    self.data.extend(n.as_f64().unwrap().to_le_bytes())
                }
            }
            Value::String(s) => {
                self.data.push(6);
                self.symbol(s)
            }
            Value::Array(a) => {
                self.data.push(7);
                word(&mut self.data, a.len());
                for v in a {
                    self.value(v)
                }
            }
            Value::Object(o) => {
                self.data.push(8);
                word(&mut self.data, o.len());
                for (k, v) in o {
                    self.symbol(k);
                    self.value(v)
                }
            }
        }
    }
}

#[derive(Default)]
struct Tree {
    nodes: Vec<Value>,
    parts: Vec<Vec<u8>>,
    bytes: usize,
}
impl Tree {
    fn split(&mut self, rows: &mut [Row]) -> Result<usize, ApiError> {
        let b = union(rows);
        let bytes = rows.iter().fold(0u64, |sum, r| sum.saturating_add(r.cost));
        let count = rows.iter().map(|r| r.count).sum::<usize>();
        let index = self.nodes.len();
        self.nodes.push(Value::Null);
        let mut node =
            json!({"bounds":b,"instances":count,"estimated_bytes":bytes,"records":rows.len()});
        if rows.len() > 1 && (count > MAX_LEAF || bytes > LEAF_BYTES || rows.len() > MAX_LEAF) {
            let axis = (0..3)
                .max_by(|&a, &c| (b[a + 3] - b[a]).total_cmp(&(b[c + 3] - b[c])))
                .unwrap();
            let mid = rows.len() / 2;
            rows.select_nth_unstable_by(mid, |a, c| {
                let center = |r: &Row| r.bounds[axis] + r.bounds[axis + 3];
                center(a).total_cmp(&center(c))
            });
            let (l, r) = rows.split_at_mut(mid);
            node["children"] = json!([self.split(l)?, self.split(r)?]);
        } else {
            let mut encoder = Encoder::default();
            word(&mut encoder.data, rows.len());
            for r in rows.iter() {
                encoder.value(&r.value)
            }
            self.bytes += encoder.data.len();
            if self.bytes > LIMIT || encoder.data.len() > PACKET_LIMIT - 20 {
                return Err(bad("场景快照超出缓存预算，请使用分根读取"));
            }
            node["tile"] = json!(self.parts.len());
            self.parts.push(encoder.data);
        }
        self.nodes[index] = node;
        Ok(index)
    }
}

fn pack(parts: &[Vec<u8>], tiles: &[usize]) -> Result<Vec<u8>, ApiError> {
    if tiles.is_empty() || tiles.len() > MAX_BATCH {
        return Err(bad("一次读取 1 至 32 个分块"));
    }
    let mut ids = HashSet::new();
    let mut output = b"PSC1".to_vec();
    word(&mut output, tiles.len());
    for &id in tiles {
        let part = parts.get(id).ok_or_else(|| bad("场景分块不存在"))?;
        if !ids.insert(id) {
            return Err(bad("场景分块重复"));
        }
        if output.len() + part.len() + 12 > PACKET_LIMIT {
            return Err(bad("实例包过大"));
        }
        word(&mut output, id);
        word(&mut output, part.len());
        output.extend_from_slice(part);
    }
    output.extend_from_slice(b"PSCE");
    Ok(output)
}

fn retain(cache: &mut VecDeque<Arc<Snapshot>>, new: Arc<Snapshot>) {
    cache.retain(|x| x.born.elapsed() < TTL);
    while cache.len() >= 16 || cache.iter().map(|x| x.bytes).sum::<usize>() + new.bytes > LIMIT {
        if cache.pop_front().is_none() {
            break;
        }
    }
    cache.push_back(new)
}

fn owner(state: &AppState) -> [String; 3] {
    [
        state.identity.project.clone(),
        state.identity.mdb.clone(),
        state.identity.namespace.clone(),
    ]
}
fn epoch(state: &AppState) -> u64 {
    aios_database::e3d_direct::mdb_memory_store::get(&state.identity.project, &state.identity.mdb)
        .map(|s| s.epoch())
        .unwrap_or_default()
}
fn sessions(state: &AppState) -> Value {
    let snapshot = aios_database::e3d_direct::mdb_memory_store::get(
        &state.identity.project,
        &state.identity.mdb,
    );
    let fingerprint = snapshot
        .as_ref()
        .map(|s| s.session_fingerprint())
        .unwrap_or_default();
    Value::Array(
        fingerprint
            .iter()
            .map(|(dbnum, _, sesno)| json!({"dbnum":dbnum,"sesno":sesno}))
            .collect(),
    )
}

impl Snapshot {
    fn matches(&self, key: &str, owner: &[String; 3], epoch: u64, sessions: &Value) -> bool {
        self.key == key
            && &self.owner == owner
            && self.epoch == epoch
            && self.born.elapsed() < TTL
            && self.sessions == *sessions
    }
}

fn project(state: &AppState) -> ProjectReq {
    let [p, m, n] = owner(state);
    ProjectReq {
        project: Some(p),
        mdb: Some(m),
        namespace: Some(n),
    }
}

/// Empty terminal pages contribute no geometry. A missing or conflicting stamp on a
/// nonempty page must not be hidden by the header from another page.
fn retain_model_sessions(common: &mut Option<serde_json::Map<String, Value>>, page: &Value) {
    if page["items"].as_array().is_none_or(Vec::is_empty) {
        return;
    }
    match common {
        Some(map) => map.retain(|db, session| page["model_sessions"].get(db) == Some(&*session)),
        None => *common = Some(page["model_sessions"].as_object().cloned().unwrap_or_default()),
    }
}

pub(crate) async fn manifest(
    State(state): State<AppState>,
    Json(req): Json<ManifestRequest>,
) -> Result<Json<Value>, ApiError> {
    resolve_identity(&state, &req.identity)?;
    let _slot = BUILD
        .try_acquire()
        .map_err(|_| ApiError::service_unavailable("scene_busy", "场景读取繁忙".to_owned()))?;
    let expected = epoch(&state);
    let expected_sessions = sessions(&state);
    let mut cursor = 0;
    let mut records = Vec::new();
    let mut identity = None;
    let mut model_sessions: Option<serde_json::Map<String, Value>> = None;
    let mut size = 0usize;
    loop {
        let (_, Json(mut page)) = handlers::model_records(
            State(state.clone()),
            Json(ModelRecordsReq {
                identity: project(&state),
                generation_root: Some(req.generation_root.clone()),
                generation_roots: None,
                limit: Some(5000),
                cursor: Some(cursor),
            }),
        )
        .await?;
        if page["complete"] != true
            || epoch(&state) != expected
            || page["generation_root"].as_str() != Some(req.generation_root.as_str())
            || page["snapshot_epoch"].as_u64() != Some(expected)
            || page["session_vector"] != expected_sessions
        {
            return Err(ApiError::conflict(
                "场景版本已变化或尚未完整，重新读取".to_owned(),
            ));
        }
        let header = json!({
            "source":page["source"], "model_source":page["model_source"],
            "dbnum":page["dbnum"], "session_vector":page["session_vector"],
            "snapshot_epoch":page["snapshot_epoch"],
            "durable_fallback_roots":page["durable_fallback_roots"]
        });
        if identity.as_ref().is_some_and(|x| x != &header) {
            return Err(ApiError::conflict("场景分页来源或版本不一致".to_owned()));
        }
        identity = Some(header);
        retain_model_sessions(&mut model_sessions, &page);
        let part = page["items"]
            .as_array_mut()
            .ok_or_else(|| bad("模型记录格式错误"))?;
        size += serde_json::to_vec(&part)
            .map_err(|_| bad("无法读取模型记录"))?
            .len();
        if size > LIMIT || records.len() + part.len() > MAX_ROWS {
            return Err(bad("超出单次场景容量"));
        }
        records.append(part);
        if page["truncated"] != true {
            break;
        }
        cursor = page["next_cursor"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > cursor)
            .ok_or_else(|| bad("模型游标未前进"))?;
    }
    if let (Some(header), Some(sessions)) = (&mut identity, model_sessions)
        && !sessions.is_empty()
    {
        header["model_sessions"] = Value::Object(sessions);
    }
    let (tree, metadata) = tokio::task::spawn_blocking(move || {
        let dir = aios_database::options::meshes_dir();
        let coarse = aios_database::model::mesh_lod1::lod1_dir(&dir);
        let mut assets = HashMap::<String, (u64, bool)>::new();
        let mut rows = Vec::with_capacity(records.len());
        for (ordinal, item) in records.into_iter().enumerate() {
            let bounds = bounds(&item)?;
            let mut cost = 0u64;
            let mut count = 0;
            for i in item["insts"]
                .as_array()
                .ok_or_else(|| bad("实例记录缺失"))?
            {
                count += 1;
                let Some(key) = i["geo_hash"]
                    .as_str()
                    .filter(|s| crate::mesh_glb::is_valid_geo_hash(s))
                else {
                    continue;
                };
                let (bytes, _) = *assets.entry(key.to_owned()).or_insert_with(|| {
                    let f = format!("{key}.mesh");
                    (
                        std::fs::metadata(dir.join(&f))
                            .map(|v| v.len())
                            .unwrap_or(4096),
                        coarse.join(f).is_file(),
                    )
                });
                cost = cost.saturating_add(bytes);
            }
            rows.push(Row {
                bounds,
                cost,
                count,
                value: Value::Array(vec![Value::from(ordinal), item]),
            });
        }
        let mut tree = Tree::default();
        if !rows.is_empty() {
            tree.split(&mut rows)?;
        }
        Ok::<_, ApiError>((tree, assets))
    })
    .await
    .map_err(|_| bad("场景分块任务中断"))??;
    if expected != epoch(&state) || sessions(&state) != expected_sessions {
        return Err(ApiError::conflict("场景索引需要刷新".to_owned()));
    }
    let key = format!(
        "{:x}-{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let reply = json!({"version":1,"snapshot":key,"generation_root":req.generation_root,"origin":identity,"nodes":tree.nodes,"assets":metadata,"lod_version":aios_database::model::mesh_lod1::LOD1_POLICY_VERSION});
    let snap = Arc::new(Snapshot {
        key,
        born: Instant::now(),
        owner: owner(&state),
        epoch: expected,
        sessions: expected_sessions,
        parts: tree.parts,
        bytes: tree.bytes,
    });
    retain(
        &mut SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner()),
        snap,
    );
    Ok(Json(reply))
}
pub(crate) async fn instances(
    State(state): State<AppState>,
    Json(req): Json<BatchRequest>,
) -> Result<impl IntoResponse, ApiError> {
    resolve_identity(&state, &req.identity)?;
    let owner = owner(&state);
    let epoch = epoch(&state);
    let sessions = sessions(&state);
    let snap = SNAPSHOTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|s| s.matches(&req.snapshot, &owner, epoch, &sessions))
        .cloned()
        .ok_or_else(|| ApiError::conflict("场景清单过期，请重新读取".to_owned()))?;
    let data = pack(&snap.parts, &req.tiles)?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        data,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn model_sessions_omit_only_unproven_databases() {
        let mut common = None;
        let first = json!({"items":[{}],"model_sessions":{"7":42,"8":55}});
        retain_model_sessions(&mut common, &first);
        retain_model_sessions(&mut common, &json!({"items":[]}));
        assert_eq!(json!(common), first["model_sessions"]);
        retain_model_sessions(&mut common, &json!({"items":[{}],"model_sessions":{"7":42,"8":57}}));
        retain_model_sessions(&mut common, &first);
        assert_eq!(json!(common), json!({"7":42}));
        retain_model_sessions(&mut common, &json!({"items":[{}]}));
        assert_eq!(json!(common), json!({}));
    }

    #[test]
    fn every_record_has_one_tile_even_across_bounds() {
        let mut rows: Vec<_> = (0..1025)
            .map(|i| Row {
                bounds: [i as f64, 0., 0., 3000., 1., 1.],
                cost: 1024,
                count: 1,
                value: json!({"refno":"7_1","row":i}),
            })
            .collect();
        let mut t = Tree::default();
        t.split(&mut rows).unwrap();
        assert_eq!(t.nodes[0]["instances"], 1025);
        assert_eq!(t.nodes[0]["bounds"][3], 3000.);
        assert_eq!(
            t.nodes
                .iter()
                .filter(|n| n.get("tile").is_some())
                .map(|n| n["records"].as_u64().unwrap())
                .sum::<u64>(),
            1025
        );
        let raw = pack(&t.parts, &[1, 0]).unwrap();
        assert_eq!(&raw[..4], b"PSC1");
        assert!(raw.ends_with(b"PSCE"));
        assert!(pack(&t.parts, &[0, 0]).is_err());
        assert!(pack(&t.parts, &[99]).is_err());
    }
    #[test]
    fn big_record_progresses_and_invalid_bounds_are_rejected() {
        let mut t = Tree::default();
        let mut rows = [Row {
            bounds: [0.; 6],
            cost: LEAF_BYTES + 1,
            count: 1,
            value: Value::Null,
        }];
        t.split(&mut rows).unwrap();
        assert_eq!(t.parts.len(), 1);
        assert!(bounds(&json!({"world_aabb":{"mins":[5,0,0],"maxs":[1,1,1]}})).is_err());
    }

    #[test]
    fn snapshot_identity_expiry_and_version_are_checked_together() {
        let mut snap = Snapshot {
            key: "a".into(),
            born: Instant::now(),
            epoch: 81,
            sessions: json!([{"dbnum":7,"sesno":2}]),
            owner: ["test".into(), "m".into(), "ns".into()],
            parts: vec![],
            bytes: 0,
        };
        let ids = snap.owner.clone();
        let sessions = snap.sessions.clone();
        assert!(snap.matches("a", &ids, 81, &sessions));
        for i in 0..3 {
            let mut other = ids.clone();
            other[i].push('b');
            assert!(!snap.matches("a", &other, 81, &sessions));
        }
        assert!(!snap.matches("b", &ids, 81, &sessions));
        assert!(!snap.matches("a", &ids, 82, &sessions));
        assert!(!snap.matches("a", &ids, 81, &json!([])));
        snap.born = Instant::now() - TTL;
        assert!(!snap.matches("a", &ids, 81, &sessions));
    }

    #[test]
    fn two_identical_tubes_keep_separate_ordinals() {
        let row = json!({
            "refno":"7_4","owner":"7_3","old_refno":null,
            "world_aabb":{"mins":[-1.25,0.,1.],"maxs":[120.75,1.,3.]},
            "world_trans":{"translation":[-1.25,0.,1.],"rotation":[0.,0.,0.,1.],"scale":[1.,1.,2.]},
            "insts":[{"geo_hash":"tube01","is_tubi":true,"is_invalid_tubi":false}],
            "generic":"TUBI","has_neg":false,"pts":null,"date":null,
            "tube":{"ordinal":7,"from":"7_1","to":"7_2"}
        });
        let mut rows: Vec<_> = (0..2)
            .map(|index| Row {
                bounds: bounds(&row).unwrap(),
                cost: 100,
                count: 1,
                value: json!([index, row]),
            })
            .collect();
        let mut tree = Tree::default();
        tree.split(&mut rows).unwrap();
        let packet = pack(&tree.parts, &[0]).unwrap();
        assert_eq!(&packet[..], include_bytes!("fixtures/scene-tubes.psc1"));
        assert_eq!(tree.nodes[0]["instances"], 2);
        assert_eq!(tree.nodes[0]["records"], 2);
    }
}
