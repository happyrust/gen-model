//! 规格表落库结构取证（一次性探针测试，fixtures 缺席自动跳过）。
//! 目标：为 `pipe-model` 的 `SpecCatalog` 生产实现拿到 SPEC/SELE/SPCO 树的真结构——
//! 每层的 noun、QUES/QUAL 题键、ANSW/TANS/MAXA/DEFA/TDEF 答案面，验证 §18.6/§18.8
//! 跑法：`cargo test --test pipe_spec_forensics -- --nocapture`（需本机 ams 样例库 + 模板目录）。

use aios_core::RefU64;
use aios_database::data_interface::cata_closure::CataDbLocator;
use aios_database::data_interface::direct_index::INDEX_DIR_ENV;
use aios_database::data_interface::direct_store::{DbPin, DirectSchema, DirectStore};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

const AMS0001: &str = r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams0001_0001";
const TEMPLATE_DIR_DEFAULT: &str = r"E:\reverse\e3d\shadow_e3d31_aps_all";

struct NoLocator;
impl CataDbLocator for NoLocator {
    fn dbnum_of_ref0(&self, _ref0: u32) -> Option<u32> { None }
    fn db_type_of(&self, _dbnum: u32) -> Option<String> { None }
    fn file_of(&self, _dbnum: u32) -> Option<(String, PathBuf)> { None }
}

fn fixtures() -> Option<(PathBuf, PathBuf)> {
    let db = std::env::var_os("AMS_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(AMS0001));
    let templates = std::env::var_os("AIOS_E3D_TEMPLATE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(TEMPLATE_DIR_DEFAULT));
    if !db.is_file() || !templates.join("attlib.dat").is_file() {
        eprintln!("SKIP: fixtures not present ({db:?}, {templates:?})");
        return None;
    }
    Some((db, templates))
}

fn env_gate() -> std::sync::MutexGuard<'static, ()> {
    static GATE: OnceLock<Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| Mutex::new(())).lock().expect("gate")
}

fn attr_str(store: &DirectStore, r: RefU64, key: &str) -> String {
    store
        .named_attmap(r)
        .ok()
        .and_then(|m| m.map.get(key).cloned())
        .map(|v| format!("{v:?}"))
        .unwrap_or_else(|| "-".into())
}

fn dump_node(store: &DirectStore, r: RefU64, depth: usize, lines: &mut Vec<String>) {
    if depth > 8 || lines.len() > 400 {
        return;
    }
    let noun = attr_str(store, r, "TYPE");
    let name = attr_str(store, r, "NAME");
    let keys = if matches!(noun.trim_matches('"'), "SELE" | "SPCO" | "SPEC") {
        format!(
            " QUES={} QUAL={} ANSW={} MAXA={} TANS={} DEFA={} TDEF={} CATR={}",
            attr_str(store, r, "QUES"),
            attr_str(store, r, "QUAL"),
            attr_str(store, r, "ANSW"),
            attr_str(store, r, "MAXA"),
            attr_str(store, r, "TANS"),
            attr_str(store, r, "DEFA"),
            attr_str(store, r, "TDEF"),
            attr_str(store, r, "CATR"),
        )
    } else {
        String::new()
    };
    lines.push(format!(
        "{:indent$}{} {} {}{keys}",
        "",
        noun.trim_matches('"'),
        r.0,
        name.trim_matches('"'),
        indent = depth * 2
    ));
    if let Ok(members) = store.members(r) {
        for m in members {
            dump_node(store, m, depth + 1, lines);
        }
    }
}

