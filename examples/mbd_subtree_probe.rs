//! 联调探针：把一批元素（与它们的子树）的**原始属性**从 E3D `.dat` 直读打成 JSONL，一行一个元素。
//! 用来核对「宿主视图里没有的东西，库里到底有没有」——例如支架下 SCTN 的 `SPRE` 是 Nulref、悬空还是读得到。
//!
//! 开库方式与 `mbd_object_dump` 相同（`--db` 可重复、`--scan-dir` 按给出的顺序链式解析、挂 DICT 库的 UDA）。
//!
//! ```powershell
//! cargo run --example mbd_subtree_probe -- --db …\ams7999_0001 --scan-dir …\ams000 --scan-dir …\acp000 `
//!     --refno 24383_80213 --support --attr SPRE --attr GTYP --attr JUSL --attr POSS --attr POSE --out probe.jsonl
//! ```
//!
//! 每个 `--refno`（或 `--refno-file` 里一行一个）先出一行 `kind = "root"`：统一端点的判型结果（标注类型、归属对象、
//! SITE / ZONE、判型说明）或判不出的原因；再深度优先、文件原序出它的子树，每个元素一行 `kind = "element"`：
//! 类型、存名、属主、深度，`--attr` 点名的属性（`--all-attrs` 时是模板里的全部属性）按 `DescriptorValue` 的文本给，
//! 读不到的写 `!unknown`（模板里没有）或 `!error: …`；值是引用的另在 `refs` 里给目标存不存在、类型与存名。
//! `--support` 时支架的根按 `support_parts` 取（ZONE 级 STRU + 配对的 REST 都走），与支架视图的范围一致。

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use aios_database::data_interface::direct_store::TEMPLATE_DIR_ENV;
use aios_database::fast_model::e3d_model_service::parse_refno;
use aios_database::mbd::host::{ChainedDbResolver, noun_of, soft};
use aios_database::mbd::object::{MbdTypeRules, support_parts};
use aios_database::mbd::{classify_with, wire_refno};
use clap::Parser;
use e3d_io::db_element::{
    DbElement, DbElementError, DbFilePin, DbFileResolver, DbSet, template_file_for,
};
use e3d_io::record::descriptor::DescriptorValue;
use e3d_io::uda_catalog::UdaCatalog;
use e3d_model::db_discovery::DirectoryDbResolver;

const TEMPLATE_DIR_DEFAULT: &str = r"E:\reverse\e3d\shadow_e3d31_aps_all";
const MAX_DEPTH: usize = 64;

#[derive(Parser, Debug)]
#[command(
    name = "mbd_subtree_probe",
    about = "E3D .dat → 元素子树的原始属性（JSONL），MBD 联调探针"
)]
struct Args {
    /// DESI 库文件，可重复
    #[arg(long, required = true)]
    db: Vec<PathBuf>,
    /// 目录库所在目录（可重复，按给出的顺序链式解析）
    #[arg(long = "scan-dir")]
    scan_dirs: Vec<PathBuf>,
    /// 模板目录（attlib.dat / desvir.dat …）
    #[arg(long = "template-dir")]
    template_dir: Option<PathBuf>,
    /// 元素 refno，可重复
    #[arg(long)]
    refno: Vec<String>,
    /// 一行一个 refno 的文件
    #[arg(long = "refno-file")]
    refno_file: Option<PathBuf>,
    /// 要读的属性名，可重复
    #[arg(long)]
    attr: Vec<String>,
    /// 读模板里的全部属性（忽略 --attr）
    #[arg(long = "all-attrs")]
    all_attrs: bool,
    /// 子树深度上限（0 = 只读元素自己）
    #[arg(long, default_value_t = MAX_DEPTH)]
    depth: usize,
    /// 支架：根按 support_parts 取（STRU + 配对的 REST）
    #[arg(long)]
    support: bool,
    /// 不挂 DICT 库的 UDA 定义
    #[arg(long = "no-uda")]
    no_uda: bool,
    /// 输出 JSONL
    #[arg(long)]
    out: PathBuf,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let templates = args
        .template_dir
        .clone()
        .or_else(|| std::env::var_os(TEMPLATE_DIR_ENV).map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(TEMPLATE_DIR_DEFAULT));
    anyhow::ensure!(
        templates.join("attlib.dat").is_file(),
        "模板目录 {} 里没有 attlib.dat",
        templates.display()
    );
    let attlib = Arc::new(
        e3d_attlib::AttlibData::parse_file(templates.join("attlib.dat"))
            .map_err(|error| anyhow::anyhow!("parse attlib.dat: {error}"))?,
    );
    let mut resolvers = Vec::with_capacity(args.scan_dirs.len());
    for dir in &args.scan_dirs {
        resolvers.push(DirectoryDbResolver::scan(
            std::slice::from_ref(dir),
            &templates,
        )?);
    }
    let uda = (!args.no_uda && !resolvers.is_empty()).then(|| {
        let mut merged = UdaCatalog::default();
        for resolver in &resolvers {
            let (catalog, _) =
                resolver.uda_catalog(&resolver.dbnos_of_type("DICT"), &templates, &attlib);
            merged.merge_in_order(catalog);
        }
        Arc::new(merged)
    });
    let chain = ChainedDbResolver(
        resolvers
            .into_iter()
            .map(|resolver| Box::new(resolver) as Box<dyn DbFileResolver>)
            .collect(),
    );
    let mut set = DbSet::with_resolver(attlib, Box::new(chain)).with_element_cache();
    if let Some(uda) = uda {
        set = set.with_uda_catalog(uda);
    }
    for file in &args.db {
        set.add_db(DbFilePin {
            file: file.clone(),
            template: template_file_for(&templates, "DESI")?,
            db_type: Some("DESI".to_string()),
            sesno: None,
        })?;
    }
    let set = Arc::new(set);
    let rules = MbdTypeRules::current();

