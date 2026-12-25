//! Sparse, source-bound results for interactive history reads. These never
//! advance the contiguous archive watermark or start a background export.
use super::{
    Archive, ServiceIdentity, blocking,
    engine::literal,
    identity::cache_key,
    integrity::{Assets, mesh_keys},
    routes::{stale, unavailable},
    store::{self, Generation, Store},
};
use crate::{
    ApiError,
    handlers::{self, HistoryReadState},
};
use aios_database::{
    e3d_direct::element_attributes::ElementAttributeProvider,
    history::{
        archive_capture::{self, demand_source},
        history_level::history_level,
    },
    model::service::parse_refno,
};
use anyhow::{Context, Result, ensure};
use axum::{
    body::{Body, to_bytes},
    extract::{Query, Request},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
};
type Params = BTreeMap<String, String>;
type Gate = tokio::sync::Mutex<()>;
const GEOMETRY: &str = "model/history/geometry";

pub(super) struct Preview {
    pub state: HistoryReadState,
    dbnum: u32,
    site: String,
}

impl Preview {
    pub fn new(dbnum: u32, site: String) -> Result<Self> {
        ensure!(
            dbnum > 0 && parse_refno(&site)?.dbno() == dbnum,
            "SITE 与库号不匹配"
        );
        let cfg = aios_core::get_db_option();
        let identity = ServiceIdentity::new(&cfg.project_name, &cfg.mdb_name, &cfg.surreal_ns);
        Ok(Self {
            dbnum,
            site,
            state: HistoryReadState {
                element_attributes: ElementAttributeProvider::new(&identity.project, &identity.mdb),
                identity,
            },
        })
    }
    pub async fn catalog(&self) -> Result<Generation> {
        let dbnum = self.dbnum;
        let site = self.site.clone();
        blocking(move || {
            let src = archive_capture::inspect(dbnum)?;
            let last_sesno = *src.sessions.last().context("空保存链")?;
            let root = history_level(
                dbnum,
                parse_refno(&site)?,
                last_sesno,
                Some(&src.revision),
                None,
                0,
                1,
            )?
            .root;
            ensure!(root.noun == "SITE", "请选择 SITE 节点");
            Ok(Generation {
                dbnum,
                generation: scope_id(dbnum, &src.revision),
                source_key: String::new(),
                source_revision: String::new(),
                revision: src.revision,
                first_sesno: src.sessions[0],
                last_sesno,
                sessions: src.sessions.len(),
                current: true,
                sites: vec![json!(root)],
            })
        })
        .await
    }
}
fn scope_id(dbnum: u32, rev: &str) -> String {
    format!("demand-{dbnum}-{}", store::hash(rev.as_bytes()))
}

#[derive(Default)]
pub(super) struct Cache {
    locks: Mutex<HashMap<String, Weak<Gate>>>,
    hits: AtomicU64,
    writes: AtomicU64,
    pub(super) repairs: AtomicU64,
}
impl Cache {
    pub(super) fn gate(&self, key: &str) -> Arc<Gate> {
        let mut locks = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(g) = locks.get(key).and_then(Weak::upgrade) {
            return g;
        }
        locks.retain(|_, g| g.strong_count() != 0);
        let g = Arc::new(Gate::new(()));
        locks.insert(key.to_owned(), Arc::downgrade(&g));
        g
    }
}

fn retained(name: &header::HeaderName) -> bool {
    matches!(
        *name,
        header::CONTENT_TYPE | header::ETAG | header::CACHE_CONTROL
    ) || matches!(name.as_str(), "x-sesno" | "x-session-time")
}