/// 普查模式：AMS_FILE 可覆盖目标文件（默认 ams0001_0001）；
/// 先打印 noun census 定身份，有 SPEC 才 dump 树。
#[test]
fn dump_spec_sele_tree() {
    let Some((db, templates)) = fixtures() else {
        return;
    };
    let _gate = env_gate();
    let cache = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(INDEX_DIR_ENV, cache.path()) };
    let schema = Arc::new(DirectSchema::open(&templates).expect("schema"));
    let store = DirectStore::new(schema, Arc::new(NoLocator));
    // dbnum 从文件名尾段数字取（acp7000_0001 → 7000）；取不到用 AMS_DBNUM 或 1。
    let dbnum: i32 = std::env::var("AMS_DBNUM")
        .ok()
        .and_then(|s| s.parse().ok())
        .or_else(|| {
            let stem = db.file_stem()?.to_str()?;
            let digits: String = stem
                .split('_')
                .next()?
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>().chars().rev().collect();
            digits.parse().ok()
        })
        .unwrap_or(1);
    let db_type = std::env::var("AMS_DBTYPE").unwrap_or_else(|_| "CATA".into());
    println!("probe: {} dbnum={dbnum} db_type={db_type}", db.display());
    store.pin(DbPin { dbnum, db_type: db_type.clone(), file: db.clone(), sesno: None, });
    let idx = store.indexes(dbnum).expect("indexes");
    // noun census：先定这个文件是什么库（SPEC=0 说明不是 CATA）。
    let mut census = idx.noun_census();
    census.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    println!("noun census (top15): {:?}", census.iter().take(15).collect::<Vec<_>>());
    let specs = idx.refnos_of_noun("SPEC", None);
    let seles = idx.refnos_of_noun("SELE", None);
    let spcos = idx.refnos_of_noun("SPCO", None);
    println!("census: SPEC={} SELE={} SPCO={}", specs.len(), seles.len(), spcos.len());
    for spec in specs.iter().take(3) {
        let mut lines = Vec::new();
        dump_node(&store, *spec, 0, &mut lines);
        println!("==== SPEC {} ({} lines) ====", spec.0, lines.len());
        for l in lines {
            println!("{l}");
        }
    }
    if let Some(spco) = spcos.first() {
        println!("==== SPCO {} ancestry ====", spco.0);
        let mut cur = *spco;
        for _ in 0..6 {
            let noun = attr_str(&store, cur, "TYPE");
            println!(
                "{} {} owner={} QUES={} QUAL={} ANSW={} TANS={} MAXA={}",
                noun.trim_matches('"'),
                cur.0,
                attr_str(&store, cur, "OWNER"),
                attr_str(&store, cur, "QUES"),
                attr_str(&store, cur, "QUAL"),
                attr_str(&store, cur, "ANSW"),
                attr_str(&store, cur, "TANS"),
                attr_str(&store, cur, "MAXA"),
            );
            let map = match store.named_attmap(cur) {
                Ok(m) => m,
                Err(_) => break,
            };
            let owner: RefU64 = map.get_owner().into();
            if owner == RefU64::default() || owner == cur {
                break;
            }
            cur = owner;
        }
    }
}

/// 端到端：真实 CATA 库上 `DirectSpecCatalog` 的回环验证——
#[test]
fn spec_catalog_roundtrip() {
    use aios_database::data_interface::direct_spec_catalog::DirectSpecCatalog;
    use pipe_model::SpecCatalog;
    let Some((db, templates)) = fixtures() else {
        return;
    };
    let _gate = env_gate();
    let cache = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(INDEX_DIR_ENV, cache.path()) };
    let schema = Arc::new(DirectSchema::open(&templates).expect("schema"));
    let store = Arc::new(DirectStore::new(schema, Arc::new(NoLocator)));
    let dbnum: i32 = std::env::var("AMS_DBNUM")
        .ok()
        .and_then(|s| s.parse().ok())
        .or_else(|| {
            let stem = db.file_stem()?.to_str()?;
            let digits: String = stem
                .split('_')
                .next()?
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>().chars().rev().collect();
            digits.parse().ok()
        })
        .unwrap_or(1);
    let db_type = std::env::var("AMS_DBTYPE").unwrap_or_else(|_| "CATA".into());
    store.pin(DbPin { dbnum, db_type, file: db.clone(), sesno: None, });
    let idx = store.indexes(dbnum).expect("indexes");
    let spcos = idx.refnos_of_noun("SPCO", None);
    let Some(spco) = spcos.first().copied() else {
        eprintln!("SKIP: no SPCO in {db:?} (not a CATA file?)");
        return;
    };
    let cat = DirectSpecCatalog::new(store.clone());
    assert!(cat.is_spco(spco), "sampled node must be SPCO");
    let qa = cat.derive_answers(spco).expect("derive_answers");
    println!("derived qa for SPCO {}: {:?}", spco.0, qa);
    assert!(!qa.is_empty());
    let ty = qa
        .iter()
        .find(|(k, _)| k == "TYPE")
        .map(|(_, v)| v.clone())
        .expect("TYPE pair in derived answers");

    // 找到该 SPCO 所在 SPEC：祖先链顶端（owner 链走到 noun==SPEC）。
    let mut spec = spco;
    for _ in 0..16 {
        let map = store.named_attmap(spec).expect("attmap");
        if map.get_type() == "SPEC" {
            break;
        }
        let owner: RefU64 = map.get_owner().into();
        if owner == RefU64::default() || owner == spec {
            panic!("SPCO ancestry never reaches SPEC");
        }
        spec = owner;
    }
    assert!(cat.root_selector(spec).is_some(), "SPEC root selector");
    let hit = cat.table_lookup(spec, &ty, &qa).expect("table_lookup round-trip");
    assert!(cat.is_spco(hit), "table_lookup must land on SPCO");
    let qa2 = cat.derive_answers(hit).expect("derive hit");
    println!("round-trip hit {}: {:?}", hit.0, qa2);
    assert_eq!(qa, qa2, "hit SPCO must carry equivalent answers");
}

