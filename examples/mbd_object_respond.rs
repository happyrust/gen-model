//! 离线端点：对一批 refno 走 `GET /api/mbd/v2/object/{refno}` 的同一条主体
//! （`web_service::mbd::respond_object`：判型 → 归属对象视图 → 求解 → 状态码与正文），把每个答复原样落盘。
//! 不起服务、不连库，只读 E3D `.dat`——改了宿主或求解器之后，用它在整批对象上重放，不必换掉正在跑的后端。
//!
//! 与服务端只差「怎么开 `DbSet`」：这里与 `mbd_object_dump` 相同（`--db` 钉设计库，`--scan-dir` 按给出的顺序链式
//! 解析目录库，挂 DICT 库的 UDA），服务端按 MDB 声明开。所以 `meta.source_version` 里读过的库清单可能与服务端不同，
//! 其余应当逐字节相同（2026-11-11 在 AMS 上对过，见 plant3d-web `docs/verification/mbd-live-sweep-2026-11-11/`）。
//! 判型规则取当前目录 `DbOption.toml` 的 `[mbd_type_rules]`，没写就是缺省表。
//!
//! ```powershell
//! cargo run --example mbd_object_respond -- --db …\ams000\ams7999_0001 --db …\ams000\ams7997_0001 `
//!     --scan-dir …\ams000 --scan-dir …\acp000 --scan-dir …\ZDJ000 `
//!     --refno 24383_69033 --refno-file refnos.txt --out-dir target\mbd-respond
//! ```
//!
//! 产物：`<out-dir>\<w0_w1>.json` 是正文（200 是 V2 数据包，其余是错误信封 `{ code, message, detail }`），文件名按给的
//! refno 归一成 `w0_w1`；`<out-dir>\index.jsonl` 一行一个 `{ refno, status, bytes, ms }`。plant3d-web 的
//! `scripts/mbd-live-sweep.mjs --payload-dir <out-dir>` 可以直接拿这个目录过前端的契约、映射与排版。

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use aios_database::data_interface::direct_store::TEMPLATE_DIR_ENV;
use aios_database::fast_model::e3d_model_service::parse_refno;
use aios_database::mbd::host::ChainedDbResolver;
use aios_database::mbd::wire_refno;
use aios_database::web_service::ApiError;
use aios_database::web_service::mbd::respond_object;
use axum::response::IntoResponse;
use clap::Parser;
use e3d_io::db_element::{DbFilePin, DbFileResolver, DbSet, template_file_for};
use e3d_io::uda_catalog::UdaCatalog;
use e3d_model::db_discovery::DirectoryDbResolver;
use futures::StreamExt;

const TEMPLATE_DIR_DEFAULT: &str = r"E:\reverse\e3d\shadow_e3d31_aps_all";

#[derive(Parser, Debug)]
#[command(
    name = "mbd_object_respond",
    about = "E3D .dat → GET /api/mbd/v2/object/{refno} 的答复（离线重放，不起服务）"
)]
struct Args {
    /// DESI 库文件（如 ams7999_0001），可重复
    #[arg(long, required = true)]
    db: Vec<PathBuf>,
    /// 目录库所在目录（可重复，按给出的顺序链式解析，第一个答得出的为准）
    #[arg(long = "scan-dir")]
    scan_dirs: Vec<PathBuf>,
    /// 模板目录（attlib.dat / desvir.dat / dicvir.dat …）
    #[arg(long = "template-dir")]
    template_dir: Option<PathBuf>,
    /// 被选中的元素 refno（`24383/69027` 或 `24383_69027`），可重复
    #[arg(long)]
    refno: Vec<String>,
    /// 一行一个 refno 的文件
    #[arg(long = "refno-file")]
    refno_file: Option<PathBuf>,
    /// 输出目录
    #[arg(long = "out-dir")]
    out_dir: PathBuf,
    /// 同时在算的对象数
    #[arg(long, default_value_t = 1)]
    jobs: usize,
    /// 不挂 DICT 库的 UDA 定义
    #[arg(long = "no-uda")]
    no_uda: bool,
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let templates = args
        .template_dir
        .clone()
        .or_else(|| std::env::var_os(TEMPLATE_DIR_ENV).map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(TEMPLATE_DIR_DEFAULT));
    anyhow::ensure!(
        templates.join("attlib.dat").is_file(),
        "模板目录 {} 里没有 attlib.dat（--template-dir 或 {TEMPLATE_DIR_ENV}）",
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
            let (catalog, unreadable) =
                resolver.uda_catalog(&resolver.dbnos_of_type("DICT"), &templates, &attlib);
            for (dbno, file, error) in unreadable {
                eprintln!("DICT {dbno}（{}）读不开：{error}", file.display());
            }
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
    std::fs::create_dir_all(&args.out_dir)?;
    let index = std::sync::Mutex::new(std::io::BufWriter::new(std::fs::File::create(
        args.out_dir.join("index.jsonl"),
    )?));

    let total = refnos.len();
    let started = Instant::now();
    let mut by_status = std::collections::BTreeMap::<u16, usize>::new();
    let mut answers = futures::stream::iter(refnos.into_iter().map(|raw| {
        let set = set.clone();
        async move {
            let began = Instant::now();
            let (id, response) = match parse_refno(&raw) {
                Ok(parsed) => (
                    wire_refno(parsed),
                    respond_object(set, parsed, raw.clone())
                        .await
                        .into_response(),
                ),
                Err(error) => (
                    raw.replace('/', "_"),
                    ApiError::bad_request(format!("refno `{raw}` 无法解析：{error:#}"))
                        .into_response(),
                ),
            };
            let status = response.status().as_u16();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX).await;
            (raw, id, status, body, began.elapsed().as_millis())
        }
    }))
    .buffer_unordered(args.jobs.max(1));
    let mut done = 0usize;
    while let Some((raw, id, status, body, ms)) = answers.next().await {
        let body = body.map_err(|error| anyhow::anyhow!("{raw}: 读正文失败：{error}"))?;
        std::fs::write(args.out_dir.join(format!("{id}.json")), &body)?;
        writeln!(
            index.lock().unwrap(),
            "{}",
            serde_json::json!({ "refno": raw, "file": format!("{id}.json"), "status": status, "bytes": body.len(), "ms": ms })
        )?;
        *by_status.entry(status).or_default() += 1;
        done += 1;
        if done % 500 == 0 {
            eprintln!("{done}/{total} … {:.0}s", started.elapsed().as_secs_f64());
        }
    }
    index.lock().unwrap().flush()?;
    println!(
        "{total} answer(s) in {:.1}s -> {}（按状态码：{by_status:?}）",
        started.elapsed().as_secs_f64(),
        args.out_dir.display()
    );
    Ok(())
}
