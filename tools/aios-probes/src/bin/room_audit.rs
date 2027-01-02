//! 房间归属复核：整库生成一遍（进程内 `mem`，与 `e3d_persist_smoke` 同一条生成路），冻生产那台房间计算器，
//! 逐件把生产判据的结论与判定器（`room::audit`：表面相交 + 体积求交）并排，统计生产判据错了多少。
//! --snapshot 只读本机隔离快照，跳过建表、生成和边写入，使用标准整库复核报告。
//! $env:AIOS_STORE_MODE="mem"; cargo run -p aios-probes --release --bin room_audit -- --dbnum 7997

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::Context;

use aios_database::model::memory_store::{ModelMemoryStore, ProjectionScope};
use aios_database::model::service::E3dModelService;
use aios_database::room::audit::{AuditClass, AuditRow, audit_records};

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let mut snapshot = false;
    let mut dbnum = 7997u32;
    let mut out: Option<PathBuf> = None;
    let mut limit_roots: Option<usize> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--snapshot" => snapshot = true,
            "--dbnum" => dbnum = args.next().context("--dbnum 少了取值")?.parse().context("--dbnum 不是数字")?,
            "--out" => out = Some(args.next().context("--out 少了取值")?.into()),
            "--limit-roots" => {
                limit_roots = Some(
                    args.next()
                        .context("--limit-roots 少了取值")?
                        .parse()
                        .context("--limit-roots 不是数字")?,
                )
            }
            other => anyhow::bail!("认不得的参数 {other}；只有 --snapshot、--dbnum <n>、--out <dir>、--limit-roots <n>"),
        }
    }
    anyhow::ensure!(
        aios_database::options::store_mode().is_durable() == snapshot,
        "快照复核需要 rocksdb 和 --snapshot，重新生成需要 mem"
    );
    anyhow::ensure!(
        !snapshot || (limit_roots.is_none() && out.is_none()),
        "快照只支持整库，使用标准复核目录"
    );
    anyhow::ensure!(
        aios_database::options::room_membership(),
        "{}：房间归属要编进 project_hd / project_hh 特性（aios-database 默认带 project_hd），且 DbOption 没关房间",
        aios_database::options::room_membership_off_reason()
    );
    let started = Instant::now();
    let db_option = aios_core::get_db_option();
    if snapshot {
        let port: u16 = std::env::var("ROOM_AUDIT_SNAPSHOT_PORT")?.parse()?;
        let url = format!("ws://{}:{port}", std::net::Ipv4Addr::LOCALHOST);
        aios_core::SUL_DB.connect(url.as_str()).await?;
        aios_core::SUL_DB
            .signin(surrealdb::opt::auth::Root {
                username: &db_option.v_user,
                password: &db_option.v_password,
            })
            .await?;
    } else {
        aios_core::SUL_DB.connect("mem://").await?;
    }
    aios_core::SUL_DB
        .use_ns(&db_option.surreal_ns)
        .use_db(&db_option.project_name)
        .await?;
    if !snapshot {
        aios_core::SUL_DB
            .query(aios_database::model::inst_relate::INST_RELATE_INDEX_SQL)
            .await?
            .check()?;
    }

    // 与 `bootstrap` 启动段同一步：装常驻房间模型，再记结局（生命周期由它从「未评估」改成 Ready / Degraded）。
    let init = aios_database::room::resident::rebuild_resident_model(aios_database::room::load::RoomLoadPolicy::Reuse).await;
    aios_database::room::resident::record_startup_init(init.as_ref()).await;
    let init = init.context("装常驻房间模型")?;
    println!("ROOMS expected_dbnums={:?} 用时={:?}", init.expected_dbnums(), started.elapsed());
    if snapshot {
        use aios_database::room::audit_ledger::{runs::detail, start};
        let ticket = start(dbnum).await?;
        println!("RUN {} roots={}", ticket.run_id, ticket.roots);
        loop {
            let summary = detail(&ticket.run_id)?;
            match summary["status"].as_str() {
                Some("queued" | "running" | "finalizing") => tokio::time::sleep(std::time::Duration::from_secs(2)).await,
                Some("completed") => {
                    println!("{summary}");
                    return Ok(());
                }
                _ => anyhow::bail!("整库复核中止 {summary}"),
            }
        }
    }
    let out = out.unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../output")
            .join(format!("room-audit-{dbnum}-{}", chrono::Local::now().format("%Y%m%d")))
    });

    let rooms_at = started.elapsed();

    // 与生产 `model_refresh` 同口径：开工冻一台计算器传进生成，bake 时就按生产房间关卡写边；复核用同一台。
    let calculator = std::sync::Arc::new(
        aios_database::room::edge_recompute::frozen_room_calculator()?
            .with_context(|| format!("冻不出房间计算器：{}", aios_database::options::room_membership_off_reason()))?,
    );
    let service = E3dModelService::from_current().await.context("打开生成服务")?;
    let mut roots = service
        .generation_roots_of(dbnum)
        .await
        .with_context(|| format!("枚举 {dbnum} 的生成根（ZONE）"))?;
    if let Some(limit) = limit_roots {
        roots.truncate(limit);
    }
    let report = service
        .generate_and_persist_roots(
            dbnum,
            &roots,
            aios_database::store_ops::geom_error::GeometryFailurePolicy::BestEffortFallback,
            Some(calculator.clone()),
        )
        .await
        .with_context(|| format!("生成 {dbnum}"))?;
    println!(
        "GENERATE dbnum={dbnum} roots={} upserted={} failed={}",
        roots.len(),
        report.upserted,
        report.failed
    );
    let generated_at = started.elapsed();

    let store = ModelMemoryStore::global();
    let mut seen = BTreeSet::new();
    let mut records = Vec::new();
    let store_roots: Vec<_> = store
        .roots(ProjectionScope::Current)
        .into_iter()
        .filter(|root| root.dbno() == dbnum)
        .collect();
    for root in &store_roots {
        for record in store.records_of_root(ProjectionScope::Current, *root) {
            if seen.insert(record.record_id.clone()) {
                records.push(record);
            }
        }
    }
    anyhow::ensure!(!records.is_empty(), "内存投影里没有 {dbnum} 的记录");
    let audit = tokio::task::block_in_place(|| audit_records(&calculator, &records));
    let audited_at = started.elapsed();

    let counts = audit.class_counts();
    let open = audit.open_panels();
    std::fs::create_dir_all(&out).with_context(|| format!("建 {}", out.display()))?;
    let summary = serde_json::json!({
        "dbnum": dbnum,
        "limit_roots": limit_roots,
        "generation_roots": roots.len(),
        "store_roots": store_roots.len(),
        "records": audit.records,
        "pairs": audit.rows.len(),
        "classes": counts.iter().map(|(class, n)| (format!("{class:?}"), *n)).collect::<std::collections::BTreeMap<_, _>>(),
        // 逐（记录, 候选面板片）计：生产写了边的行数 / 判定器认作成员的行数（未按构件合并）。
        "production_member_rows": audit.rows.iter().filter(|row| row.production.is_some()).count(),
        "oracle_member_rows": audit.rows.iter().filter(|row| row.relation.is_member() == Some(true)).count(),
        "open_panel_pieces": open.len(),
        "open_panels": open.iter().map(|(panel, piece)| format!("{panel}#{piece}")).collect::<Vec<_>>(),
        "record_failures": audit.failures.len(),
        "record_failure_examples": audit.failures.iter().take(50).collect::<Vec<_>>(),
        "room_definition_version": calculator.definition_version(),
        "missing_panels": calculator.missing_panel_refnos().iter().map(ToString::to_string).collect::<Vec<_>>(),
        "timings_s": {
            "rooms": rooms_at.as_secs_f64(),
            "generate": (generated_at - rooms_at).as_secs_f64(),
            "audit": (audited_at - generated_at).as_secs_f64(),
            "total": audited_at.as_secs_f64(),
        },
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
    });
    std::fs::write(out.join("summary.json"), serde_json::to_string_pretty(&summary)?)?;
    let mut csv = std::io::BufWriter::new(std::fs::File::create(out.join("diffs.csv"))?);
    writeln!(
        csv,
        "element,label,panel,piece,room_num,production,production_relation,production_fraction,relation,panel_closed,overlap_fraction,overlap_error,class"
    )?;
    for row in audit.rows.iter().filter(|row| row.class != AuditClass::Agree) {
        writeln!(csv, "{}", csv_line(row))?;
    }
    csv.flush()?;

    println!(
        "AUDIT records={} pairs={} failures={} open_panel_pieces={} 用时={:?}",
        audit.records,
        audit.rows.len(),
        audit.failures.len(),
        open.len(),
        audited_at - generated_at
    );
    for (class, n) in &counts {
        println!("  CLASS {class:?} {n}");
    }
    println!("OUT {}", out.display());
    aios_database::bench_probe::dump(&format!("room_audit dbnum={dbnum}"));
    Ok(())
}

fn csv_line(row: &AuditRow) -> String {
    let field = |value: String| {
        if value.contains([',', '"', '\n', '\r']) {
            format!("\"{}\"", value.replace('"', "\"\""))
        } else {
            value
        }
    };
    [
        row.element.clone(),
        row.label.clone(),
        row.panel.clone(),
        row.piece.to_string(),
        row.room_num.clone(),
        row.production.map(|edge| edge.inside_count.to_string()).unwrap_or_default(),
        row.production
            .and_then(|edge| edge.relation)
            .map(|relation| relation.as_str().to_string())
            .unwrap_or_default(),
        row.production
            .and_then(|edge| edge.overlap_fraction)
            .map(|f| format!("{f:.6}"))
            .unwrap_or_default(),
        format!("{:?}", row.relation),
        row.panel_closed.to_string(),
        row.overlap_fraction.map(|f| format!("{f:.6}")).unwrap_or_default(),
        row.overlap_error.clone().unwrap_or_default(),
        format!("{:?}", row.class),
    ]
    .into_iter()
    .map(field)
    .collect::<Vec<_>>()
    .join(",")
}