    let mut refnos = args.refno.clone();
    if let Some(file) = &args.refno_file {
        refnos.extend(
            std::fs::read_to_string(file)?
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string),
        );
    }
    anyhow::ensure!(!refnos.is_empty(), "没有 refno（--refno 或 --refno-file）");

    let mut out = std::io::BufWriter::new(std::fs::File::create(&args.out)?);
    let mut elements = 0usize;
    for raw in &refnos {
        let refno = parse_refno(raw)?;
        let id = wire_refno(refno);
        let element = set.element(refno);
        let mut root = serde_json::json!({ "kind": "root", "root": id });
        let mut walk_roots = vec![element.clone()];
        match classify_with(&set, refno, &rules) {
            Ok(classified) => {
                root["annotation_type"] = serde_json::json!(classified.annotation_type);
                root["subject_refno"] = serde_json::json!(classified.subject_wire_refno());
                root["subject_noun"] = serde_json::json!(classified.subject_noun);
                root["subject_name"] = serde_json::json!(classified.subject_name);
                root["site"] = serde_json::json!(classified.site_name);
                root["zone"] = serde_json::json!(classified.zone_name);
                root["notes"] = serde_json::json!(classified.notes);
                if args.support {
                    let subject = set.element(classified.subject_refno);
                    match support_parts(&subject) {
                        Ok(Some(parts)) => {
                            root["supp_name"] = serde_json::json!(parts.name);
                            let whole = parts.suppo.clone().or(parts.supp.clone());
                            walk_roots = match whole {
                                Some(whole) => vec![whole],
                                None => parts
                                    .stru
                                    .iter()
                                    .chain(parts.rest.iter())
                                    .cloned()
                                    .collect(),
                            };
                            root["walk_roots"] = serde_json::json!(
                                walk_roots
                                    .iter()
                                    .map(|root| wire_refno(root.refno()))
                                    .collect::<Vec<_>>()
                            );
                        }
                        Ok(None) => root["support_parts"] = serde_json::json!("none"),
                        Err(error) => {
                            root["support_parts"] = serde_json::json!(format!("!error: {error}"))
                        }
                    }
                }
            }
            Err(error) => root["classify_error"] = serde_json::json!(error.to_string()),
        }
        writeln!(out, "{root}")?;
        for walk_root in &walk_roots {
            walk(&set, &id, walk_root, 0, &args, &mut out, &mut elements)?;
        }
    }
    out.flush()?;
    println!(
        "{} root(s), {elements} element(s) -> {}",
        refnos.len(),
        args.out.display()
    );
    Ok(())
}

fn walk(
    set: &Arc<DbSet>,
    root: &str,
    element: &DbElement,
    depth: usize,
    args: &Args,
    out: &mut impl Write,
    count: &mut usize,
) -> anyhow::Result<()> {
    writeln!(out, "{}", describe(set, root, element, depth, args))?;
    *count += 1;
    if depth >= args.depth.min(MAX_DEPTH) {
        return Ok(());
    }
    let members: Vec<DbElement> = match element.members() {
        Ok(members) => members.collect(),
        Err(_) => return Ok(()),
    };
    for member in members {
        walk(set, root, &member, depth + 1, args, out, count)?;
    }
    Ok(())
}

fn text<T: std::fmt::Display>(result: Result<T, DbElementError>) -> String {
    match result {
        Ok(value) => value.to_string(),
        Err(error) => format!("!error: {error}"),
    }
}

fn describe(
    set: &Arc<DbSet>,
    root: &str,
    element: &DbElement,
    depth: usize,
    args: &Args,
) -> serde_json::Value {
    let mut line = serde_json::json!({
        "kind": "element",
        "root": root,
        "refno": wire_refno(element.refno()),
        "depth": depth,
        "noun": text(noun_of(element)),
        "name": element.stored_name().ok().flatten(),
    });
    if let Ok(Some(owner)) = element.owner() {
        line["owner"] = serde_json::json!(wire_refno(owner.refno()));
        line["owner_noun"] = serde_json::json!(noun_of(&owner).ok());
    }
    let names: Vec<String> = if args.all_attrs {
        element.attribute_names().unwrap_or_default()
    } else {
        args.attr.clone()
    };
    let mut attrs = BTreeMap::new();
    let mut refs = BTreeMap::new();
    for name in names {
        let value = match element.attribute(&name) {
            Ok(Some(value)) => {
                let targets: Vec<e3d_io::refno::RefNo> = match &value {
                    DescriptorValue::RefNo(target) => vec![*target],
                    DescriptorValue::RefNoArray(targets) => targets.clone(),
                    _ => Vec::new(),
                };
                if !targets.is_empty() {
                    let described: Vec<serde_json::Value> = targets
                        .iter()
                        .map(|target| {
                            let pointed = set.element(*target);
                            serde_json::json!({
                                "target": target.to_string(),
                                "null": target.word0 == 0 && target.word1 == 0,
                                "exists": soft(pointed.exists()).ok().flatten(),
                                "noun": soft(noun_of(&pointed)).ok().flatten(),
                                "name": soft(pointed.stored_name()).ok().flatten().flatten(),
                            })
                        })
                        .collect();
                    refs.insert(name.clone(), serde_json::json!(described));
                }
                value.to_string()
            }
            Ok(None) => "!absent".to_string(),
            Err(DbElementError::UnknownAttribute { .. }) => "!unknown".to_string(),
            Err(error) => format!("!error: {error}"),
        };
        attrs.insert(name, value);
    }
    line["attrs"] = serde_json::json!(attrs);
    if !refs.is_empty() {
        line["refs"] = serde_json::json!(refs);
    }
    line
}