/// 与 `direct_spec_catalog` 的匹配规则同形，但用真库原始区间逐键校验，
fn hit_bands_cover(store: &DirectStore, hit: RefU64, qa: &[(String, String)]) -> bool {
    let mut bands: Vec<(String, Option<String>, Option<f64>, Option<f64>)> = Vec::new();
    let mut node = hit;
    for _ in 0..16 {
        let Ok(map) = store.named_attmap(node) else {
            break;
        };
        let owner: RefU64 = map.get_owner().into();
        if owner == RefU64::default() || owner == node {
            break;
        }
        let Ok(omap) = store.named_attmap(owner) else {
            break;
        };
        let ques = match omap.map.get("QUES") {
            Some(aios_core::NamedAttrValue::WordType(s))
            | Some(aios_core::NamedAttrValue::StringType(s)) => s.clone(),
            _ => break,
        };
        let qual = match omap.map.get("QUAL") {
            Some(aios_core::NamedAttrValue::IntegerType(i)) => *i,
            _ => 0,
        };
        let key = if qual > 0 {
            format!("{ques}{qual}")
        } else if matches!(ques.as_str(), "PBOR" | "PSHA" | "PWID" | "PHEI") {
            format!("{ques}0")
        } else {
            ques
        };
        let tans = match map.map.get("TANS") {
            Some(aios_core::NamedAttrValue::WordType(s))
            | Some(aios_core::NamedAttrValue::StringType(s)) => Some(s.clone()),
            _ => None,
        };
        let num = |k: &str| match map.map.get(k) {
            Some(aios_core::NamedAttrValue::F32Type(f)) => Some(*f as f64),
            Some(aios_core::NamedAttrValue::IntegerType(i)) => Some(*i as f64),
            _ => None,
        };
        bands.push((key, tans, num("ANSW"), num("MAXA")));
        node = owner;
    }
    qa.iter().all(|(k, v)| {
        let Some((_, tans, answ, maxa)) = bands.iter().find(|(bk, ..)| bk == k) else {
            return true; // 命中链没问此键——无约束
        };
        if let Some(t) = tans {
            return t == "ANY" || t == v;
        }
        let (Some(lo), Ok(val)) = (answ, v.parse::<f64>()) else {
            return false;
        };
        let hi = maxa.unwrap_or(*lo);
        val >= lo - 0.001 && val <= hi + 0.001
    })
}

