//! A single historical clock for metadata, property reads and geometry.
//! Only open peers actually requested by the evaluator. Never substitute a live pin.
use crate::history::{
    cancel::CancelToken,
    historical_model::source_service,
    history_sessions::match_time,
    realtime::{
        CachedHistoryResponse, RealtimeCacheKey, ServiceCalculator, query::encode_geometry,
    },
};
use crate::model::{
    service::E3dModelService,
    source_inputs::{SourceIndex, scan_index},
};
use aios_e3d_record::{
    db_file_header::{session_at, session_chain},
    frozen_source::FrozenSource,
};
use anyhow::{Context, Result, bail, ensure};
use e3d_io::{
    db_element::{DbFilePin, DbFileResolver, DbSet, template_file_for},
    refno::RefNo,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

#[derive(Clone)]
struct Input {
    file: PathBuf,
    kind: String,
}
#[derive(Clone)]
struct Bound {
    pin: DbFilePin,
    source: FrozenSource,
    time: Option<String>,
    evidence: Value,
}
#[derive(Default)]
struct Ledger {
    bound: BTreeMap<u32, Bound>,
    failure: Option<String>,
}
#[derive(Clone)]
struct Resolver {
    inputs: Arc<BTreeMap<u32, Input>>,
    templates: PathBuf,
    cutoff: Option<i64>,
    ledger: Arc<Mutex<Ledger>>,
}
impl Resolver {
    fn new(service: &E3dModelService, primary: u32, at: u32) -> Result<Self> {
        let file = service.source_file(primary)?;
        let stamp = session_at(file, at)?;
        let mut inputs = BTreeMap::new();
        for pin in &service.pins {
            if pin.dbnum <= 0 {
                continue;
            }
            ensure!(
                inputs
                    .insert(
                        pin.dbnum as u32,
                        Input {
                            file: pin.file.clone(),
                            kind: pin.db_type.clone()
                        }
                    )
                    .is_none(),
                "重复 MDB 库 {}",
                pin.dbnum
            );
        }
        let r = Self {
            inputs: Arc::new(inputs),
            templates: service.schema.template_dir().to_owned(),
            cutoff: stamp.local_time().map(|x| x.timestamp()),
            ledger: Default::default(),
        };
        r.bind(primary, Some(at))?;
        // UdaCatalog::read reads a whole dictionary at its head. It may only be
        // used if that head is exactly the historical version, never as a substitute
        // for an older version. Preserve the MDB declaration order in the proof.
        for pin in service
            .pins
            .iter()
            .filter(|p| p.db_type.eq_ignore_ascii_case("DICT"))
        {
            let bound = r.bind(pin.dbnum as u32, None)?;
            ensure!(
                bound.source.target_sesno() == bound.source.latest_sesno(),
                "HISTORY_INCOMPLETE: 保存 {at} 需要字典库 {} 的历史版本 {}，当前字典读取器只能证明文件头版本 {}",
                pin.dbnum,
                bound.source.target_sesno(),
                bound.source.latest_sesno()
            );
        }
        Ok(r)
    }
    fn bind(&self, n: u32, primary: Option<u32>) -> Result<Bound> {
        let mut log = self
            .ledger
            .lock()
            .map_err(|_| anyhow::anyhow!("历史来源锁不可用"))?;
        if let Some(b) = log.bound.get(&n) {
            return Ok(b.clone());
        }
        let input = self
            .inputs
            .get(&n)
            .with_context(|| format!("HISTORY_INCOMPLETE: MDB 缺库 {n}"))?;
        let at = if let Some(at) = primary {
            at
        } else {
            let chain = session_chain(&input.file)
                .with_context(|| format!("HISTORY_INCOMPLETE: 依赖库 {n} 的保存链不可读"))?;
            let times = chain
                .iter()
                .map(|s| (s.sesno, s.local_time().map(|x| x.timestamp())))
                .collect::<Vec<_>>();
            match_time(n, &times, self.cutoff)
                .with_context(|| format!("HISTORY_INCOMPLETE: 无法钉住 {} 库 {n}", input.kind))?
        };
        let f = FrozenSource::capture_at(&input.file, at)?;
        ensure!(
            f.dbnum() == n as i32 && f.db_type().eq_ignore_ascii_case(&input.kind),
            "HISTORY_INCOMPLETE: 依赖库 {n} 身份不符"
        );
        let pin = DbFilePin {
            file: input.file.clone(),
            template: template_file_for(&self.templates, &input.kind)?,
            db_type: Some(input.kind.clone()),
            sesno: Some(at),
        };
        let b = Bound {
            pin,
            evidence: json!({"kind":input.kind,"session":at,"identity":f.identity_digest()}),
            time: session_at(&input.file, at)?.rfc3339(),
            source: f,
        };
        log.bound.insert(n, b.clone());
        Ok(b)
    }
    fn evidence(&self) -> Result<Value> {
        let log = self
            .ledger
            .lock()
            .map_err(|_| anyhow::anyhow!("历史来源锁不可用"))?;
        if let Some(error) = &log.failure {
            bail!("HISTORY_INCOMPLETE: {error}")
        }
        let mut map = serde_json::Map::new();
        for (n, b) in &log.bound {
            if b.evidence["kind"] == "DICT" {
                ensure!(
                    FrozenSource::capture(b.source.path())?.identity_digest()
                        == b.source.identity_digest(),
                    "SOURCE_CHANGED: 字典库 {n} 发生变化"
                );
            }
            b.source
                .reopen_verified()
                .with_context(|| format!("SOURCE_CHANGED: 历史库 {n}"))?;
            map.insert(n.to_string(), b.evidence.clone());
        }
        Ok(Value::Object(map))
    }
}
impl DbFileResolver for Resolver {
    fn resolve(&self, n: u32) -> Option<DbFilePin> {
        match self.bind(n, None) {
            Ok(b) => Some(b.pin),
            Err(e) => {
                if let Ok(mut log) = self.ledger.lock() {
                    log.failure
                        .get_or_insert_with(|| format!("依赖库 {n}: {e:#}"));
                }
                None
            }
        }
    }
}

pub struct HistorySourceSnapshot {
    primary: u32,
    at: u32,
    resolver: Resolver,
    pub(super) set: Arc<DbSet>,
    dict_order: Vec<u32>,
    indexes: BTreeMap<u32, SourceIndex>,
}
impl HistorySourceSnapshot {
    pub fn new(service: &E3dModelService, primary: u32, at: u32) -> Result<Self> {
        let resolver = Resolver::new(service, primary, at)?;
        let mut dict_order = Vec::new();
        let mut dictionaries = e3d_io::uda_catalog::UdaCatalog::default();
        for pin in service
            .pins
            .iter()
            .filter(|p| p.db_type.eq_ignore_ascii_case("DICT"))
        {
            dict_order.push(pin.dbnum as u32);
            let dic = e3d_io::uda_catalog::UdaCatalog::read(
                &pin.file,
                resolver.templates.join("dicvir.dat"),
                service.schema.attlib(),
            )
            .map_err(|e| {
                anyhow::anyhow!("HISTORY_INCOMPLETE: 字典库 {} 读取失败: {e}", pin.dbnum)
            })?;
            dictionaries.merge_in_order(dic);
        }
        let set = Arc::new(
            DbSet::with_attlib_file_and_resolver(
                resolver.templates.join("attlib.dat"),
                Box::new(resolver.clone()),
            )?
            .with_uda_catalog(Arc::new(dictionaries)),
        );
        let actual = set.add_db(resolver.bind(primary, Some(at))?.pin)?;
        ensure!(actual == primary, "来源库号不匹配");
        Ok(Self {
            primary,
            at,
            resolver,
            dict_order,
            set,
            indexes: Default::default(),
        })
    }
    pub fn confirm(&self, n: u32, at: u32) -> Result<()> {
        ensure!(
            self.resolver.bind(n, None)?.pin.sesno == Some(at),
            "HISTORY_INCOMPLETE: 库 {n} 的保存 {at} 与主库保存 {} 不匹配",
            self.at
        );
        Ok(())
    }
    pub(super) fn reusable(&self, prior: &Value) -> bool {
        let Some(inputs) = prior["snapshot"]["inputs"].as_object() else {
            return false;
        };
        for (key, value) in inputs {
            let Ok(n) = key.parse::<u32>() else {
                return false;
            };
            if n != self.primary
                && !self
                    .resolver
                    .bind(n, None)
                    .is_ok_and(|b| b.evidence == *value)
            {
                return false;
            }
        }
        true
    }
    pub fn proof(&self) -> Result<Value> {
        Ok(
            json!({"primary":self.primary,"at":self.at,"inputs":self.resolver.evidence()?,"dict_order":self.dict_order,
            "generator":crate::model::generator_identity::generator_fingerprint(),
            "unit_types":crate::model_domain::generation_root::configured_delivery_unit_types()}),
        )
    }
    pub fn compute(
        &mut self,
        service: &E3dModelService,
        n: u32,
        at: u32,
        unit: RefNo,
        cancel: &CancelToken,
    ) -> Result<Arc<CachedHistoryResponse>> {
        self.confirm(n, at)?;
        ensure!(super::database(unit)? == n, "INVALID_REFNO");
        let started = Instant::now();
        if let std::collections::btree_map::Entry::Vacant(entry) = self.indexes.entry(n) {
            let index = scan_index(service.source_file(n)?, Some(at))?;
            ensure!(index.dbnum == n, "SOURCE_CHANGED");
            entry.insert(index);
        }
        let result = ServiceCalculator::compute_frozen(
            service,
            &self.set,
            &self.indexes[&n],
            n,
            unit,
            at,
            cancel,
        );
        if let Some(e) = self
            .resolver
            .ledger
            .lock()
            .map_err(|_| anyhow::anyhow!("历史来源锁不可用"))?
            .failure
            .clone()
        {
            bail!("HISTORY_INCOMPLETE: {e}");
        }
        let computed = result?;
        ensure!(
            computed.failed == 0,
            "HISTORY_INCOMPLETE: 库 {n} 保存 {at} 单元 {unit} 生成失败"
        );
        let key = RealtimeCacheKey {
            dbnum: n,
            unit: (unit.word0, unit.word1),
            sesno: at,
            fingerprint: String::new(),
        };
        Ok(encode_geometry(
            &key,
            self.resolver.bind(n, None)?.time,
            computed,
            started,
        )?)
    }
}

pub fn validate_proof(frame: &Value) -> Result<()> {
    let proof = &frame["snapshot"];
    let db = frame["dbnum"].as_u64().context("库号缺失")?.to_string();
    let inputs = proof["inputs"].as_object().context("来源证据缺失")?;
    ensure!(
        frame["comparison_schema"] == 2
            && proof["primary"] == frame["dbnum"]
            && proof["at"] == frame["sesno"]
            && proof["generator"].as_str().is_some_and(|s| !s.is_empty())
            && proof["generator"] == frame["generator"]
            && proof["unit_types"].is_array()
            && proof["dict_order"]
                .as_array()
                .is_some_and(|a| a.iter().all(|n| inputs
                    .get(&n.to_string())
                    .is_some_and(|p| p["kind"] == "DICT")))
            && inputs.get(&db).is_some_and(
                |p| p["session"] == frame["sesno"] && p["identity"] == frame["source_identity"]
            ),
        "保存来源证据不一致"
    );
    for (n, p) in inputs {
        ensure!(
            n.parse::<u32>()? > 0
                && p["kind"].is_string()
                && p["session"].as_u64().is_some_and(|s| s > 0)
                && p["identity"]
                    .as_str()
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())),
            "来源证明无效 {n}"
        );
    }
    for (n, p) in frame["sources"].as_object().context("缺失外库锚点")? {
        ensure!(
            inputs.get(n).is_some_and(|v| v["session"] == p["sesno"])
                && p["dbnum"] == n.parse::<u32>()?,
            "外库锚点不一致 {n}"
        );
    }
    Ok(())
}