struct Entry {
    body: String,
    headers: Params,
    meshes: Assets,
}
impl Entry {
    fn response(self, conditional: Option<&str>, status: &'static str) -> Result<Response> {
        let mut headers = HeaderMap::new();
        for (name, value) in self.headers {
            let name = header::HeaderName::from_bytes(name.as_bytes())?;
            if retained(&name) {
                headers.insert(name, HeaderValue::from_str(&value)?);
            }
        }
        headers.insert("x-history-cache", HeaderValue::from_static(status));
        let same = headers
            .get(header::ETAG)
            .and_then(|s| s.to_str().ok())
            .is_some_and(|tag| {
                let candidates = handlers::if_none_match_candidates(conditional);
                aios_database::history::realtime::query::matches_key(
                    &candidates,
                    tag.trim_matches('"'),
                )
            });
        if same {
            Ok((StatusCode::NOT_MODIFIED, headers).into_response())
        } else {
            Ok((headers, Body::from(self.body)).into_response())
        }
    }
}
impl Store {
    fn cached(&mut self, key: &str) -> Result<Option<Entry>> {
        let rows = self.db.rows(&format!(
            "SELECT to_json(struct_pack(payload:=payload,headers:=headers,meshes:=meshes,digest:=digest))
             FROM hist.on_demand_history WHERE cache_key={}", literal(key)
        ))?;
        ensure!(rows.len() <= 1, "重复的按需历史记录");
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        #[derive(serde::Deserialize)]
        struct Row {
            payload: String,
            headers: String,
            meshes: String,
            digest: String,
        }
        let row: Row = serde_json::from_str(row)?;
        if digest(&row.payload, &row.headers, &row.meshes) != row.digest {
            return Ok(None);
        }
        let entry = Entry {
            body: row.payload,
            headers: serde_json::from_str(&row.headers)?,
            meshes: serde_json::from_str(&row.meshes)?,
        };
        for (key, digest) in &entry.meshes.hashes {
            self.registry.check(key, digest)?;
        }
        Ok(Some(entry))
    }
    fn remember(
        &mut self,
        key: &str,
        dbnum: u32,
        rev: &str,
        path: &str,
        p: &Params,
        entry: &Entry,
    ) -> Result<()> {
        let headers = serde_json::to_string(&entry.headers)?;
        let meshes = serde_json::to_string(&entry.meshes)?;
        let checksum = digest(&entry.body, &headers, &meshes);
        let id = p
            .get(if path == GEOMETRY {
                "unit_refno"
            } else {
                "refno"
            })
            .context("缺少参考号")?
            .replace('/', "_");
        let num = |k: &str| {
            p.get(k)
                .and_then(|s| s.parse::<u32>().ok())
                .map_or("NULL".into(), |v| v.to_string())
        };
        let key = literal(key);
        let insert = format!(
            "INSERT INTO hist.on_demand_history VALUES ({key},{dbnum},{},{},{},{},{},{},now(),{},{},{},{})",
            literal(rev),
            literal(path),
            literal(&id),
            num("sesno"),
            num("a"),
            num("b"),
            literal(&entry.body),
            literal(&headers),
            literal(&meshes),
            literal(&checksum)
        );
        for (key, value) in &entry.meshes.hashes {
            self.registry.check(key, value)?;
        }
        self.db.transaction(|db| {
            db.exec(&format!(
                "DELETE FROM hist.on_demand_history WHERE cache_key={key}"
            ))?;
            db.exec(&insert)
        })?;
        self.registry.register(&entry.meshes)
    }
}
fn digest(body: &str, headers: &str, meshes: &str) -> String {
    store::hash(format!("{body}\n{headers}\n{meshes}").as_bytes())
}
impl Archive {
    pub(super) async fn demand_status(self: &Arc<Self>) -> Result<Value> {
        let routes = self.with_store(|db| {
            let sql = "SELECT to_json(struct_pack(dbnum:=dbnum,route:=route,entries:=count(*),
                           sessions:=list(DISTINCT sesno ORDER BY sesno) FILTER(WHERE sesno IS NOT NULL)))
                       FROM hist.on_demand_history GROUP BY dbnum,route ORDER BY dbnum,route";
            db.db.rows(sql)?.iter().map(|s| Ok(serde_json::from_str::<Value>(s)?)).collect::<Result<Vec<_>>>()
        }).await?;
        Ok(
            json!({"hits":self.demand.hits.load(Ordering::Relaxed),"generated":self.demand.writes.load(Ordering::Relaxed),"mesh_repairs":self.demand.repairs.load(Ordering::Relaxed),"routes":routes}),
        )
    }
    pub(super) async fn demand_query(
        self: &Arc<Self>,
        path: String,
        p: Params,
        mut req: Request,
        next: Next,
    ) -> Result<Response, ApiError> {
        self.identity.validate(
            p.get("project").map(String::as_str),
            p.get("mdb").map(String::as_str),
            p.get("namespace").map(String::as_str),
        )?;
        if Query::<Vec<(String, String)>>::try_from_uri(req.uri())
            .map_or(true, |q| q.0.len() != p.len())
        {
            return Err(ApiError::bad_request("历史参数重复或无效"));
        }
        let dbnum = handlers::parse_dbnum_param(p.get("dbnum").map(String::as_str))?;
        let preview = self.preview.as_ref();
        if path == "model/history/geometry/batch" {
            return Ok(next.run(req).await);
        }
        if preview.is_none() && path == GEOMETRY && !p.contains_key("manifest_revision") {
            // Unpinned scrub reads have their own cache and conditional semantics.
            return Ok(next.run(req).await);
        }
        let (rev, mesh_dir) = match blocking(move || demand_source(dbnum)).await {
            Ok(v) => v,
            Err(_) if preview.is_none() => return Ok(next.run(req).await),
            Err(e) => return Err(unavailable(e)),
        };
        if let Some(view) = preview {
            if p.get("history_source")
                .is_some_and(|s| s != "archive" && s != "auto")
                || p.get("archive_dbnum")
                    .is_some_and(|s| s != &view.dbnum.to_string())
            {
                return Err(ApiError::bad_request("无效的按需来源"));
            }
            let origin = view.dbnum;
            let primary = if dbnum == origin {
                rev.clone()
            } else {
                if !matches!(
                    path.as_str(),
                    GEOMETRY | "element/attributes-at" | "element/attribute-diff"
                ) || !p.contains_key("manifest_revision")
                {
                    return Err(stale());
                }
                blocking(move || demand_source(origin))
                    .await
                    .map_err(unavailable)?
                    .0
            };
            if p.get("generation")
                .is_some_and(|v| *v != scope_id(origin, &primary))
                || p.get("archive_revision").is_some_and(|v| *v != primary)
            {
                return Err(stale());
            }
        }
        if ["revision", "manifest_revision"]
            .iter()
            .any(|field| p.get(*field).is_some_and(|v| v != &rev))
        {
            return Err(stale());
        }
        let types = aios_database::model_domain::generation_root::configured_delivery_unit_types();
        let key = cache_key(&path, &p, &rev, &types).map_err(unavailable)?;
        let gate = self.demand.gate(&key);
        let lease = gate.lock_owned().await;
        let k = key.clone();
        match self.with_store(move |db| db.cached(&k)).await {
            Ok(Some(entry)) => {
                let repaired = self
                    .verify_meshes(entry.meshes.hashes.keys().cloned().collect::<Vec<_>>())
                    .await
                    .map_err(unavailable)?;
                if blocking(move || demand_source(dbnum))
                    .await
                    .map_err(unavailable)?
                    .0
                    != rev
                {
                    return Err(stale());
                }
                if !repaired {
                    self.demand.hits.fetch_add(1, Ordering::Relaxed);
                }
                return entry
                    .response(
                        req.headers()
                            .get(header::IF_NONE_MATCH)
                            .and_then(|s| s.to_str().ok()),
                        if repaired { "miss" } else { "hit" },
                    )
                    .map_err(unavailable);
            }
            Err(e) if preview.is_some() || path == GEOMETRY => return Err(unavailable(e)),
            Err(e) => {
                log::warn!("按需历史读取失败：{e:#}");
                return Ok(next.run(req).await);
            }
            _ => (),
        }
        let root = self.root.clone();
        if let Err(e) = blocking(move || store::check_capacity(&root)).await {
            if preview.is_none() && path != GEOMETRY {
                return Ok(next.run(req).await);
            }
            log::warn!("按需缓存空间检查未通过：{e:#}");
            return Err(ApiError::coded(
                StatusCode::INSUFFICIENT_STORAGE,
                "HISTORY_CACHE_SPACE",
                "历史缓存空间不足或无法确认剩余容量，请检查后重试",
            ));
        }
        let conditional = req.headers_mut().remove(header::IF_NONE_MATCH);
        let resp = next.run(req).await;
        if resp.status() != StatusCode::OK {
            return Ok(resp);
        }
        let (parts, body) = resp.into_parts();
        let body = to_bytes(body, 256 * 1024 * 1024)
            .await
            .map_err(|e| unavailable(e.into()))?;
        let mut entry = Entry {
            body: String::from_utf8(body.to_vec()).map_err(|e| unavailable(e.into()))?,
            headers: parts
                .headers
                .iter()
                .filter(|(k, _)| retained(k))
                .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_owned())))
                .collect(),
            meshes: Default::default(),
        };
        let now = blocking(move || demand_source(dbnum))
            .await
            .map_err(unavailable)?;
        if rev != now.0 {
            return Err(stale());
        }
        let is_geometry = path == GEOMETRY;
        let geometry = if is_geometry {
            let value: Value =
                serde_json::from_str(&entry.body).map_err(|e| unavailable(e.into()))?;
            let keys = mesh_keys(&value).map_err(unavailable)?;
            // A different unit or save may reference a mesh already owned by
            // another cache entry. Repair only against the original evidence.
            for key in &keys {
                self.mesh(key).await.map_err(unavailable)?;
            }
            Some((value, json!({"meshes":keys})))
        } else {
            None
        };
        let result = self
            .with_store(move |db| {
                // A disconnected client must not release the gate before commit.
                let _lease = lease;
                let save = (|| {
                    if let Some((value, deps)) = geometry {
                        let staged = store::stage_registered_meshes(
                            &db.root,
                            &mesh_dir,
                            &deps,
                            Some(&db.registry),
                        )?;
                        entry.meshes = Assets::new(staged, dbnum, &rev, &value)?;
                    }
                    db.remember(&key, dbnum, &rev, &path, &p, &entry)
                })();
                Ok((entry, save))
            })
            .await
            .map_err(unavailable)?;
        let status = match result.1 {
            Ok(()) => {
                self.demand.writes.fetch_add(1, Ordering::Relaxed);
                "miss"
            }
            Err(e) if preview.is_none() && !is_geometry => {
                log::warn!("按需历史缓存写入失败：{e:#}");
                "bypass"
            }
            Err(e) => return Err(unavailable(e)),
        };
        result
            .0
            .response(conditional.as_ref().and_then(|v| v.to_str().ok()), status)
            .map_err(unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditional_response_keeps_session_and_tag() -> Result<()> {
        let entry = Entry {
            body: "{}".into(),
            headers: Params::from([
                ("etag".into(), "\"g:value\"".into()),
                ("x-sesno".into(), "711".into()),
                ("x-session-time".into(), "date".into()),
                ("set-cookie".into(), "do not persist".into()),
            ]),
            meshes: Assets::default(),
        };
        let r = entry.response(Some("W/\"other\", W/\"g:value\""), "hit")?;
        assert_eq!(r.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(r.headers()["x-sesno"], "711");
        assert_eq!(r.headers()["x-session-time"], "date");
        assert_eq!(r.headers()["etag"], "\"g:value\"");
        assert!(!r.headers().contains_key("set-cookie"));
        Ok(())
    }

    #[test]
    fn identical_requests_share_one_gate() {
        let cache = Cache::default();
        let one = cache.gate("first");
        let _lease = one.try_lock().unwrap();
        assert!(cache.gate("first").try_lock().is_err());
        assert!(cache.gate("second").try_lock().is_ok());
    }

    #[test]
    fn invalid_pipe_tubes_are_not_mesh_dependencies() -> Result<()> {
        let list = mesh_keys(
            &json!({"instances":[{"mesh_id":"A"},{"mesh_id":"A"}],"tubes":[{"invalid":true},{"mesh_id":"B"}]}),
        )?;
        assert_eq!(json!(list), json!(["A", "B"]));
        assert!(mesh_keys(&json!({"instances":[{}],"tubes":[]})).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires AIOS_DUCKDB_DIR"]
    fn sparse_queries_survive_restart_without_advancing_archive() -> Result<()> {
        let rt = store::runtime()?;
        let tmp = tempfile::tempdir()?;
        let identity = ServiceIdentity::new("AMS", "ALL", "1516");
        let p = Params::from([
            ("refno".into(), "24384/46".into()),
            ("sesno".into(), "711".into()),
        ]);
        let entry = Entry {
            body: r#"{"name":"O'Brien","value":"管道"}"#.into(),
            headers: Params::new(),
            meshes: Assets::default(),
        };
        {
            let mut db = Store::open(tmp.path(), &rt, Some(&identity))?;
            assert!(db.cached("key")?.is_none());
            std::fs::write(db.root.join("meshes/A.mesh"), b"mesh")?;
            for _ in 0..2 {
                db.remember("key", 8000, "rev", "node/history-tree", &p, &entry)?;
            }
        }
        let mut db = Store::open(tmp.path(), &rt, Some(&identity))?;
        assert_eq!(db.cached("key")?.unwrap().body, entry.body);
        assert!(db.generations()?.is_empty());
        assert!(db.subscriptions()?.is_empty());
        assert!(db.db.rows("SELECT sesno FROM hist.sessions")?.is_empty());

        db.db
            .exec("UPDATE hist.on_demand_history SET payload='broken'")?;
        assert!(db.cached("key")?.is_none());
        Ok(())
    }
}

#[cfg(test)]
mod registration_tests {
    use super::*;
    #[test]
    #[ignore = "requires AIOS_DUCKDB_DIR"]
    fn verified_registration_reloads_but_raw_assets_and_broken_payloads_do_not() -> Result<()> {
        let id = ServiceIdentity::new("AMS", "ALL", "1516");
        let rt = store::runtime()?;
        let tmp = tempfile::tempdir()?;
        let body = json!({"unit_refno":"24384_2506","sesno":711,"dbnum":8000,"instances":[{"mesh_id":"A"}],"tubes":[]});
        let hashes = Params::from([("A".into(), store::hash(b"trusted"))]);
        let entry = Entry {
            body: body.to_string(),
            meshes: Assets::new(hashes, 8000, "revision", &body)?,
            headers: Params::new(),
        };
        let params = Params::from([
            ("unit_refno".into(), "24384_2506".into()),
            ("sesno".into(), "711".into()),
        ]);
        {
            let mut db = Store::open(tmp.path(), &rt, Some(&id))?;
            db.remember("key", 8000, "revision", GEOMETRY, &params, &entry)?;
            assert!(db.registry.registered("A"));
        }
        {
            let mut db = Store::open(tmp.path(), &rt, Some(&id))?;
            assert!(db.registry.registered("A"));
            assert!(db.cached("key")?.is_some());
            db.db
                .exec("UPDATE hist.on_demand_history SET payload='tampered'")?;
        }
        let mut db = Store::open(tmp.path(), &rt, Some(&id))?;
        assert!(!db.registry.registered("A"));
        assert!(db.cached("key")?.is_none());
        Ok(())
    }
}