#[test]
fn spec_catalog_roundtrip_by_family() {
    use aios_database::data_interface::direct_spec_catalog::DirectSpecCatalog;
    use pipe_model::SpecCatalog;
    use std::collections::BTreeMap;
    let Some((db, templates)) = fixtures() else {
        return;
    };
    let _gate = env_gate();
    let cache = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(INDEX_DIR_ENV, cache.path()) };
    let schema = Arc::new(DirectSchema::open(&templates).expect("schema"));
    let store = Arc::new(DirectStore::new(schema, Arc::new(NoLocator)));
    let dbnum: i32 = std::env::var("AMS_DBNUM")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let db_type = std::env::var("AMS_DBTYPE").unwrap_or_else(|_| "CATA".into());
    store.pin(DbPin { dbnum, db_type, file: db.clone(), sesno: None, });
    let idx = store.indexes(dbnum).expect("indexes");
    let spcos = idx.refnos_of_noun("SPCO", None);
    if spcos.is_empty() {
        eprintln!("SKIP: no SPCO in {db:?}");
        return;
    }
    let cat = DirectSpecCatalog::new(store.clone());

    // SPCO → 所属 SPEC（owner 链走到 TYPE==SPEC）；走不到归孤儿。
    let spec_of = |mut node: RefU64| -> Option<RefU64> {
        for _ in 0..16 {
            let map = store.named_attmap(node).ok()?;
            if map.get_type() == "SPEC" {
                return Some(node);
            }
            let owner: RefU64 = map.get_owner().into();
            if owner == RefU64::default() || owner == node {
                return None;
            }
            node = owner;
        }
        None
    };
    let mut stats: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    let mut failures: Vec<String> = Vec::new();
    let mut orphans = 0u32;
    let mut derive_fail = 0u32;
    let mut sampled = 0u32;
    for (i, spco) in spcos.iter().copied().enumerate() {
        if i % 25 != 0 {
            continue; // 每 25 个抽 1 —— ~470 样本跨家族自然铺开
        }
        sampled += 1;
        let Some(qa) = cat.derive_answers(spco) else {
            derive_fail += 1;
            failures.push(format!("SPCO {} derive_answers=None", spco.0));
            continue;
        };
        let ty = qa
            .iter()
            .find(|(k, _)| k == "TYPE")
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| "<no-TYPE>".into());
        let Some(spec) = spec_of(spco) else {
            orphans += 1;
            continue;
        };
        let bucket = stats.entry(ty.clone()).or_default();
        match cat.table_lookup(spec, &ty, &qa) {
            Some(hit) => {
                let qa2 = cat.derive_answers(hit).unwrap_or_default();
                if qa2 == qa {
                    bucket.0 += 1;
                } else if hit_bands_cover(&store, hit, &qa) {
                    bucket.0 += 1;
                    println!("  ~equivalent {ty} SPCO {} → hit {} (band-cover)", spco.0, hit.0);
                } else {
                    bucket.1 += 1;
                    failures.push(format!("{ty} SPCO {} → hit {} 答卷不等价且不覆盖 in={qa:?} out={qa2:?}", spco.0, hit.0));
                }
            }
            None => {
                bucket.1 += 1;
                failures.push(format!("{ty} SPCO {} 直查落空 qa={qa:?}", spco.0));
            }
        }
    }

    println!("== family round-trip (sampled {sampled}, orphans {orphans}, derive_fail {derive_fail}) ==");
    for (fam, (p, f)) in &stats {
        println!("  {fam:<12} pass={p} fail={f}");
    }
    for f in &failures {
        println!("  FAIL {f}");
    }
    assert!(failures.is_empty(), "{} round-trip failures (see printout)", failures.len());
}