/// Recompute every previously committed pin, including intermediate saves.
/// A changed clock, generation, generator or delivery rule starts a new generation.
pub fn prefix_matches(dbnum: u32, chain: &[u32], proofs: &[Value]) -> Result<bool> {
    if chain.len() != proofs.len() {
        return Ok(false);
    }
    let service = source_service()?;
    let types = json!(crate::model_domain::generation_root::configured_delivery_unit_types());
    for (&at, proof) in chain.iter().zip(proofs) {
        if proof["primary"] != dbnum
            || proof["at"] != at
            || proof["unit_types"] != types
            || proof["generator"] != crate::model::generator_identity::generator_fingerprint()
        {
            return Ok(false);
        }
        let resolver = Resolver::new(&service, dbnum, at)?;
        let dicts = service
            .pins
            .iter()
            .filter(|p| p.db_type.eq_ignore_ascii_case("DICT"))
            .map(|p| p.dbnum)
            .collect::<Vec<_>>();
        if proof["dict_order"] != json!(dicts) {
            return Ok(false);
        }
        for n in proof["inputs"].as_object().context("缺少来源证明")?.keys() {
            resolver.bind(n.parse()?, None)?;
        }
        if resolver.evidence()? != proof["inputs"] {
            return Ok(false);
        }
    }
    Ok(true)
}