/// 1) `probe_writable_dbnums`：声明证据缺席 → 会话默认可写，`ACCESSDB=Read`/
///    `LREFO` 收窄 → 只读 + problem（DESI 文件面没有 DB 元素，证据在 CURD 上）；
///    断言返回 refno 的 dbnum 与属主库一致且不撞既有 refno。
#[test]
fn pipe_catalog_session_probe() {
    use aios_database::data_interface::direct_pipe_catalog::{ DirectPipeCatalog, probe_writable_dbnums, };
    use aios_database::data_interface::mdb_membership::{DESI_STYP, DbAccess, MdbDatabase};
    use pipe_model::PipeCatalog;
    let Some((db, templates)) = fixtures() else {
        return;
    };
    let _gate = env_gate();
    let cache = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(INDEX_DIR_ENV, cache.path()) };
    let schema = Arc::new(DirectSchema::open(&templates).expect("schema"));
    let store = Arc::new(DirectStore::new(schema, Arc::new(NoLocator)));
    let dbnum: i32 = std::env::var("AMS_DBNUM")
        .ok()
        .and_then(|s| s.parse().ok())
        .or_else(|| {
            let stem = db.file_stem()?.to_str()?;
            let digits: String = stem
                .split('_')
                .next()?
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>().chars().rev().collect();
            digits.parse().ok()
        })
        .unwrap_or(1);
    let db_type = std::env::var("AMS_DBTYPE").unwrap_or_else(|_| "CATA".into());
    store.pin(DbPin { dbnum, db_type, file: db.clone(), sesno: None, });

    // 1) 写权限探测：文件面没有 DB 元素（DESI 库里 refnos_of_noun("DB") 为空），
    //    证据在 CURD 声明元素上——probe 走声明 access 回调 + 文件可达性。
    let idx = store.indexes(dbnum).expect("indexes");
    let db_elements = idx.refnos_of_noun("DB", None);
    println!("dbnum={dbnum} DB elements: {db_elements:?}");
    let declared = MdbDatabase {
        dbnum: dbnum as u32,
        styp: DESI_STYP,
        proj: 0,
        declared_project_code: None,
        name: "forensics-declared".into(),
        path: Some(db.clone()),
        project: None,
        shadowed: Vec::new(),
    };
    let (writable, problems) = probe_writable_dbnums(&store, [declared.clone()].iter(), |_| None);
    println!("default writable={writable:?} problems={problems:?}");
    assert!(writable.contains(&dbnum), "evidence-absent declared db must default writable");
    assert!(problems.is_empty(), "readable bound file must not surface problems: {problems:?}");
    let (ro, ro_problems) = probe_writable_dbnums(&store, [declared.clone()].iter(), |_| {
        Some(DbAccess { access: Some("Read".into()),..Default::default() })
    });
    assert!(!ro.contains(&dbnum), "ACCESSDB=Read must be read-only");
    assert!(!ro_problems.is_empty(), "read-only narrowing must surface a problem");
    let (ro2, _) = probe_writable_dbnums(&store, [declared].iter(), |_| {
        Some(DbAccess { reference_only: true,..Default::default() })
    });
    assert!(!ro2.contains(&dbnum), "LREFO must be read-only");
    let owner_ref = idx
        .noun_census()
        .iter()
        .flat_map(|(h, _)| idx.refnos_of_noun_hash(*h, None))
        .next().expect("fixture db has elements");
    let cat = DirectPipeCatalog::new(store.clone(), writable.clone());
    let fresh = cat.alloc_refno(owner_ref);
    assert_ne!(fresh, RefU64::default(), "alloc_refno must not return nulref");
    if let Ok(resolved) = store.dbnum_of(fresh) {
        assert_eq!(resolved, dbnum, "allocated refno must land in the owner's db");
    }
    let exists = idx
        .noun_census()
        .iter()
        .flat_map(|(h, _)| idx.refnos_of_noun_hash(*h, None))
        .any(|r| r == fresh);
    assert!(!exists, "allocated refno collides with an existing element");
    let fresh2 = cat.alloc_refno(owner_ref);
    assert_ne!(fresh, fresh2, "allocations must be unique");
    println!("allocated {} / {} in dbnum={dbnum}", fresh.0, fresh2.0);
}

/// 端到端链路证明：真库 DirectStore → `DirectPipeCatalog` → `PipeModelService`
/// `rendered_batch_to_ele_operations` → `EleOperationData`——全链在真 AMS
/// 设计库上走一遍（AMS_FILE 默认 ams0001，可指 ams8000 DESI 库）。
///    属主同库（alloc 水位与 dbnum 路由生效）；
#[test]
fn pipe_service_end_to_end_on_real_db() {
    use aios_database::data_interface::direct_pipe_catalog::DirectPipeCatalog;
    use aios_database::data_interface::ele_ops::EleOperationDetail;
    use aios_database::data_interface::pipe_model_adapter::rendered_batch_to_ele_operations;
    use pipe_model::render::{EditOp, render_batch};
    use pipe_model::{Context, Flow, PipeCatalog, PipeModel, PipeModelService};
    use std::collections::BTreeSet;
    let Some((db, templates)) = fixtures() else {
        return;
    };
    let _gate = env_gate();
    let cache = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(INDEX_DIR_ENV, cache.path()) };
    let schema = Arc::new(DirectSchema::open(&templates).expect("schema"));
    let store = Arc::new(DirectStore::new(schema, Arc::new(NoLocator)));
    let dbnum: i32 = std::env::var("AMS_DBNUM")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let db_type = std::env::var("AMS_DBTYPE").unwrap_or_else(|_| "CATA".into());
    store.pin(DbPin { dbnum, db_type, file: db.clone(), sesno: None, });
    let idx = store.indexes(dbnum).expect("indexes");
    let writable: BTreeSet<i32> = [dbnum].into_iter().collect();
    let cat = DirectPipeCatalog::new(store.clone(), writable);
    let render_cat = DirectPipeCatalog::new(store.clone(), [dbnum].into_iter().collect());
    let pipes = idx.refnos_of_noun("PIPE", None);
    let pipe = pipes
        .iter()
        .copied()
        .find(|p| cat.attr(*p, "PSPE").is_some() && cat.attr(*p, "BORE").is_some());
    let Some(pipe) = pipe else {
        eprintln!("dbnum={dbnum} 里没有 PSPE+BORE 齐的 PIPE（共 {} 个），跳过", pipes.len());
        return;
    };
    let pipe_name = cat.name_of(pipe).unwrap_or_default();
    let brans_before: Vec<_> = cat
        .members_of(pipe)
        .into_iter()
        .filter(|m| cat.noun_of(*m).as_deref() == Some("BRAN"))
        .collect();
    println!("pipe={pipe_name} refno={} brans={:?}", pipe.0, brans_before.len());
    let ctx = Context { element: pipe, dbnum: dbnum as u32, flow: Flow::Forwards, end: None, };
    let service = PipeModelService::new(cat);
    let batch = service.create_branch(&ctx, pipe).expect("create_branch on real PIPE");
    assert!(!batch.ops.is_empty(), "create_branch 应产 op");
    let rendered = render_batch(&batch, &render_cat);
    let adds: Vec<_> = rendered
        .ops
        .iter()
        .filter_map(|op| match op {
            EditOp::Add(el) => Some(el),
            _ => None,
        })
        .collect();
    assert!(
        adds.iter()
            .any(|el| el.noun_name == "BRAN" && el.owner == pipe),
        "批里应有一条 Add(BRAN under 真 PIPE)；实际 ops={:?}",
        rendered
            .ops
            .iter()
            .map(|op| match op {
                EditOp::Add(el) => format!("Add({} owner={})", el.noun_name, el.owner.0),
                EditOp::Modify(_) => "Modify".into(),
                EditOp::Delete { .. } => "Delete".into(),
            })
            .collect::<Vec<_>>()
    );
    for el in &adds {
        assert_eq!(store.dbnum_of(el.refno).expect("allocated refno must decode a dbnum"), dbnum, "新建元素 refno 必须落在属主同库");
    }
    let bran_name = adds
        .iter()
        .find(|el| el.noun_name == "BRAN")
        .map(|el| el.name.clone())
        .unwrap_or_default();
    assert!(bran_name.starts_with(&format!("{pipe_name}/B")), "支管自动名应形如 {pipe_name}/B<n>，实际 {bran_name}");
    let ops = rendered_batch_to_ele_operations(&rendered, 999);
    assert!(
        ops.iter()
            .any(|o| matches!(o.detail, EleOperationDetail::Add(_))),
        "适配层应吐 EleOperationData::Add"
    );
    assert!(ops.iter().all(|o| o.sesno == 999), "sesno 透传");
    let (status, messages) = service.validate_fabrication(&ctx, pipe).expect("validate_fabrication on real PIPE");
    println!("validate_fabrication: {status:?} messages={}", messages.len());
}
