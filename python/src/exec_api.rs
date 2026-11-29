//! 执行层（`aios_db.incr` / `aios_db.model` / `aios_db.room` / `aios_db.spatial`）：
//! mutating 管线（部分只读观察函数如 `resolve_window` / `queue_status` /
//! `room.code` / `spatial.status` 放宽为连接层可用；`release_source_handles`
//! 同样只要求已连接，用来丢掉缓存的源文件句柄，不写库）。
//!
//! 三层守护的最后一层：这些函数在 `full_init` 之前一律报错。`full_init` 拿的是
//! 与 `run_app`/`run_cli` 同一把单实例锁——同一个运行目录里服务还在跑时
//! `full_init` 直接失败，这不是缺陷而是防线（两个进程并发驱动同一批 staging
//! 窗口 / 队列 / pending 表会互踩）。锁按运行目录隔离，跨运行目录的同工程互踩
//! 由下面的 `conflicting_services` 探测拦；内存模式整个不拿锁（各连各的
//! kv-mem，没有共享的持久状态）。初始化序列严格对齐 `run_cli` 前置段，不自创
//! 第二套。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use aios_core::{RefU64, RefnoEnum};
use anyhow::Context;
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use pythonize::depythonize;
use serde_json::{Value, json};

use crate::{CONNECTED, anyhow_to_py, ensure_connected, pythonized, runtime};

static FULL_INIT: AtomicBool = AtomicBool::new(false);

fn ensure_full() -> PyResult<()> {
    if FULL_INIT.load(Ordering::SeqCst) {
        Ok(())
    } else {
        Err(PyRuntimeError::new_err(
            "执行层未初始化：先停掉 gen-model 服务，再调用 aios_db.full_init(config, cwd=仓库根)。\
             （mutating 管线与在跑服务并发会互踩暂存窗口/队列/pending 表，单实例锁就是防这个的）",
        ))
    }
}

fn parse_refno(refno: &str) -> RefnoEnum {
    RefnoEnum::from(refno.trim())
}

fn parse_refnos(refnos: Vec<String>) -> Vec<RefnoEnum> {
    refnos.iter().map(|refno| parse_refno(refno)).collect()
}

fn clean_refno_text(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('=')
        .trim_start_matches("pe:")
        .trim_start_matches('=')
        .to_string()
}

fn parse_refno_enum(raw: &str) -> anyhow::Result<RefnoEnum> {
    let cleaned = clean_refno_text(raw);
    let refu = RefU64::from_str(&cleaned).map_err(|error| {
        anyhow::anyhow!("refno 格式非法（{error}）——期待 a/b、a_b、=a/b 或 pe:a_b: {raw}")
    })?;
    Ok(RefnoEnum::from(refu))
}

const MAX_MODEL_RECORDS_ROOTS: usize = 64;

/// 复刻 `on_demand_model::root_failure_is_retryable`（原函数与 `RESIDENT_MODEL_UPDATING` 为 `pub(crate)`）：
/// 按领域错误类型判断根失败是否适合重试。
fn root_failure_is_retryable(error: &anyhow::Error) -> bool {
    use aios_database::data_interface::batch_scheduler::{DbnumIngestState, dbnum_ingest_state};
    use aios_database::data_interface::direct_store::DirectStoreError;
    use aios_database::data_interface::initialization_phase::InitializationNotReady;
    use aios_database::data_interface::on_demand_model::{
        ModelGenerationInProgress, ModelStaleAfterGeneration,
    };
    use aios_database::fast_model::model_memory_store::OverlayRejected;

    fn caused_by<T: std::error::Error + Send + Sync + 'static>(error: &anyhow::Error) -> bool {
        error.downcast_ref::<T>().is_some()
            || error
                .chain()
                .any(|cause| cause.downcast_ref::<T>().is_some())
    }

    caused_by::<ModelGenerationInProgress>(error)
        || caused_by::<ModelStaleAfterGeneration>(error)
        || caused_by::<InitializationNotReady>(error)
        || caused_by::<OverlayRejected>(error)
        || error.chain().any(|cause| {
            let text = cause.to_string();
            text.starts_with("RESIDENT_MODEL_UPDATING")
                || match cause.downcast_ref::<DirectStoreError>() {
                    Some(DirectStoreError::Session { .. }) => true,
                    Some(DirectStoreError::NoFileForDbnum { dbnum }) => {
                        !matches!(dbnum_ingest_state(*dbnum as u32), DbnumIngestState::Settled)
                    }
                    _ => false,
                }
                // `e3d_io::DbElementError::Open { .. }` 在 Display 中固定格式化为 `open <path>: <detail>`
                // （aios-py 未直接依赖 e3d_io 且 aios_database 未重导出该错误类型）。
                || (text.starts_with("open ") && text.contains(": "))
        })
}

fn publication_state_of(generation_root: &str, model_available: bool) -> Value {
    use aios_database::data_interface::model_root_ledger;
    use aios_database::data_interface::refno_route::refno_dbnum;
    use aios_database::fast_model::e3d_model_service::parse_refno as parse_e3d_refno;
    use aios_database::fast_model::model_memory_store::{ModelMemoryStore, ProjectionScope};

    let mut summary = json!({ "root_refno": generation_root });
    let cleaned = clean_refno_text(generation_root);
    let parsed_e3d = parse_e3d_refno(&cleaned).ok();
    let parsed_enum = parse_refno_enum(&cleaned).ok();
    let store = ModelMemoryStore::global();
    let projection = parsed_e3d.and_then(|root| {
        let receipt = store.receipt(ProjectionScope::Current, root)?;
        let acked = store
            .publication_ack(ProjectionScope::Current, root)
            .is_some();
        Some((receipt, acked))
    });
    let ledger = parsed_enum.and_then(|root_enum| {
        let dbnum = refno_dbnum(root_enum.refno())?;
        model_root_ledger::entry(dbnum, root_enum)
    });
    let fallback = if model_available { "ready" } else { "empty" };
    let publication_status = match (&projection, &ledger) {
        (Some((_, true)), _) => "ready",
        (Some((_, false)), _) => "stale",
        (None, Some(entry)) if !entry.is_settled() => "stale",
        _ => fallback,
    };
    if let Some(object) = summary.as_object_mut() {
        object.insert("publication_status".into(), json!(publication_status));
        if let Some((receipt, _)) = &projection {
            object.insert("source_sesno".into(), json!(receipt.source_sesno));
            object.insert("published_via".into(), json!(receipt.published_via));
            object.insert(
                "published_geometry_count".into(),
                json!(receipt.geometry_count),
            );
        }
        if let Some(entry) = &ledger {
            object.insert("status".into(), json!(entry.status_label()));
            if let Some(error) = entry.error() {
                object.insert("last_error".into(), json!(error));
            }
        }
    }
    summary
}

fn append_publication_state(payload: &mut Value, generation_root: &str) -> anyhow::Result<()> {
    let object = payload
        .as_object_mut()
        .context("model generate response is not an object")?;
    let model_available = object
        .get("model_available")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let summary = publication_state_of(generation_root, model_available);
    if let Some(error) = summary.get("last_error").cloned() {
        object.insert("last_error".into(), error);
    }
    object.insert(
        "publication_status".into(),
        summary["publication_status"].clone(),
    );
    object.insert("root_summaries".into(), json!([summary]));
    Ok(())
}

fn generation_root_sesnos(roots: &[String]) -> Vec<Option<u32>> {
    let parsed: Vec<Option<_>> = roots
        .iter()
        .map(|root| {
            aios_database::fast_model::e3d_model_service::parse_refno(&clean_refno_text(root)).ok()
        })
        .collect();
    let known: Vec<_> = parsed.iter().flatten().copied().collect();
    let mut sesnos = aios_database::fast_model::model_memory_store::ModelMemoryStore::global()
        .receipt_sesnos(
            aios_database::fast_model::model_memory_store::ProjectionScope::Current,
            &known,
        )
        .into_iter();
    parsed
        .into_iter()
        .map(|root| root.and_then(|_| sesnos.next().flatten()))
        .collect()
}

fn unresolved_slots_json(
    slots: &[aios_database::data_interface::group_membership::UnresolvedSlot],
) -> Vec<Value> {
    slots
        .iter()
        .map(|slot| {
            json!({
                "via": RefnoEnum::from(slot.via),
                "target": slot.target.map(RefnoEnum::from),
                "reason": slot.reason.as_str(),
            })
        })
        .collect()
}

async fn db_option() -> anyhow::Result<aios_core::options::DbOption> {
    Ok(crate::db_api::manager().await?.db_option.clone())
}

/// 问一个本地端口的 `/api/v1/health`，返回整份 health JSON；不是活的 gen-model
/// 服务就返回 None（连不上、超时、不是 JSON、没有 project 字段，一律不算数）。
///
/// 刻意用裸 TCP 而不是引第三方 HTTP 客户端：绑定 crate 的依赖与主 crate 逐字
/// 对齐才能共享 `[patch]` 与 Cargo.lock，为一次探测加一棵 reqwest 依赖树不值。
/// `Connection: close` 让服务端答完即关，`read_to_end` 自然收尾。
fn health_snapshot(port: u16, timeout: std::time::Duration) -> Option<serde_json::Value> {
    use std::io::{Read, Write};

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = std::net::TcpStream::connect_timeout(&addr, timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    stream
        .write_all(
            b"GET /api/v1/health HTTP/1.1\r\n\
              Host: 127.0.0.1\r\n\
              Accept: application/json\r\n\
              Connection: close\r\n\r\n",
        )
        .ok()?;
    let mut raw = Vec::new();
    // 上限兜住「端口上蹲着个会一直吐字节的东西」这种情况。
    stream.take(256 * 1024).read_to_end(&mut raw).ok()?;
    let text = String::from_utf8_lossy(&raw);
    let body = text.split("\r\n\r\n").nth(1)?;
    let value: serde_json::Value = serde_json::from_str(body.trim()).ok()?;
    // 合法 health 的最低门槛；端口上蹲着别的 HTTP 程序时在这里出局。
    value.get("project")?.as_str()?;
    Some(value)
}

/// SurrealDB 端点归一：小写 + `localhost` → `127.0.0.1`。
///
/// 只做这一步：探测双方都在本机，配置里写 localhost 还是回环地址纯属习惯差异；
/// 「一边写 LAN IP 一边写 localhost 指同一台库」这种形态不展开（要可靠区分得
/// 枚举本机全部地址，收益配不上），漏判的兜底仍是单实例锁与人。
fn normalize_endpoint(raw: &str) -> String {
    let raw = raw.trim().to_ascii_lowercase();
    match raw.split_once(':') {
        Some((host, port)) => {
            let host = match host {
                "localhost" | "" => "127.0.0.1",
                other => other,
            };
            format!("{host}:{port}")
        }
        None => raw,
    }
}

/// 判一份 health 是否与本配置构成互踩，是则给出说得出口的理由。
///
/// 判据从宽到严三层：`project` 不同 → 无关；服务端报了 `sul_db.endpoint`
/// （2026-08-12 起）→ 库端点不同或 namespace 不同都放行（同名工程各写各的库，
/// 不构成互踩）；老版本服务端不报端点 → 分不清就按最坏情况拦（保守），误伤面
/// 即「同名工程的隔离沙箱」，调用方用 `force=True` 放行。
fn conflict_reason(
    our_project: &str,
    our_namespace: &str,
    our_endpoint: &str,
    health: &serde_json::Value,
) -> Option<String> {
    let project = health.get("project")?.as_str()?;
    if project != our_project {
        return None;
    }
    let Some(endpoint) = health
        .pointer("/sul_db/endpoint")
        .and_then(|value| value.as_str())
    else {
        return Some(format!(
            "工程 {project}；服务端未报 SurrealDB 端点（0.1.18 及更早），按最坏情况判"
        ));
    };
    if normalize_endpoint(endpoint) != our_endpoint {
        return None;
    }
    if let Some(namespace) = health.get("namespace") {
        // identity.namespace 历史上有过数字与字符串两种序列化形态，都按字符串比。
        let namespace = namespace
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| namespace.to_string());
        if namespace != our_namespace {
            return None;
        }
    }
    Some(format!("工程 {project} 且同库 {endpoint}"))
}

/// 找出真会与本进程互踩的活服务，返回 `(端口, 理由)`。
///
/// 存在的理由：单实例锁按「运行目录」隔离，而两个部署包（各自的仓库/发布目录）
/// 各持各的锁，却可以写同一个 SurrealDB、同一个工程——锁根本挡不住这种互踩。
/// 实测踩过：`test-worklspace` 的部署包在 9099，本仓库在 8022，两把锁互不相干。
/// 锚点从项目根挪到运行目录之后这道门更吃重了：以前「同一个项目树」还能被锁兜
/// 一层，现在那一层也归它管。
///
/// 端口被别的程序占用不算冲突——误伤比漏报更烦人。
fn conflicting_services(db_option: &aios_core::options::DbOption) -> Vec<(u16, String)> {
    let mut ports: Vec<u16> = Vec::new();
    // 本配置声明的端口优先，再加两个常用部署口。`http_api_addr` 挂在扩展配置上
    // （异地部署那几个键与 DbOption 分开），走 get_db_option_ext 取。
    if let Some(port) = aios_database::get_db_option_ext()
        .http_api_addr
        .as_deref()
        .and_then(|addr| addr.rsplit(':').next())
        .and_then(|port| port.parse::<u16>().ok())
    {
        ports.push(port);
    }
    for port in [8022u16, 9099] {
        if !ports.contains(&port) {
            ports.push(port);
        }
    }
    let our_endpoint = normalize_endpoint(&format!("{}:{}", db_option.v_ip, db_option.v_port));
    let timeout = std::time::Duration::from_millis(400);
    ports
        .into_iter()
        .filter_map(|port| {
            let health = health_snapshot(port, timeout)?;
            let reason = conflict_reason(
                &db_option.project_name,
                &db_option.surreal_ns,
                &our_endpoint,
                &health,
            )?;
            Some((port, reason))
        })
        .collect()
}

/// 完整初始化：拿单实例锁 + `run_cli` 前置段（schema/函数自检、增量状态表、
/// 索引回填、范围重生成留痕装载、manager、空间树加载与常驻房间模型预建——后者可能按需
/// 重算房间边并写库），**不**启动 watcher / 批次 worker / Web 服务，也不续跑留痕。
///
/// `config` / `cwd` 语义同 [`crate::connect`]；`cwd` 通常必须是 gen-model 仓库根
/// （`resource/surreal/` 按 CWD 找）。幂等：重复调用是空操作。
///
/// 拿锁之后还会探一次「有没有别的活服务在伺候同一个工程」（见
/// [`conflicting_services`]），发现就拒绝；`force=True` 显式跳过这道探测。
#[pyfunction]
#[pyo3(signature = (config=None, cwd=None, force=false))]
pub fn full_init(
    py: Python<'_>,
    config: Option<String>,
    cwd: Option<PathBuf>,
    force: bool,
) -> PyResult<()> {
    if FULL_INIT.load(Ordering::SeqCst) {
        return Ok(());
    }
    if let Some(cwd) = cwd {
        std::env::set_current_dir(&cwd).map_err(|error| {
            PyRuntimeError::new_err(format!("切换工作目录到 {} 失败: {error}", cwd.display()))
        })?;
    }
    if let Some(config) = config {
        unsafe { std::env::set_var("DB_OPTION_FILE", &config) };
    }
    py.detach(|| {
        runtime().block_on(async {
            // 1. 单实例锁：必须先于一切连接与状态加载（与 run_cli 同序）。
            let db_option = aios_core::get_db_option().clone();
            aios_database::acquire_process_instance_lock(&db_option)
                .context("获取项目单实例锁失败（服务是不是还在跑？）")?;
            // 与 run_cli 同款：退役的收集口径开关与空间计算开关必须出声，不能只在二进制路径报警。
            if let Some(notice) = aios_database::options::retired_net_window_notice() {
                eprintln!("{notice}");
            }
            if let Some(notice) = aios_database::options::retired_spatial_compute_notice() {
                eprintln!("{notice}");
            }
            // 同上：配置里的 `watch_dbnums` 在这条路上一样生效，testbed / live A/B
            // 走的正是它，不能只让二进制路径听见这句。
            if let Some(notice) = aios_database::data_interface::watch_scope::mode_notice() {
                eprintln!("*** {notice} ***");
            }
            // 同上：`model_incremental_types` 把模型增量圈到指定类型的生成根，名单外的
            // 根照常入队却不生成——不出声就是「怎么 HANG 一直没模型」。
            if let Some(notice) = aios_database::data_interface::model_type_scope::mode_notice() {
                eprintln!("*** {notice} ***");
            }
            // 同上：读模式默认 direct，`AIOS_DATA_READ_MODE` 拼错了要出声而不是静默走默认。
            if let Some(notice) = aios_database::options::data_read_mode_notice() {
                eprintln!("*** {notice} ***");
            }
            // 与 run_cli 同款（specs/023）：几何并发闸额度非法必须启动失败，
            // live A/B 与 testbed 正是靠这条路把额度=1 / 额度=核数两档跑出来的。
            let geometry_workers =
                aios_database::fast_model::concurrency::validate_geometry_concurrency_config()
                    .map_err(|error| anyhow::anyhow!("几何并发闸配置非法，拒绝初始化：{error}"))?;
            println!("几何并发闸额度 = {geometry_workers}（geometry_workers 未配置时取物理核数）");

            // 1b. 锁挡不住跨运行目录的互踩（锁按运行目录隔离，两个部署包各持各的
            //     锁却写同一个工程），所以再探一次同工程活服务。放在锁之后：锁能挡
            //     的场景不必付探测的几百毫秒。锁是 OnceLock 且同工程幂等，这里报错
            //     退出不影响修好后在同进程里重试。
            if !force {
                let conflicts = conflicting_services(&db_option);
                if !conflicts.is_empty() {
                    let who = conflicts
                        .iter()
                        .map(|(port, reason)| format!("127.0.0.1:{port}（{reason}）"))
                        .collect::<Vec<_>>()
                        .join("、");
                    anyhow::bail!(
                        "检测到还有服务在伺候同一个工程：{who}。执行层与它并发会互踩\
                         暂存窗口 / 队列 / 写入标记——先停掉那个服务，或确认无害后用 \
                         aios_db.full_init(..., force=True) 跳过本检查"
                    );
                }
            }

            // 2. 连接 + define_common_functions + 编译期内置函数快照（含 D11 的
            //    hd/hh 矫正；与 connect / run_cli 同款）。幂等；connect 层可能已做过。
            if !CONNECTED.load(Ordering::SeqCst) {
                // 只附着、不拉起，不管 `store_mode` 的默认这一版指向哪一档。
                aios_database::attach_store_connected().await?;
                aios_database::data_interface::embedded_surql::define_embedded_functions().await?;
                CONNECTED.store(true, Ordering::SeqCst);
            }

            // 2b.（已删）启动清理上一进程的模型工作单：第二条异步账随 ADR-072 D5 整体退役，
            //     任务的计划只在内存，库里没有跨进程的调度账本可清；崩溃残留的出路是
            //     服务启动水化段的写入标记回退（`dbnum_write_state`），不归绑定管。

            // 3. 收口事务依赖的自定义函数自检 + 增量状态表兼容检查 + dbnum 事件。
            //    与 run_cli 同款：自检失败中止初始化（函数缺失时跑 mutating 必炸）。
            aios_database::data_interface::increment_pipeline::selfcheck_surreal_functions()
                .await
                .context("SurrealDB 自定义函数自检失败")?;
            let migrated = aios_database::data_interface::dbnum_state::DbnumState::
                ensure_increment_state_storage()
            .await?;
            println!("增量状态表检查完成（兼容检查 {migrated} 个旧 DBNUM 水位）");
            aios_database::versioned_db::database::retire_dbnum_event()
                .await
                .context("移除废弃 update_dbnum_event 失败")?;

            // 4. inst_relate 索引 + 自愈回填/清扫（run_cli 同款：失败不阻断，出声）。
            if let Err(error) =
                aios_database::fast_model::pdms_inst::init_inst_relate_indices().await
            {
                eprintln!("初始化 inst_relate 索引失败: {error}");
            }
            if let Err(error) =
                aios_database::fast_model::pdms_inst::backfill_inst_relate_anc().await
            {
                eprintln!("inst_relate anc/dbnum 回填失败: {error}");
            }
            if let Err(error) = aios_database::fast_model::pdms_inst::sweep_inst_relate_flat().await
            {
                eprintln!("inst_relate 平表副本清扫失败: {error}");
            }

            // 4b. 恢复持久化队列暂停标志（与 run_cli 1220 行同口径：失败只告警不阻断）。
            match aios_database::data_interface::batch_scheduler::BatchScheduler::global()
                .restore_persisted_pause()
                .await
            {
                Ok(true) => println!("队列处于暂停状态（重启前设置），已同步到本进程调度器"),
                Ok(false) => {}
                Err(error) => {
                    eprintln!("恢复队列暂停标志失败（继续初始化）: {error:#}");
                }
            }

            // 4c. 上一进程没补齐的强制重生成留痕装进进程内登记表（服务启动 `resume_pending` 读回的
            //     同一段，但不续跑、不写库）：`model.delete_subtree` 撤留痕的 `discard_covered_by` 只认
            //     登记表，不装的话库里的旧留痕撤不掉，下次服务启动续跑会把清掉的范围生成回来。
            //     读透形态不落这张表（同 `resume_pending`）。失败只告警不阻断。
            if !aios_database::options::data_face().is_read_through() {
                use aios_database::data_interface::model_scope_regen::{
                    install_loaded, load_all_on,
                };
                match load_all_on(&aios_core::SUL_DB).await {
                    Ok(rows) => {
                        if !rows.is_empty() {
                            println!(
                                "范围重生成留痕：上一进程留下 {} 个没补齐的范围，已装进登记表（本进程不续跑）",
                                rows.len()
                            );
                        }
                        install_loaded(rows);
                    }
                    Err(error) => eprintln!(
                        "读取范围重生成留痕失败（继续初始化；本进程 model.delete_subtree 撤不掉库里的旧留痕）: {error:#}"
                    ),
                }
            }

            // 5. manager（监控目录解析；后续 enqueue / drain / 生成都用它）。与 run_cli 同序排在房间之前：
            //    它不依赖房间模型，失败重试时不必把房间模型再建一遍。
            crate::db_api::manager().await?;

            // 6. 空间树 + 常驻房间参照模型（与 run_cli 1282 行同序：内部含 load_project_tree_verified +
            //    spawn_spatial_revalidator + initialize_resident_rooms_at_startup，后者可能按需重算房间边、写库）。
            aios_database::attach_room_resident_prepared().await;
            anyhow::Ok(())
        })
    })
    .map_err(anyhow_to_py)?;
    FULL_INIT.store(true, Ordering::SeqCst);
    Ok(())
}

// ── incr ────────────────────────────────────────────────────────────────────

/// 对单个库文件执行一个增量窗口（默认窗口 = 水位+1 ..= 文件最新会话）。
///
/// 走与服务完全相同的 `IncrementPipeline::apply`（暂存窗口 → 校验 → 提交 →
/// 水位推进）；不含模型生成本身（那是 `model.*` 的事——模型工作随 dbnum 任务在
/// 内存里算、任务内同步落库，库里没有可单独消化的模型队列，ADR-072 D5）。
#[pyfunction]
#[pyo3(signature = (path, start=None, end=None))]
pub fn apply_file(
    py: Python<'_>,
    path: PathBuf,
    start: Option<i32>,
    end: Option<i32>,
) -> PyResult<Py<PyAny>> {
    ensure_full()?;
    let value = py
        .detach(|| {
            runtime().block_on(async {
                let info = aios_database::data_interface::db_file_header::DbFileHeader::read(&path)
                    .map_err(|error| anyhow::anyhow!("读取库文件头失败: {error}"))?;
                let dbnum = info.dbnum as u32;
                let db_type = info.db_type.clone();
                let latest = info.latest_sesno() as i32;

                let watermark =
                    aios_database::data_interface::sesno_range::SesnoRangeResolver::query_watermark(
                        dbnum,
                    )
                    .await? as i32;
                let start = start.unwrap_or(watermark + 1);
                let end = end.unwrap_or(latest);
                if start > end {
                    return anyhow::Ok(json!({
                        "up_to_date": true,
                        "dbnum": dbnum,
                        "applied_sesno": watermark,
                        "file_latest_sesno": latest,
                    }));
                }

                let mut ranges = indexmap::IndexMap::new();
                ranges.insert(path.clone(), (info, start..=end, db_type));
                let result =
                    aios_database::data_interface::increment_pipeline::IncrementPipeline::new()
                        .apply(ranges)
                        .await;

                let successes = result
                    .successes
                    .iter()
                    .map(|success| {
                        json!({
                            "dbnum": success.dbnum,
                            "db_type": success.db_type,
                            "path": success.path.display().to_string(),
                            "start_sesno": success.start_sesno,
                            "end_sesno": success.end_sesno,
                            "changed_refnos": success.changed_refnos.len(),
                        })
                    })
                    .collect::<Vec<_>>();
                let errors = result
                    .errors
                    .iter()
                    .map(|error| {
                        json!({
                            "path": error.path.display().to_string(),
                            "error": error.error.to_string(),
                        })
                    })
                    .collect::<Vec<_>>();
                anyhow::Ok(json!({
                    "up_to_date": false,
                    "window": [start, end],
                    "successes": successes,
                    "errors": errors,
                    // 静默跳过（如文件名不合 AVEVA 形态被当 copy 文件）只出现在
                    // warnings 里——丢掉它，调用方看到的就是「无错也无果」。
                    "warnings": result.warnings,
                }))
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 扫描 + 入队 + **当场消费到队列为空**（等价一次 `POST /api/v1/update/execute`）。
///
/// 返回 `{ receipt: 入队回执, drained: 消费的批次数, catalogue_reconcile, generator_reconcile }`。
/// 队列处于持久化暂停时会先报错（用 `incr.queue_resume()` 解除）。
///
/// `reconcile=True`（缺省，HTTP 执行接口每次都跑）在排空之前同步跑目录版本核对与生成器身份核对，
/// 它们排出的模型重算随同一次排空做完。两项核对的范围是整个 MDB、不受 `dbnums` 限制；只想动名单里
/// 的库传 `False`（两项回执为 `null`）。读透形态与 HTTP 同形：不扫描、不排数据批次，只做模型覆盖
/// 复核并刷新已打开的属性缓存，然后排空，返回 `{ receipt, drained, coverage, attribute_cache }`。
#[pyfunction]
#[pyo3(signature = (project=None, mdb=None, dbnums=None, reconcile=true))]
pub fn execute_manual(
    py: Python<'_>,
    project: Option<String>,
    mdb: Option<String>,
    dbnums: Option<Vec<u32>>,
    reconcile: bool,
) -> PyResult<Py<PyAny>> {
    ensure_full()?;
    let value = py
        .detach(|| {
            runtime().block_on(async {
                use aios_database::data_interface::batch_worker::drain_queue_until_empty;

                let mgr = crate::db_api::manager().await?;
                let scheduler =
                    aios_database::data_interface::batch_scheduler::BatchScheduler::global();
                scheduler.restore_persisted_pause().await?;
                if scheduler.is_paused() {
                    anyhow::bail!(
                        "队列处于持久化暂停状态，先调用 aios_db.incr.queue_resume() 解除"
                    );
                }
                if aios_database::options::data_face().is_read_through() {
                    // 读透形态绝不制造数据批次、不推 applied_sesno（同 `sweep_watch_dirs` 的形态门）。
                    scheduler.arm_auto_work();
                    aios_database::data_interface::startup_reconcile::reconcile_model_coverage_at_startup()
                        .await;
                    let attribute_cache =
                        match crate::db_api::refresh_element_attributes_if_open().await {
                            None => Value::Null,
                            Some(Ok(refreshed)) => serde_json::to_value(&refreshed)?,
                            Some(Err(error)) => json!({ "error": format!("{error:#}") }),
                        };
                    let drained = drain_queue_until_empty(mgr).await;
                    let (default_project, default_mdb) = crate::db_api::current_identity();
                    let coverage = aios_database::data_interface::initialization_phase::
                        InitializationCoordinator::global()
                        .snapshot()
                        .startup;
                    return anyhow::Ok(json!({
                        "receipt": {
                            "project": project.unwrap_or(default_project),
                            "mdb": mdb.unwrap_or(default_mdb),
                            "namespace": mgr.db_option.surreal_ns,
                            "data_face": "read-through",
                            "data_batches": [],
                            "status": "model_refresh_queued",
                            "applied_sesno_changed": false,
                        },
                        "drained": drained,
                        "coverage": coverage,
                        "attribute_cache": attribute_cache,
                    }));
                }
                let project = project.unwrap_or_else(|| mgr.db_option.project_name.clone());
                let mut receipt = mgr
                    .enqueue_manual_update(&project, mdb.as_deref(), dbnums.as_deref())
                    .await;
                scheduler.arm_auto_work();
                receipt
                    .warnings
                    .extend(model_retry_requeue_notice(&receipt.model_retry_released));
                let (catalogue_reconcile, generator_reconcile) = if reconcile {
                    let catalogue =
                        aios_database::data_interface::model_coverage::reconcile_catalogue_versions_now(
                            EXECUTE_MANUAL_ORIGIN,
                        )
                        .await;
                    let generator =
                        aios_database::data_interface::generator_reconcile::reconcile_generator_now(
                            EXECUTE_MANUAL_ORIGIN,
                        )
                        .await;
                    (Some(catalogue), Some(generator))
                } else {
                    (None, None)
                };
                let drained = drain_queue_until_empty(mgr).await;
                anyhow::Ok(json!({
                    "receipt": serde_json::to_value(&receipt)?,
                    "drained": drained,
                    "catalogue_reconcile": catalogue_reconcile,
                    "generator_reconcile": generator_reconcile,
                }))
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// `execute_manual` 触发的核对在日志与回执里的 `origin`。
const EXECUTE_MANUAL_ORIGIN: &str = "incr.execute_manual";

/// 扫描放行了模型侧重试的库（回执 `model_retry_released`），HTTP 执行接口接着把它们的模型补算立即
/// 重排；那个入口（`manual_update::requeue_released_model_catch_up`）在 src 里是 crate 内可见，绑定
/// 调不到，只能在回执里点名。
fn model_retry_requeue_notice(
    released: &[aios_database::data_interface::batch_scheduler::ModelRetryReleased],
) -> Option<String> {
    if released.is_empty() {
        return None;
    }
    let dbnums = released
        .iter()
        .map(|released| released.dbnum.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "dbnum {dbnums} 的模型失败账与失败根退避已清（model_retry_released），但 Python 绑定不做 HTTP 执行接口\
         随后的模型补算立即重排：要马上补算请对在跑服务调 POST /api/v1/update/execute，\
         或用 model.ensure_dbnum 整库重建（database 路由要 force=True）"
    ))
}

// `incr.drain_data`（消化 durable 模型工作单）随第二条异步账退役（ADR-072 D5）：
// 模型工作在 dbnum 任务内就地执行，`execute_manual` 的队列闭环自带它。

/// 只读预览下一增量窗口（不执行、不动水位；连接层即可用）。
///
/// 返回 `{dbnum, db_type, window: [start, end], cold_start, db_latest_sesno,
/// file_latest_sesno}`；已到最新时返回 `{up_to_date: true, ...}`。与 watcher /
/// 手动更新同一套窗口决策（`SesnoRangeResolver::resolve`）。
#[pyfunction]
#[pyo3(signature = (path, skip_cata=false))]
pub fn resolve_window(py: Python<'_>, path: PathBuf, skip_cata: bool) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let value = py
        .detach(|| {
            runtime().block_on(async {
                let header =
                    aios_database::data_interface::db_file_header::DbFileHeader::read(&path)
                        .map_err(|error| anyhow::anyhow!("读取库文件头失败: {error}"))?;
                let dbnum = header.dbnum as u32;
                let db_type = header.db_type.clone();
                let latest = header.latest_sesno() as i32;

                let mgr = crate::db_api::manager().await?;
                let project = mgr.db_option.project_name.clone();
                // 头已经在手，走 `resolve_with_header`（`resolve` 会为同一个文件再开一次）；
                // 预览侧本就不传会话预算，两者其余判定逐行相同。
                let plan = aios_database::data_interface::sesno_range::SesnoRangeResolver::new()
                    .resolve_with_header(&path, &project, header, skip_cata, &db_type)
                    .await?;
                anyhow::Ok(match plan {
                    Some(plan) => json!({
                        "up_to_date": false,
                        "dbnum": dbnum,
                        "db_type": plan.db_type,
                        "window": [*plan.range.start(), *plan.range.end()],
                        "cold_start": plan.cold_start,
                        "db_latest_sesno": plan.db_latest_sesno,
                        "file_latest_sesno": plan.file_latest_sesno,
                    }),
                    None => json!({
                        "up_to_date": true,
                        "dbnum": dbnum,
                        "db_type": db_type,
                        "file_latest_sesno": latest,
                    }),
                })
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

// `incr.drain_side_effects`（提交后副作用补偿队列）随 ADR-071 D9 / ADR-072 D5 退役：
// 副作用在任务内就地执行，没有可单独消化的补偿队列，零售组合也就没有「收尾三件套」。

/// 队列状态快照（连接层只读）：先从库同步持久化暂停位，再报进程内调度器状态。
///
/// 返回 `{paused, epoch_id, blocked_by_phase, blockers, shadowed, rows: [{task_id, dbnum,
/// db_type, state, start_sesno, end_sesno, ...}]}`；`blockers` 是挡住当前相的结构化阻断（相 + dbnum +
/// 项目 + 任务 + 失败记录键），与 `GET /api/v1/queue` 同源。注意 `rows` 是**本进程**调度器的队列
/// （服务进程的队列要走 `aios_client.queue()` 问在跑服务）。
#[pyfunction]
pub fn queue_status(py: Python<'_>) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let value = py
        .detach(|| {
            runtime().block_on(async {
                let scheduler =
                    aios_database::data_interface::batch_scheduler::BatchScheduler::global();
                scheduler.restore_persisted_pause().await?;
                let initialization = aios_database::data_interface::initialization_phase::
                    InitializationCoordinator::global()
                    .snapshot();
                anyhow::Ok(json!({
                    "paused": scheduler.is_paused(),
                    "epoch_id": initialization.epoch_id,
                    "blocked_by_phase": if initialization.data_ready {
                        None
                    } else {
                        initialization.current_phase
                    },
                    "blockers": initialization.blocked_by,
                    "shadowed": initialization.shadowed,
                    "rows": serde_json::to_value(scheduler.snapshot())?,
                }))
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 释放进程内读缓存与模型生成输入长期持有的源文件句柄（连接层即可用，不拿锁）。
///
/// 与 `increment_manager` 失联释放同一口径：`direct_tree`、`element_attributes`、
/// `mdb_read_store`、`e3d_model_service::forget_all_cached_db_handles`。返回
/// `{tree, attr, read_view, model_input, total}`。Windows 上替换仍被打开的库文件
/// 之前调用，避免 `PermissionError [WinError 5]`。
#[pyfunction]
pub fn release_source_handles(py: Python<'_>) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let value = py
        .detach(|| {
            runtime().block_on(async {
                let tree = aios_database::data_interface::direct_tree::invalidate_all().await;
                let attr =
                    aios_database::data_interface::element_attributes::invalidate_all().await;
                let read_view =
                    aios_database::data_interface::mdb_read_store::invalidate_all().unwrap_or(0);
                let model_input =
                    aios_database::fast_model::e3d_model_service::forget_all_cached_db_handles();
                anyhow::Ok(json!({
                    "tree": tree,
                    "attr": attr,
                    "read_view": read_view,
                    "model_input": model_input,
                    "total": tree + attr + read_view + model_input,
                }))
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 解除队列的持久化暂停（等价 `POST /queue/resume`：持久化标志 + 内存标志一起清）。
#[pyfunction]
pub fn queue_resume(py: Python<'_>) -> PyResult<bool> {
    ensure_full()?;
    py.detach(|| {
        runtime().block_on(async {
            aios_database::data_interface::batch_scheduler::BatchScheduler::global()
                .set_paused_persistent(false)
                .await
        })
    })
    .map_err(anyhow_to_py)?;
    Ok(false)
}

/// 暂停队列出队（等价 `POST /queue/pause`；只挡出队，正在跑的批次跑完为止）。
#[pyfunction]
pub fn queue_pause(py: Python<'_>) -> PyResult<bool> {
    ensure_full()?;
    py.detach(|| {
        runtime().block_on(async {
            aios_database::data_interface::batch_scheduler::BatchScheduler::global()
                .set_paused_persistent(true)
                .await
        })
    })
    .map_err(anyhow_to_py)?;
    Ok(true)
}

// ── model ───────────────────────────────────────────────────────────────────

/// 按需生成单个构件的模型（向后兼容入口）：等价 `model.generate([refno], force)` 的 `results[0]`，
/// 与 HTTP `/model/ensure`（`/model/generate` 的别名）同一条路——e3d-io 骨架解根、按
/// `model_read_route` 分派；容器节点与 GPWL/GPSET 分组按整片范围生成，`force=True` 先删后生成。
#[pyfunction]
#[pyo3(signature = (refno, force=false))]
pub fn ensure(py: Python<'_>, refno: String, force: bool) -> PyResult<Py<PyAny>> {
    ensure_full()?;
    let payload = py
        .detach(|| {
            runtime().block_on(async {
                let mgr = crate::db_api::manager().await?;
                let tree = crate::db_api::direct_tree().await?;
                let scope =
                    execute_single_scope(mgr, &tree, &refno, force, &HashSet::new()).await?;
                anyhow::Ok(scope.payload)
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &payload)
}

#[derive(Debug, Clone)]
enum AggRootOutcome {
    Cached,
    Generated,
    Failed(aios_database::data_interface::on_demand_model::ScopeRootFailure),
}

struct ExecutedScope {
    payload: Value,
    roots: Vec<String>,
    root_outcomes: Vec<(String, AggRootOutcome)>,
    is_group: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReceiptStamp {
    source_sesno: u32,
    manifest_hash: String,
    geometry_count: usize,
}

fn snapshot_root_receipts(roots: &[String]) -> HashMap<String, Option<ReceiptStamp>> {
    use aios_database::fast_model::e3d_model_service::parse_refno as parse_e3d_refno;
    use aios_database::fast_model::model_memory_store::{ModelMemoryStore, ProjectionScope};

    let store = ModelMemoryStore::global();
    roots
        .iter()
        .map(|root| {
            let stamp = parse_e3d_refno(&clean_refno_text(root))
                .ok()
                .and_then(|parsed| store.receipt(ProjectionScope::Current, parsed))
                .map(|receipt| ReceiptStamp {
                    source_sesno: receipt.source_sesno,
                    manifest_hash: receipt.manifest_hash,
                    geometry_count: receipt.geometry_count,
                });
            (root.clone(), stamp)
        })
        .collect()
}

fn classify_scope_root_outcomes(
    roots: &[String],
    failed_roots: &[aios_database::data_interface::on_demand_model::ScopeRootFailure],
    generated_count: usize,
    before: &HashMap<String, Option<ReceiptStamp>>,
    after: &HashMap<String, Option<ReceiptStamp>>,
    forced: bool,
) -> Vec<(String, AggRootOutcome)> {
    let failed_map: HashMap<
        &str,
        &aios_database::data_interface::on_demand_model::ScopeRootFailure,
    > = failed_roots
        .iter()
        .map(|f| (f.generation_root.as_str(), f))
        .collect();

    let mut non_failed = Vec::new();
    for root in roots {
        if !failed_map.contains_key(root.as_str()) {
            non_failed.push(root.as_str());
        }
    }

    let mut is_generated: HashSet<&str> = HashSet::new();
    if generated_count > 0 {
        if generated_count >= non_failed.len() {
            is_generated.extend(non_failed.iter().copied());
        } else {
            for &root in &non_failed {
                let prev = before.get(root).and_then(|v| v.as_ref());
                let curr = after.get(root).and_then(|v| v.as_ref());
                let changed = match (prev, curr) {
                    (None, Some(_)) => true,
                    (Some(a), Some(b)) => a != b || forced,
                    _ => false,
                };
                if changed {
                    is_generated.insert(root);
                }
            }
            if is_generated.len() < generated_count {
                for &root in &non_failed {
                    if is_generated.len() >= generated_count {
                        break;
                    }
                    is_generated.insert(root);
                }
            } else if is_generated.len() > generated_count {
                // 保持与结果计数一致：仅保留前 generated_count 个。
                let mut trimmed = HashSet::new();
                for &root in &non_failed {
                    if is_generated.contains(root) && trimmed.len() < generated_count {
                        trimmed.insert(root);
                    }
                }
                is_generated = trimmed;
            }
        }
    }

    roots
        .iter()
        .map(|root| {
            let outcome = if let Some(failure) = failed_map.get(root.as_str()) {
                AggRootOutcome::Failed((*failure).clone())
            } else if is_generated.contains(root.as_str()) {
                AggRootOutcome::Generated
            } else {
                AggRootOutcome::Cached
            };
            (root.clone(), outcome)
        })
        .collect()
}

fn aggregate_root_outcomes(
    items: &[(&[String], &[(String, AggRootOutcome)])],
) -> (
    Vec<String>,
    usize,
    usize,
    Vec<aios_database::data_interface::on_demand_model::ScopeRootFailure>,
    bool,
) {
    let mut unique_roots = Vec::new();
    let mut states: HashMap<String, AggRootOutcome> = HashMap::new();
    let mut root_occurrences: HashMap<String, usize> = HashMap::new();

    for (roots, outcomes) in items {
        for root in *roots {
            *root_occurrences.entry(root.clone()).or_insert(0) += 1;
            if !states.contains_key(root) {
                unique_roots.push(root.clone());
            }
        }
        for (root, outcome) in *outcomes {
            if !states.contains_key(root) && !roots.iter().any(|r| r == root) {
                unique_roots.push(root.clone());
            }
            let merged = match (states.get(root), outcome) {
                (None, next) => next.clone(),
                (Some(AggRootOutcome::Generated), AggRootOutcome::Cached) => {
                    AggRootOutcome::Generated
                }
                (Some(AggRootOutcome::Generated), AggRootOutcome::Generated) => {
                    AggRootOutcome::Generated
                }
                (Some(AggRootOutcome::Cached), AggRootOutcome::Generated) => {
                    AggRootOutcome::Generated
                }
                (Some(AggRootOutcome::Cached), AggRootOutcome::Cached) => AggRootOutcome::Cached,
                (Some(AggRootOutcome::Failed(_)), AggRootOutcome::Generated) => {
                    AggRootOutcome::Generated
                }
                (Some(AggRootOutcome::Failed(_)), AggRootOutcome::Cached) => AggRootOutcome::Cached,
                (_, AggRootOutcome::Failed(f)) => AggRootOutcome::Failed(f.clone()),
            };
            states.insert(root.clone(), merged);
        }
    }

    let has_overlap = root_occurrences.values().any(|&count| count > 1);
    let mut cached_root_count = 0usize;
    let mut generated_root_count = 0usize;
    let mut failed_roots = Vec::new();
    for root in &unique_roots {
        match states.get(root) {
            Some(AggRootOutcome::Cached) => cached_root_count += 1,
            Some(AggRootOutcome::Generated) => generated_root_count += 1,
            Some(AggRootOutcome::Failed(f)) => failed_roots.push(f.clone()),
            None => {}
        }
    }
    (
        unique_roots,
        cached_root_count,
        generated_root_count,
        failed_roots,
        has_overlap,
    )
}

async fn count_unique_instances_across_roots(roots: &[String]) -> anyhow::Result<usize> {
    use aios_database::fast_model::e3d_model_service::parse_refno as parse_e3d_refno;
    use aios_database::fast_model::model_memory_store::{ModelMemoryStore, ProjectionScope};
    use aios_database::fast_model::model_read_pool::model_records_of_root;

    let store = ModelMemoryStore::global();
    let allow_durable = !aios_database::options::data_face().is_read_through()
        && aios_database::options::store_mode().is_durable();
    let mut unique_keys: HashSet<String> = HashSet::new();

    for root in roots {
        let Ok(parsed_e3d) = parse_e3d_refno(&clean_refno_text(root)) else {
            continue;
        };
        if store
            .receipt(ProjectionScope::Current, parsed_e3d)
            .is_some()
        {
            for record in store.records_of_root(ProjectionScope::Current, parsed_e3d) {
                let key = match &record.tube {
                    Some(tube) => format!(
                        "tube:{}_{}:{}_{}:{}_{}:{}",
                        record.source_refno.word0,
                        record.source_refno.word1,
                        tube.from.word0,
                        tube.from.word1,
                        tube.to.word0,
                        tube.to.word1,
                        tube.route_ordinal
                    ),
                    None => format!(
                        "elem:{}_{}",
                        record.source_refno.word0, record.source_refno.word1
                    ),
                };
                unique_keys.insert(key);
            }
        } else if allow_durable {
            let refno_enum =
                RefnoEnum::from(RefU64::from_two_nums(parsed_e3d.word0, parsed_e3d.word1));
            let (rows, _) = model_records_of_root(refno_enum).await?;
            for record in rows {
                let key = match &record.tube {
                    Some(tube) => format!(
                        "tube:{}:{}:{}:{}",
                        record.inst.refno, tube.from, tube.to, tube.ordinal
                    ),
                    None => format!("elem:{}", record.inst.refno),
                };
                unique_keys.insert(key);
            }
        }
    }
    Ok(unique_keys.len())
}

async fn execute_group_scope(
    mgr: &std::sync::Arc<aios_database::data_interface::tidb_manager::AiosDBManager>,
    tree: &std::sync::Arc<aios_database::data_interface::direct_tree::DirectTreeService>,
    refno: RefnoEnum,
    force: bool,
) -> anyhow::Result<ExecutedScope> {
    use aios_database::data_interface::generation_root::{
        GenerationRoot, configured_delivery_unit_types,
    };
    use aios_database::data_interface::model_read_route::{route_for, scope_memory_only};
    use aios_database::data_interface::on_demand_model::{
        OnDemandModelResult, OnDemandModelStatus, ScopeRootFailure,
    };
    use aios_database::data_interface::task_registry::TaskRegistry;

    let requested = refno.to_pdms_str();
    if force {
        anyhow::bail!(
            "{requested} 是分组（GPWL / GPSET）：重新生成要先清理，分组不拥有模型、不做清理；请对成员或它们的主链节点重新生成"
        );
    }
    let group = refno.refno();
    let tree_for_scope = tree.clone();
    let (noun, scope, batches, unrouted) =
        tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let unit_types = configured_delivery_unit_types();
            let noun = tree_for_scope.noun_of(group)?;
            let scope = tree_for_scope
                .group_generation_scope(group, &unit_types)?
                .context("请求的分组展开前已不再是分组")?;
            let mut batches: Vec<(u32, Vec<GenerationRoot>)> = Vec::new();
            let mut unrouted = Vec::new();
            for generation_root in &scope.roots {
                let Some(dbnum) = tree_for_scope.dbnum_of(generation_root.root.refno()) else {
                    unrouted.push(generation_root.root.to_pdms_str());
                    continue;
                };
                match batches.iter_mut().find(|(batch, _)| *batch == dbnum) {
                    Some((_, roots)) => roots.push(generation_root.clone()),
                    None => batches.push((dbnum, vec![generation_root.clone()])),
                }
            }
            Ok((noun, scope, batches, unrouted))
        })
        .await
        .map_err(|error| anyhow::anyhow!("group generation-scope task failed: {error}"))??;

    let mut failed_roots: Vec<ScopeRootFailure> = unrouted
        .into_iter()
        .map(|generation_root| ScopeRootFailure {
            generation_root,
            error: "生成根所属的库不在当前 MDB 的库目录里".into(),
            retryable: false,
        })
        .collect();
    let mut root_outcomes: Vec<(String, AggRootOutcome)> = failed_roots
        .iter()
        .map(|f| (f.generation_root.clone(), AggRootOutcome::Failed(f.clone())))
        .collect();

    if !batches.is_empty() {
        aios_database::fast_model::model_db_adapter::required_room_generation()
            .context("常驻房间参照模型未就绪，请先完成 full_init 或等待房间模型加载完成")?;
    }

    let mut routed = Vec::with_capacity(batches.len());
    for (dbnum, batch_roots) in batches {
        let route = route_for(dbnum).await?;
        if !route.is_database()
            && let Some(task) = TaskRegistry::global().active_dbnum_model_ensure(dbnum)
        {
            anyhow::bail!(
                "dbnum={dbnum} 已有整库模型任务 {} 在运行；分组 generate 不与它并发写同一库",
                task.task_id
            );
        }
        routed.push((route, batch_roots));
    }

    let mut model_instance_count = 0usize;
    let mut generated_instance_count = 0usize;
    let mut cached_root_count = 0usize;
    let mut generated_root_count = 0usize;
    let mut generated_root_refnos: Vec<String> = Vec::new();
    let mut succeeded = false;
    let mut first_error = None;
    let mut routes = Vec::with_capacity(routed.len());

    for (route, batch_roots) in &routed {
        let batch_root_strs: Vec<String> =
            batch_roots.iter().map(|r| r.root.to_pdms_str()).collect();
        let before_receipts = snapshot_root_receipts(&batch_root_strs);
        let mgr_clone = mgr.clone();
        let roots_clone = batch_roots.clone();
        let work = async move {
            mgr_clone
                .ensure_model_scope_generated_from_roots(refno, roots_clone, false)
                .await
        };
        let outcome = if route.is_database() {
            work.await
        } else {
            scope_memory_only(route.dbnum, work).await
        };
        match outcome {
            Ok(result) => {
                let after_receipts = snapshot_root_receipts(&result.generation_roots);
                let batch_outcomes = classify_scope_root_outcomes(
                    &result.generation_roots,
                    &result.failed_roots,
                    result.generated_root_count,
                    &before_receipts,
                    &after_receipts,
                    false,
                );
                root_outcomes.extend(batch_outcomes);
                succeeded = true;
                model_instance_count += result.model_instance_count;
                generated_instance_count += result.generated_instance_count;
                cached_root_count += result.cached_root_count;
                generated_root_count += result.generated_root_count;
                generated_root_refnos.extend(result.generated_root_refnos);
                failed_roots.extend(result.failed_roots);
            }
            Err(error) => {
                let summary = format!("{error:#}");
                let retryable = root_failure_is_retryable(&error);
                for root in batch_roots {
                    let failure = ScopeRootFailure {
                        generation_root: root.root.to_pdms_str(),
                        error: summary.clone(),
                        retryable,
                    };
                    root_outcomes.push((
                        failure.generation_root.clone(),
                        AggRootOutcome::Failed(failure.clone()),
                    ));
                    failed_roots.push(failure);
                }
                first_error.get_or_insert(error);
            }
        }
        routes.push(json!({
            "dbnum": route.dbnum,
            "model_source": route.source.as_str(),
            "model_source_reason": route.reason.map(|reason| reason.as_str()),
            "durable": route.is_database(),
            "generation_roots": batch_root_strs,
        }));
    }

    if !succeeded && !failed_roots.is_empty() {
        return Err(first_error.unwrap_or_else(|| {
            anyhow::anyhow!("分组 {requested} 的生成根都不在当前 MDB 的库目录里")
        }));
    }

    let model_available = model_instance_count > 0;
    let status = if !model_available {
        OnDemandModelStatus::NoRenderableGeometry
    } else if generated_root_count > 0 {
        OnDemandModelStatus::Generated
    } else {
        OnDemandModelStatus::AlreadyAvailable
    };
    let generation_roots: Vec<String> = scope
        .roots
        .iter()
        .map(|root| root.root.to_pdms_str())
        .collect();
    let result = OnDemandModelResult {
        requested_refno: requested.clone(),
        generation_root: requested,
        generation_root_noun: noun,
        status,
        model_available,
        model_instance_count,
        generated_instance_count,
        generation_root_count: generation_roots.len(),
        generation_roots: generation_roots.clone(),
        cached_root_count,
        generated_root_count,
        generated_root_refnos,
        failed_root_count: failed_roots.len(),
        failed_roots,
    };
    let mut payload = serde_json::to_value(&result)?;
    let object = payload
        .as_object_mut()
        .context("model generate response is not an object")?;
    let single = match routed.as_slice() {
        [(route, _)] => Some(*route),
        _ => None,
    };
    object.insert(
        "dbnum".into(),
        json!(single.as_ref().map(|route| route.dbnum)),
    );
    object.insert(
        "model_source".into(),
        json!(single.as_ref().map(|route| route.source.as_str())),
    );
    object.insert(
        "model_source_reason".into(),
        json!(
            single
                .as_ref()
                .and_then(|route| route.reason.map(|reason| reason.as_str()))
        ),
    );
    object.insert(
        "durable".into(),
        json!(!routed.is_empty() && routed.iter().all(|(route, _)| route.is_database())),
    );
    object.insert("scope_kind".into(), json!("group"));
    object.insert(
        "scope_refnos".into(),
        json!(
            scope
                .members
                .iter()
                .map(|member| RefnoEnum::from(*member).to_pdms_str())
                .collect::<Vec<_>>()
        ),
    );
    object.insert("unresolved_count".into(), json!(scope.unresolved.len()));
    if !scope.unresolved.is_empty() {
        object.insert(
            "unresolved".into(),
            Value::Array(unresolved_slots_json(&scope.unresolved)),
        );
    }
    object.insert("routes".into(), json!(routes));
    object.insert(
        "publication_status".into(),
        json!(if model_available { "ready" } else { "empty" }),
    );
    if aios_database::options::data_face().is_read_through() {
        let (snapshot_epoch, _) = crate::db_api::mdb_snapshot_epoch_and_vector();
        object.insert("snapshot_epoch".into(), json!(snapshot_epoch));
    }

    Ok(ExecutedScope {
        payload,
        roots: generation_roots,
        root_outcomes,
        is_group: true,
    })
}

async fn execute_single_scope(
    mgr: &std::sync::Arc<aios_database::data_interface::tidb_manager::AiosDBManager>,
    tree: &std::sync::Arc<aios_database::data_interface::direct_tree::DirectTreeService>,
    raw: &str,
    force: bool,
    settled_roots: &HashSet<String>,
) -> anyhow::Result<ExecutedScope> {
    use aios_database::data_interface::generation_root::configured_delivery_unit_types;
    use aios_database::data_interface::group_membership::is_group_noun;
    use aios_database::data_interface::model_read_route::{route_for, scope_memory_only};
    use aios_database::data_interface::task_registry::TaskRegistry;
    use aios_database::fast_model::e3d_model_service::E3dModelService;

    let refno = parse_refno_enum(raw)?;
    let refu = refno.refno();
    let refno_pdms = refno.to_pdms_str();

    let tree_for_noun = tree.clone();
    let is_group = tokio::task::spawn_blocking(move || {
        tree_for_noun
            .noun_of(refu)
            .is_ok_and(|noun| is_group_noun(&noun))
    })
    .await
    .unwrap_or(false);
    if is_group {
        return execute_group_scope(mgr, tree, refno, force).await;
    }

    let route = match E3dModelService::dbnum_for_roots(std::slice::from_ref(&refno_pdms)).await {
        Ok(dbnum) => Some(route_for(dbnum).await?),
        Err(_) => None,
    };
    aios_database::fast_model::model_db_adapter::required_room_generation()
        .context("常驻房间参照模型未就绪，请先完成 full_init 或等待房间模型加载完成")?;
    let memory_only_dbnum = route
        .filter(|route| !route.is_database())
        .map(|route| route.dbnum);
    if let Some(dbnum) = memory_only_dbnum
        && let Some(task) = TaskRegistry::global().active_dbnum_model_ensure(dbnum)
    {
        anyhow::bail!(
            "dbnum={dbnum} 已有整库模型任务 {} 在运行；单根 generate 不与它并发写同一库",
            task.task_id
        );
    }

    let tree_for_roots = tree.clone();
    let roots = tokio::task::spawn_blocking(move || {
        let unit_types = configured_delivery_unit_types();
        tree_for_roots.generation_roots_in_subtree(refu, &unit_types)
    })
    .await
    .map_err(|error| anyhow::anyhow!("direct generation-root task failed: {error}"))??;

    let resolved_root_strs: Vec<String> =
        roots.iter().map(|root| root.root.to_pdms_str()).collect();
    // 同一批 generate(refnos, force=True) 内若后一个作用域的所有根已在前一个作用域里生成过，
    // 则复用当轮产物不再二次清空重算。
    let effective_force = force
        && (resolved_root_strs.is_empty()
            || !resolved_root_strs.iter().all(|r| settled_roots.contains(r)));
    let before_receipts = snapshot_root_receipts(&resolved_root_strs);

    let mgr_clone = mgr.clone();
    let generate = async move {
        mgr_clone
            .ensure_model_scope_generated_from_roots(refno, roots, effective_force)
            .await
    };
    let result = match memory_only_dbnum {
        Some(dbnum) => scope_memory_only(dbnum, generate).await?,
        None => generate.await?,
    };
    let after_receipts = snapshot_root_receipts(&result.generation_roots);
    let root_outcomes = classify_scope_root_outcomes(
        &result.generation_roots,
        &result.failed_roots,
        result.generated_root_count,
        &before_receipts,
        &after_receipts,
        effective_force,
    );

    let mut payload = serde_json::to_value(&result)?;
    if let Some(object) = payload.as_object_mut() {
        object.insert(
            "generation_root_sesnos".into(),
            json!(generation_root_sesnos(&result.generation_roots)),
        );
        if let Some(route) = route {
            object.insert("dbnum".into(), json!(route.dbnum));
            object.insert("model_source".into(), json!(route.source.as_str()));
            object.insert(
                "model_source_reason".into(),
                json!(route.reason.map(|reason| reason.as_str())),
            );
            object.insert("durable".into(), json!(route.is_database()));
        }
    }

    if aios_database::options::data_face().is_read_through() {
        let (snapshot_epoch, _) = crate::db_api::mdb_snapshot_epoch_and_vector();
        let mirror = crate::db_api::element_attributes_health().await;
        let object = payload
            .as_object_mut()
            .context("model generate response is not an object")?;
        object.insert("generation_roots".into(), json!(result.generation_roots));
        object.insert("snapshot_epoch".into(), json!(snapshot_epoch));
        object.insert(
            "publication_status".into(),
            json!(if result.model_available {
                "ready"
            } else {
                "empty"
            }),
        );
        object.insert(
            "mirror".into(),
            serde_json::to_value(mirror).unwrap_or(Value::Null),
        );
    } else if memory_only_dbnum.is_some() {
        let object = payload
            .as_object_mut()
            .context("model generate response is not an object")?;
        object.insert("generation_roots".into(), json!(result.generation_roots));
        object.insert(
            "publication_status".into(),
            json!(if result.model_available {
                "ready"
            } else {
                "empty"
            }),
        );
    } else {
        append_publication_state(&mut payload, &result.generation_root)?;
    }

    let roots_out = result.generation_roots;
    Ok(ExecutedScope {
        payload,
        roots: roots_out,
        root_outcomes,
        is_group: false,
    })
}

fn requested_refno_text(raw: &str) -> String {
    parse_refno_enum(raw).map_or_else(|_| raw.to_owned(), |refno| refno.to_pdms_str())
}

fn failed_scope_json(raw: &str, error: &anyhow::Error) -> Value {
    json!({
        "requested_refno": requested_refno_text(raw),
        "error": format!("{error:#}"),
        "retryable": root_failure_is_retryable(error),
    })
}

fn all_scopes_failed(failures: Vec<(String, anyhow::Error)>) -> anyhow::Error {
    let total = failures.len();
    let mut failures = failures.into_iter();
    let Some((first_raw, first_error)) = failures.next() else {
        return anyhow::anyhow!("refnos 不能为空");
    };
    if total == 1 {
        return first_error;
    }
    let others = failures
        .map(|(raw, error)| format!("{}（{error:#}）", requested_refno_text(&raw)))
        .collect::<Vec<_>>()
        .join("；");
    first_error.context(format!(
        "generate 的 {total} 个 refno 全部失败（其余：{others}）；{} 的错误",
        requested_refno_text(&first_raw)
    ))
}

/// 范围按需生成模型（与 HTTP `POST /api/v1/model/generate` 同源）。
///
/// 通过 `DirectTreeService` 从 e3d-io 骨架解根，按 `model_read_route` 分派到
/// `scope_memory_only` 或权威库路径，再调用 `ensure_model_scope_generated_from_roots`
/// （`force=True` 先删后生成；支持容器节点及 GPWL/GPSET 分组）。
/// 传入多个 refno 时，顶层计数、`generation_roots` 与 `failed_roots` 按生成根去重聚合。
/// 某个 refno 的范围报错不中止其余范围：它记进 `failed_scopes`，`results` 与顶层计数只含跑完的范围；
/// 全部失败才抛异常（只传一个 refno 时抛的就是它自己的错误）。
#[pyfunction]
#[pyo3(signature = (refnos, force=false))]
pub fn generate(py: Python<'_>, refnos: Vec<String>, force: bool) -> PyResult<Py<PyAny>> {
    ensure_full()?;
    let value = py
        .detach(|| {
            runtime().block_on(async {
                anyhow::ensure!(!refnos.is_empty(), "refnos 不能为空");
                let mgr = crate::db_api::manager().await?;
                let tree = crate::db_api::direct_tree().await?;
                let mut executed = Vec::with_capacity(refnos.len());
                let mut requested_refnos = Vec::with_capacity(refnos.len());
                let mut failures = Vec::new();
                let mut settled_roots: HashSet<String> = HashSet::new();

                for raw in &refnos {
                    let scope =
                        match execute_single_scope(mgr, &tree, raw, force, &settled_roots).await {
                            Ok(scope) => scope,
                            Err(error) => {
                                requested_refnos.push(requested_refno_text(raw));
                                failures.push((raw.clone(), error));
                                continue;
                            }
                        };
                    for (root, outcome) in &scope.root_outcomes {
                        if matches!(outcome, AggRootOutcome::Generated | AggRootOutcome::Cached) {
                            settled_roots.insert(root.clone());
                        } else if !scope.is_group {
                            settled_roots.remove(root);
                        }
                    }
                    requested_refnos.push(
                        scope
                            .payload
                            .get("requested_refno")
                            .and_then(Value::as_str)
                            .unwrap_or(raw.as_str())
                            .to_string(),
                    );
                    executed.push(scope);
                }
                if executed.is_empty() {
                    return Err(all_scopes_failed(failures));
                }
                let failed_scopes: Vec<Value> = failures
                    .iter()
                    .map(|(raw, error)| failed_scope_json(raw, error))
                    .collect();

                let outcome_refs: Vec<(&[String], &[(String, AggRootOutcome)])> = executed
                    .iter()
                    .map(|scope| (scope.roots.as_slice(), scope.root_outcomes.as_slice()))
                    .collect();
                let (
                    generation_roots,
                    cached_root_count,
                    generated_root_count,
                    failed_roots,
                    has_overlap,
                ) = aggregate_root_outcomes(&outcome_refs);

                let (model_instance_count, generated_instance_count) = if !has_overlap {
                    let model_count: usize = executed
                        .iter()
                        .map(|scope| {
                            scope
                                .payload
                                .get("model_instance_count")
                                .and_then(Value::as_u64)
                                .unwrap_or_default() as usize
                        })
                        .sum();
                    let gen_count: usize = executed
                        .iter()
                        .map(|scope| {
                            scope
                                .payload
                                .get("generated_instance_count")
                                .and_then(Value::as_u64)
                                .unwrap_or_default() as usize
                        })
                        .sum();
                    (model_count, gen_count)
                } else {
                    // 若存在某个作用域正好覆盖全部去重根且无未更新项，可优先复用；否则按去重根实盘/投影数。
                    let unique_count =
                        count_unique_instances_across_roots(&generation_roots).await?;
                    (unique_count, unique_count)
                };

                let results: Vec<Value> = executed.into_iter().map(|s| s.payload).collect();
                let model_available = model_instance_count > 0;

                anyhow::Ok(json!({
                    "requested_refnos": requested_refnos,
                    "model_available": model_available,
                    "model_instance_count": model_instance_count,
                    "generated_instance_count": generated_instance_count,
                    "generation_root_count": generation_roots.len(),
                    "generation_roots": generation_roots,
                    "cached_root_count": cached_root_count,
                    "generated_root_count": generated_root_count,
                    "failed_root_count": failed_roots.len(),
                    "failed_roots": failed_roots,
                    "failed_scope_count": failed_scopes.len(),
                    "failed_scopes": failed_scopes,
                    "results": results,
                }))
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 持久全库重建的 `wait=True` 靠 `drain_queue_until_empty` 等结果，它派发队列里所有能跑的行：
/// 别的 dbnum 的排队行会被顺带执行；运行中的行说明另有一路排空在进行，两路各算各的独占位。
/// `held` 行不会被派发，同库排队行由调度器并进这次重建任务（`admission_state = "merged"`）。
fn rows_drained_beyond_rebuild(
    rows: &[aios_database::data_interface::batch_scheduler::QueueRow],
    dbnum: u32,
) -> Vec<String> {
    rows.iter()
        .filter(|row| row.state == "running" || (row.state == "queued" && row.dbnum != dbnum))
        .map(|row| {
            format!(
                "task_id={} dbnum={} intent={} state={}",
                row.task_id, row.dbnum, row.intent, row.state
            )
        })
        .collect()
}

/// 按 `model_read_route` 触发整库即时生成（memory 路由）或持久全库重建（database 路由 + `force=True`）。
///
/// `timeout_secs` 只约束 memory 路由的等待。database 路由 `wait=True` 在当前线程排空共享队列直到
/// 重建任务结束，耗时随整库规模、不受 `timeout_secs` 约束；队列里有运行中的任务或别的 dbnum 的
/// 排队任务时直接拒绝，不顺带执行它们。
#[pyfunction]
#[pyo3(signature = (dbnum, force=false, wait=true, timeout_secs=600))]
pub fn ensure_dbnum(
    py: Python<'_>,
    dbnum: u32,
    force: bool,
    wait: bool,
    timeout_secs: u64,
) -> PyResult<Py<PyAny>> {
    ensure_full()?;
    let value = py
        .detach(|| {
            runtime().block_on(async {
                use aios_database::data_interface::batch_scheduler::BatchScheduler;
                use aios_database::data_interface::batch_worker::drain_queue_until_empty;
                use aios_database::data_interface::model_dbnum_ensure;
                use aios_database::data_interface::model_read_route::route_for;
                use aios_database::data_interface::model_rebuild;
                use aios_database::data_interface::task_registry::{TaskRegistry, TaskState};

                let route = route_for(dbnum).await?;
                let mgr = crate::db_api::manager().await?.clone();
                if route.is_database() {
                    if !force {
                        anyhow::bail!(
                            "dbnum={dbnum} 当前以 database 模型为准；整库即时 ensure 只服务 memory-routed 投影，需要持久全库重建时请传 force=True"
                        );
                    }
                    aios_database::data_interface::initialization_phase::require_model_generation()?;
                    let scheduler = BatchScheduler::global();
                    scheduler.restore_persisted_pause().await?;
                    if wait && scheduler.is_paused() {
                        anyhow::bail!(
                            "队列处于持久化暂停状态，先调用 aios_db.incr.queue_resume() 解除（或传 wait=False 仅入队）"
                        );
                    }
                    if wait {
                        let blockers = rows_drained_beyond_rebuild(&scheduler.snapshot(), dbnum);
                        if !blockers.is_empty() {
                            anyhow::bail!(
                                "dbnum={dbnum} 整库重建的 wait=True 要当场排空整个共享队列，而队列里还有别的任务：{}；等待会顺带执行它们。先用 aios_db.incr.queue_status() 查看，确需执行就先调 aios_db.incr.execute_manual() 消化完再重试，或传 wait=False 只入队",
                                blockers.join("；")
                            );
                        }
                    }
                    let receipt = model_rebuild::start(&mgr, dbnum).await?;
                    if !wait {
                        let task_state = TaskRegistry::global()
                            .get(&receipt.task_id)
                            .map(|entry| entry.state.as_str())
                            .unwrap_or("queued");
                        return anyhow::Ok(json!({
                            "task_id": receipt.task_id,
                            "dbnum": receipt.dbnum,
                            "expected_roots": receipt.expected_roots,
                            "state": task_state,
                            "admission_state": receipt.state,
                            "route": route.source.as_str(),
                            "model_source": route.source.as_str(),
                            "model_source_reason": route.reason.map(|reason| reason.as_str()),
                            "durable": true,
                        }));
                    }
                    let drained = drain_queue_until_empty(&mgr).await;
                    let entry = TaskRegistry::global().get(&receipt.task_id).with_context(
                        || {
                            format!(
                                "dbnum={dbnum} 整库模型重建任务 {} 未出现在任务注册表中",
                                receipt.task_id
                            )
                        },
                    )?;
                    if entry.state == TaskState::Failed {
                        let error = entry
                            .result
                            .as_ref()
                            .and_then(|res| res.get("error"))
                            .and_then(Value::as_str)
                            .unwrap_or("整库模型重建失败");
                        anyhow::bail!("dbnum={dbnum} 整库模型重建失败: {error}");
                    }
                    if !entry.state.is_terminal() {
                        if !aios_database::options::data_incremental() {
                            anyhow::bail!(
                                "dbnum={dbnum} 整库模型重建任务 {} 仍处于 {}：当前进程 data_incremental=false（{}），drain_queue_until_empty 未消费队列任务；请开启 data_incremental 或传 wait=False 仅入队",
                                receipt.task_id,
                                entry.state.as_str(),
                                aios_database::options::DATA_INCREMENTAL_ENV
                            );
                        }
                        anyhow::bail!(
                            "dbnum={dbnum} 整库模型重建任务 {} 未进入终态（state={}，drained={}）：可能被队列暂停或同库运行中任务阻塞",
                            receipt.task_id,
                            entry.state.as_str(),
                            drained
                        );
                    }
                    return anyhow::Ok(json!({
                        "task_id": receipt.task_id,
                        "dbnum": receipt.dbnum,
                        "expected_roots": receipt.expected_roots,
                        "state": entry.state.as_str(),
                        "admission_state": receipt.state,
                        "route": route.source.as_str(),
                        "model_source": route.source.as_str(),
                        "model_source_reason": route.reason.map(|reason| reason.as_str()),
                        "durable": true,
                        "drained": drained,
                        "task": entry,
                    }));
                }

                let project = mgr.db_option.project_name.clone();
                let receipt = if force {
                    model_dbnum_ensure::start_forced(mgr, &project, dbnum).await?
                } else {
                    model_dbnum_ensure::start(mgr, &project, dbnum).await?
                };
                if !wait {
                    return anyhow::Ok(json!({
                        "task_id": receipt.task_id,
                        "dbnum": receipt.dbnum,
                        "expected_roots": receipt.expected_roots,
                        "already_ready": receipt.already_ready,
                        "source_sesno": receipt.source_sesno,
                        "state": receipt.state,
                        "route": route.source.as_str(),
                        "model_source": route.source.as_str(),
                        "model_source_reason": route.reason.map(|reason| reason.as_str()),
                        "durable": false,
                    }));
                }

                let deadline = Instant::now() + Duration::from_secs(timeout_secs.max(1));
                let entry = loop {
                    let Some(entry) = TaskRegistry::global().get(&receipt.task_id) else {
                        anyhow::bail!("整库即时任务 {} 在结束前从任务表消失", receipt.task_id);
                    };
                    if entry.state.is_terminal() {
                        break entry;
                    }
                    if Instant::now() >= deadline {
                        anyhow::bail!(
                            "等待 dbnum={dbnum} 整库生成任务 {} 超时 ({timeout_secs}s)",
                            receipt.task_id
                        );
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                };
                if entry.state == TaskState::Failed {
                    let error = entry
                        .result
                        .as_ref()
                        .and_then(|res| res.get("error"))
                        .and_then(Value::as_str)
                        .unwrap_or("整库即时模型生成失败");
                    anyhow::bail!("dbnum={dbnum} 整库即时生成失败: {error}");
                }
                anyhow::Ok(json!({
                    "task_id": receipt.task_id,
                    "dbnum": receipt.dbnum,
                    "expected_roots": receipt.expected_roots,
                    "already_ready": receipt.already_ready,
                    "source_sesno": receipt.source_sesno,
                    "state": entry.state.as_str(),
                    "route": route.source.as_str(),
                    "model_source": route.source.as_str(),
                    "model_source_reason": route.reason.map(|reason| reason.as_str()),
                    "durable": false,
                    "detail": entry.detail,
                    "result": entry.result,
                }))
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 查询整库生成根清单与就绪状态（与 HTTP `GET /api/v1/dbnums/{dbnum}/model/roots` 同源，连接层只读）。
#[pyfunction]
#[pyo3(signature = (dbnum, task_id=None, only_ready=false))]
pub fn dbnum_roots(
    py: Python<'_>,
    dbnum: u32,
    task_id: Option<String>,
    only_ready: bool,
) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let value = py
        .detach(|| {
            runtime().block_on(async {
                use aios_database::data_interface::model_coverage::generation_roots_cache_current;
                use aios_database::data_interface::model_dbnum_ensure::{
                    current_roots, task_roots,
                };

                let view = match task_id.as_deref() {
                    Some(task_id) => task_roots(task_id, dbnum).with_context(|| {
                        format!("dbnum model task snapshot 不存在或不属于 dbnum={dbnum}: {task_id}")
                    })?,
                    None => current_roots(dbnum).await?,
                };
                let durable_ready = if task_id.is_none() {
                    let refnos: Vec<String> = view
                        .roots
                        .iter()
                        .map(|root| root.generation_root.clone())
                        .collect();
                    Some(generation_roots_cache_current(&refnos).await?)
                } else {
                    None
                };
                let durable_ready_total = durable_ready.as_ref().map(|covered| covered.len());
                let roots: Vec<_> = view
                    .roots
                    .into_iter()
                    .map(|mut root| {
                        if let Some(covered) = &durable_ready {
                            root.durable_ready = Some(covered.contains(&root.generation_root));
                        }
                        root
                    })
                    .filter(|root| !only_ready || root.ready)
                    .collect();
                anyhow::Ok(json!({
                    "source": "direct",
                    "task_id": view.task_id,
                    "dbnum": view.dbnum,
                    "source_sesno": view.source_sesno,
                    "source_file": view.source_file,
                    "total": view.total,
                    "ready_total": view.ready_total,
                    "ready_source": "process_projection",
                    "durable_ready_total": durable_ready_total,
                    "only_ready": only_ready,
                    "roots": roots,
                }))
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 补全指定 dbnum 列表的显示用粗网格（LOD1，写 `meshes_dir()/lod1-v1/`；不写库）。
#[pyfunction]
pub fn backfill_lod1(py: Python<'_>, dbnums: Vec<u32>) -> PyResult<Py<PyAny>> {
    ensure_full()?;
    let report = py
        .detach(|| {
            runtime().block_on(async {
                let mut dbnums = dbnums;
                dbnums.sort_unstable();
                dbnums.dedup();
                anyhow::ensure!(!dbnums.is_empty(), "dbnums 不能为空");
                let mesh_dir = aios_database::options::meshes_dir_for(&db_option().await?);
                tokio::task::spawn_blocking(move || {
                    aios_database::fast_model::mesh_lod1::prepare_canonical_lod1(&mesh_dir)
                })
                .await
                .map_err(|error| anyhow::anyhow!("标准图元粗网格预生成任务异常结束: {error}"))?;
                let service =
                    aios_database::fast_model::e3d_model_service::E3dModelService::from_current()
                        .await?;
                let mut total = aios_database::fast_model::mesh_lod1::Lod1BackfillReport::default();
                for dbnum in dbnums {
                    match service.backfill_lod1(dbnum, &|_, _| {}).await {
                        Ok(report) => total.absorb(report),
                        Err(error) => {
                            total.dbnums_failed.push((dbnum, format!("{error:#}")));
                        }
                    }
                }
                anyhow::Ok(total)
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &report)
}

/// 等待指定 dbnum 的待落盘模型行真正写入持久库（非持久介质下补刷一次 `persist_dbnum`）。
#[pyfunction]
#[pyo3(signature = (dbnum, timeout_secs=300.0))]
pub fn wait_durable(py: Python<'_>, dbnum: u32, timeout_secs: f64) -> PyResult<Py<PyAny>> {
    ensure_full()?;
    let value = py
        .detach(|| {
            runtime().block_on(async {
                anyhow::ensure!(
                    timeout_secs.is_finite() && timeout_secs > 0.0,
                    "timeout_secs 必须为正有限数，收到 {timeout_secs}"
                );
                let flush =
                    aios_database::fast_model::model_db_adapter::wait_until_model_rows_are_durable(
                        dbnum,
                        Duration::from_secs_f64(timeout_secs),
                    )
                    .await?;
                anyhow::Ok(json!({
                    "dbnum": dbnum,
                    "medium": flush.medium.as_str(),
                    "durable": flush.medium.is_durable(),
                    "roots": flush.roots,
                    "waited_ms": flush.waited.as_millis() as u64,
                }))
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 查询任意节点（含 SITE / ZONE）的模型状态与生成预检（与 HTTP `GET /api/v1/node/model-status` 同源，连接层只读）。
#[pyfunction]
pub fn node_status(py: Python<'_>, refno: String) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let status = py
        .detach(|| {
            runtime().block_on(async {
                let refno_enum = parse_refno_enum(&refno)?;
                let node = aios_database::fast_model::e3d_model_service::parse_refno(
                    &refno_enum.to_pdms_str(),
                )?;
                let tree = crate::db_api::direct_tree().await?;
                let mgr = crate::db_api::manager().await?;
                let (project, mdb) = crate::db_api::current_identity();
                aios_database::web_service::node_model_status_for_manager(
                    mgr, tree, node, &project, &mdb,
                )
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &status)
}

fn page_records_across_roots<T>(
    per_root: Vec<(String, Vec<T>)>,
    cursor: usize,
    limit: usize,
) -> (Vec<T>, usize, Option<usize>, Vec<(String, usize)>) {
    let per_root_total: Vec<(String, usize)> = per_root
        .iter()
        .map(|(root, records)| (root.clone(), records.len()))
        .collect();
    let total: usize = per_root_total.iter().map(|(_, count)| *count).sum();
    let items: Vec<T> = per_root
        .into_iter()
        .flat_map(|(_, records)| records)
        .skip(cursor)
        .take(limit)
        .collect();
    let next = cursor.saturating_add(items.len());
    let next_cursor = (next < total).then_some(next);
    (items, total, next_cursor, per_root_total)
}

fn slice_model_records_window(
    records: Vec<aios_database::fast_model::model_record_reader::ModelRecord>,
    skip: usize,
    limit: usize,
) -> (
    Vec<aios_database::fast_model::model_record_reader::ModelRecord>,
    usize,
    bool,
) {
    let window =
        aios_database::fast_model::model_record_reader::slice_model_records(records, skip, limit);
    (window.rows, window.skip_consumed, window.more)
}

async fn collect_records_for_route(
    route: &aios_database::data_interface::model_read_route::ModelReadRoute,
    roots: &[String],
    parsed_roots: &[RefnoEnum],
    page: Option<(usize, usize)>,
) -> anyhow::Result<(
    Vec<(
        String,
        Vec<aios_database::fast_model::model_record_reader::ModelRecord>,
    )>,
    Option<(
        Vec<aios_database::fast_model::model_record_reader::ModelRecord>,
        usize,
        Option<usize>,
    )>,
    Vec<String>,
    Vec<String>,
    &'static str,
)> {
    use aios_database::data_interface::model_read_route::publication_policy;
    use aios_database::fast_model::e3d_model_service::parse_refno as parse_e3d_refno;
    use aios_database::fast_model::model_db_adapter::required_room_generation;
    use aios_database::fast_model::model_memory_store::{ModelMemoryStore, ProjectionScope};
    use aios_database::fast_model::model_read_pool::{model_records_of_root, model_records_window};
    use aios_database::fast_model::model_record_reader::overlay_records_under_node;

    let dbnum = route.dbnum;
    let store = ModelMemoryStore::global();
    let scope = ProjectionScope::Current;
    let durable_fallback = route.allows_durable_fallback();
    let mut durable_fallback_roots = Vec::new();
    let mut expanded_roots = Vec::with_capacity(roots.len());

    for (name, root_enum) in roots.iter().zip(parsed_roots) {
        let root = parse_e3d_refno(&root_enum.to_pdms_str())?;
        let under = if route.is_database() || store.receipt(scope, root).is_some() {
            vec![(root, None)]
        } else {
            let above = store.receipt_roots_under(scope, root);
            if !above.is_empty() {
                above
                    .into_iter()
                    .map(|generation_root| (generation_root, None))
                    .collect()
            } else if let Some(generation_root) = store.receipt_root_above(scope, root) {
                vec![(generation_root, Some(root))]
            } else if durable_fallback {
                durable_fallback_roots.push(name.clone());
                vec![(root, None)]
            } else {
                Vec::new()
            }
        };
        expanded_roots.push((name.clone(), under));
    }

    let mut memory_overlay_used = false;
    let mut per_root = Vec::with_capacity(roots.len());
    let mut page_skip = page.map(|(skip, _)| skip).unwrap_or_default();
    let mut page_room = page.map(|(_, limit)| limit).unwrap_or_default();
    let mut page_rows = Vec::new();
    let mut page_accounted = 0usize;
    let mut page_more = false;
    let paging = page.is_some();

    for (name, under) in &expanded_roots {
        if paging && page_room == 0 {
            page_more = true;
            break;
        }
        let mut records = Vec::new();
        for (root, below) in under {
            if paging && page_room == 0 {
                page_more = true;
                break;
            }
            if store.receipt(scope, *root).is_some() {
                memory_overlay_used = true;
            }
            if paging {
                let (rows, skip_consumed, more) = match below {
                    Some(node) => slice_model_records_window(
                        overlay_records_under_node(store, *root, *node)?,
                        page_skip,
                        page_room,
                    ),
                    None => {
                        let refno = RefnoEnum::from(RefU64::from_two_nums(root.word0, root.word1));
                        let (window, _) = model_records_window(refno, page_skip, page_room).await?;
                        (window.rows, window.skip_consumed, window.more)
                    }
                };
                page_accounted += skip_consumed + rows.len();
                page_skip = page_skip.saturating_sub(skip_consumed);
                page_room = page_room.saturating_sub(rows.len());
                page_rows.extend(rows);
                if more {
                    page_more = true;
                    break;
                }
                continue;
            }
            match below {
                Some(node) => records.extend(overlay_records_under_node(store, *root, *node)?),
                None => {
                    let refno = RefnoEnum::from(RefU64::from_two_nums(root.word0, root.word1));
                    let (rows, _) = model_records_of_root(refno).await?;
                    records.extend(rows);
                }
            }
        }
        per_root.push((name.clone(), records));
        if page_more {
            break;
        }
    }

    let returned = page_rows.len();
    let ready_page = page.map(|(cursor, _)| {
        let total = if page_more {
            page_accounted + 1
        } else {
            page_accounted
        };
        let next_cursor = page_more.then_some(cursor + returned);
        (page_rows, total, next_cursor)
    });

    let source = if route.is_database() && memory_overlay_used {
        "rocksdb+memory-overlay"
    } else if !durable_fallback_roots.is_empty() {
        "model-memory+rocksdb-fallback"
    } else {
        route.source.records_source_label()
    };

    let incomplete_roots = if route.is_database() || !publication_policy(true).uses_process_store()
    {
        Vec::new()
    } else {
        let room_required = aios_database::options::room_membership();
        let room_generation = required_room_generation().ok().flatten();
        expanded_roots
            .iter()
            .flat_map(|(_, under)| under.iter().map(|(root, _)| *root))
            .filter_map(|root| {
                let receipt = store.receipt(scope, root)?;
                let complete = (!room_required || room_generation.is_some())
                    && store.publication_ack(scope, root).is_some_and(|ack| {
                        ack.dbnum == dbnum
                            && ack.source_sesno >= receipt.source_sesno
                            && ack.geometry_count == receipt.geometry_count
                            && ack.room_membership == room_required
                            && ack.room_generation.as_deref() == room_generation.as_deref()
                    });
                (!complete).then(|| format!("{}/{}", root.word0, root.word1))
            })
            .collect()
    };

    Ok((
        per_root,
        ready_page,
        durable_fallback_roots,
        incomplete_roots,
        source,
    ))
}

async fn records_of_group_json(
    tree: &std::sync::Arc<aios_database::data_interface::direct_tree::DirectTreeService>,
    requested: &str,
    group: RefU64,
    cursor: usize,
    limit: usize,
) -> anyhow::Result<Value> {
    use aios_database::data_interface::model_read_route::route_for;

    let tree_for_scope = tree.clone();
    let (scope, batches) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let scope = tree_for_scope
            .group_scope(group)?
            .context("请求的分组展开前已不再是分组")?;
        let mut batches: Vec<(u32, Vec<String>)> = Vec::new();
        for &member in &scope.members {
            let name = RefnoEnum::from(member).to_pdms_str();
            let Some(dbnum) = tree_for_scope.dbnum_of(member) else {
                continue;
            };
            match batches.iter_mut().find(|(batch, _)| *batch == dbnum) {
                Some((_, names)) => names.push(name),
                None => batches.push((dbnum, vec![name])),
            }
        }
        Ok((scope, batches))
    })
    .await
    .map_err(|error| anyhow::anyhow!("group scope task failed: {error}"))??;

    let mut by_member = HashMap::new();
    let mut routes = Vec::with_capacity(batches.len());
    let mut routed = Vec::with_capacity(batches.len());
    let mut sources = Vec::with_capacity(batches.len());
    let mut durable_fallback_roots = Vec::new();
    let mut incomplete_roots = Vec::new();

    for (dbnum, names) in batches {
        let route = route_for(dbnum).await?;
        let parsed: Vec<RefnoEnum> = names
            .iter()
            .map(|name| parse_refno_enum(name))
            .collect::<anyhow::Result<_>>()?;
        let (per_root, _, fallback, incomplete, source) =
            collect_records_for_route(&route, &names, &parsed, None).await?;
        by_member.extend(per_root);
        durable_fallback_roots.extend(fallback);
        incomplete_roots.extend(incomplete);
        routes.push(json!({
            "dbnum": dbnum,
            "source": source,
            "model_source": route.source.as_str(),
            "model_source_reason": route.reason.map(|reason| reason.as_str()),
            "durable": route.is_database(),
        }));
        sources.push(source);
        routed.push(route);
    }

    let scope_refnos: Vec<String> = scope
        .members
        .iter()
        .map(|member| RefnoEnum::from(*member).to_pdms_str())
        .collect();
    let mut seen = HashSet::new();
    let per_root: Vec<(String, Vec<_>)> = scope_refnos
        .iter()
        .filter_map(|name| {
            let mut records = by_member.remove(name)?;
            records.retain(|record| {
                seen.insert((
                    record.inst.refno,
                    record
                        .tube
                        .as_ref()
                        .map(|tube| (tube.from.clone(), tube.to.clone(), tube.ordinal)),
                ))
            });
            Some((name.clone(), records))
        })
        .collect();
    let (items, total, next_cursor, _) = page_records_across_roots(per_root, cursor, limit);
    let source = match sources.split_first() {
        None => "none",
        Some((first, rest)) if rest.iter().all(|item| item == first) => *first,
        Some(_) => "mixed",
    };
    let single = match routed.as_slice() {
        [route] => Some(*route),
        _ => None,
    };
    let (snapshot_epoch, session_vector) = crate::db_api::mdb_snapshot_epoch_and_vector();
    let mut body = json!({
        "source": source,
        "dbnum": single.as_ref().map(|route| route.dbnum),
        "model_source": single.as_ref().map(|route| route.source.as_str()),
        "model_source_reason": single
            .as_ref()
            .and_then(|route| route.reason.map(|reason| reason.as_str())),
        "durable": !routed.is_empty() && routed.iter().all(|route| route.is_database()),
        "complete": incomplete_roots.is_empty(),
        "incomplete_roots": incomplete_roots,
        "durable_fallback_roots": durable_fallback_roots,
        "snapshot_epoch": snapshot_epoch,
        "session_vector": session_vector,
        "items": items,
        "total": total,
        "truncated": next_cursor.is_some(),
        "next_cursor": next_cursor,
        "generation_root": requested,
        "expanded_from_group": true,
        "scope_refnos": scope_refnos,
        "unresolved_count": scope.unresolved.len(),
        "routes": routes,
    });
    if !scope.unresolved.is_empty() {
        body["unresolved"] = Value::Array(unresolved_slots_json(&scope.unresolved));
    }
    Ok(body)
}

/// 按生成根分页查询模型实例与隐式管身记录（与 HTTP `POST /api/v1/model/records` 同源，连接层只读）。
#[pyfunction]
#[pyo3(signature = (refno, cursor=0, limit=1000))]
pub fn records(
    py: Python<'_>,
    refno: Bound<'_, PyAny>,
    cursor: usize,
    limit: usize,
) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let (roots, batch) = if let Ok(single) = refno.extract::<String>() {
        (vec![single], false)
    } else if let Ok(many) = refno.extract::<Vec<String>>() {
        (many, true)
    } else {
        return Err(PyRuntimeError::new_err(
            "refno 必须是字符串（'a/b'）或字符串列表（['a/b', ...]）",
        ));
    };

    let value = py
        .detach(|| {
            runtime().block_on(async {
                use aios_database::data_interface::group_membership::is_group_noun;
                use aios_database::data_interface::model_read_route::route_for;
                use aios_database::fast_model::e3d_model_service::E3dModelService;

                anyhow::ensure!(!roots.is_empty(), "refno 列表不能为空");
                if batch {
                    anyhow::ensure!(
                        roots.len() <= MAX_MODEL_RECORDS_ROOTS,
                        "批量查询最多支持 {MAX_MODEL_RECORDS_ROOTS} 个根，收到 {}",
                        roots.len()
                    );
                }
                let parsed_roots: Vec<RefnoEnum> = roots
                    .iter()
                    .map(|raw| parse_refno_enum(raw))
                    .collect::<anyhow::Result<_>>()?;
                let normalized_roots: Vec<String> =
                    parsed_roots.iter().map(RefnoEnum::to_pdms_str).collect();
                if batch {
                    let mut seen = HashSet::with_capacity(normalized_roots.len());
                    for root in &normalized_roots {
                        anyhow::ensure!(seen.insert(root.as_str()), "批量查询根重复: {root}");
                    }
                }
                let limit = limit.clamp(1, 5000);

                if !batch {
                    let refu = parsed_roots[0].refno();
                    if let Ok(tree) = crate::db_api::direct_tree().await {
                        let tree_for_noun = tree.clone();
                        let is_group = tokio::task::spawn_blocking(move || {
                            tree_for_noun
                                .noun_of(refu)
                                .is_ok_and(|noun| is_group_noun(&noun))
                        })
                        .await
                        .unwrap_or(false);
                        if is_group {
                            return records_of_group_json(
                                &tree,
                                &normalized_roots[0],
                                refu,
                                cursor,
                                limit,
                            )
                            .await;
                        }
                    }
                }

                let mut dbnum: Option<u32> = None;
                for root in &normalized_roots {
                    let root_dbnum =
                        E3dModelService::dbnum_for_roots(std::slice::from_ref(root)).await?;
                    match dbnum {
                        None => dbnum = Some(root_dbnum),
                        Some(first) if first != root_dbnum => {
                            anyhow::bail!(
                                "批量查询的根必须属于同一个 dbnum: {} 在 {first}，{root} 在 {root_dbnum}",
                                normalized_roots[0]
                            );
                        }
                        Some(_) => {}
                    }
                }
                let dbnum = dbnum.expect("non-empty roots guarantees dbnum");
                let route = route_for(dbnum).await?;
                let (per_root, ready_page, durable_fallback_roots, incomplete_roots, source) =
                    collect_records_for_route(
                        &route,
                        &normalized_roots,
                        &parsed_roots,
                        if batch { None } else { Some((cursor, limit)) },
                    )
                    .await?;
                let (items, total, next_cursor, per_root_total) = match ready_page {
                    Some((items, total, next_cursor)) => (items, total, next_cursor, Vec::new()),
                    None => page_records_across_roots(per_root, cursor, limit),
                };

                let (snapshot_epoch, session_vector) =
                    crate::db_api::mdb_snapshot_epoch_and_vector();
                let mut payload = json!({
                    "source": source,
                    "dbnum": dbnum,
                    "model_source": route.source.as_str(),
                    "model_source_reason": route.reason.map(|reason| reason.as_str()),
                    "durable": route.is_database(),
                    "complete": incomplete_roots.is_empty(),
                    "incomplete_roots": incomplete_roots,
                    "durable_fallback_roots": durable_fallback_roots,
                    "snapshot_epoch": snapshot_epoch,
                    "session_vector": session_vector,
                    "items": items,
                    "total": total,
                    "truncated": next_cursor.is_some(),
                    "next_cursor": next_cursor,
                });
                if let Some(object) = payload.as_object_mut() {
                    if batch {
                        object.insert("generation_roots".into(), json!(normalized_roots));
                        object.insert(
                            "roots".into(),
                            json!(
                                per_root_total
                                    .iter()
                                    .map(|(root, total)| json!({
                                        "generation_root": root,
                                        "total": total,
                                    }))
                                    .collect::<Vec<_>>()
                            ),
                        );
                    } else {
                        object.insert("generation_root".into(), json!(normalized_roots[0]));
                    }
                }
                anyhow::Ok(payload)
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// Rebuild one historical source session into the dedicated process-local kv-mem.
#[pyfunction]
#[pyo3(signature = (dbnum, refno, *, sesno=None, time=None))]
pub fn gen_history(
    py: Python<'_>,
    dbnum: u32,
    refno: String,
    sesno: Option<u32>,
    time: Option<String>,
) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let selector =
        aios_database::fast_model::historical_model::parse_selector(sesno, time.as_deref())
            .map_err(|error| PyRuntimeError::new_err(error.to_string()))?;
    let refno =
        aios_database::fast_model::e3d_model_service::parse_refno(&clean_refno_text(&refno))
            .map_err(|error| PyRuntimeError::new_err(error.to_string()))?;
    let result = py
        .detach(|| {
            runtime().block_on(aios_database::fast_model::historical_model::generate_historical(
                aios_database::fast_model::historical_model::HistoricalModelRequest {
                    dbnum,
                    refno,
                    selector,
                    failure_policy: aios_database::data_interface::geom_error::GeometryFailurePolicy::Required,
                },
            ))
        })
        .map_err(|error| PyRuntimeError::new_err(error.to_string()))?;
    pythonized(py, &result)
}

/// 查询进程内历史快照（`snapshot` / `instances` / `tubes` / `geometry` / `attributes`）。
///
/// 当 `tool == "attributes"` 时，须传 `arguments={"refno": "a/b"}`，调用
/// `HistoricalModelStore::attributes_at` 读取该构件在快照会话下的完整属性。
#[pyfunction]
#[pyo3(signature = (snapshot_key, tool, arguments=None))]
pub fn query_history(
    py: Python<'_>,
    snapshot_key: String,
    tool: String,
    arguments: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let arguments: Option<Value> = match arguments {
        Some(obj) => Some(depythonize(&obj)?),
        None => None,
    };
    let value = py
        .detach(|| {
            runtime().block_on(async {
                let store =
                    aios_database::fast_model::historical_model::HistoricalModelStore::global()
                        .await?;
                if tool == "attributes" {
                    let args_obj = arguments
                        .as_ref()
                        .and_then(Value::as_object)
                        .context("tool='attributes' 需要传入字典 arguments={'refno': 'a/b'}")?;
                    let raw_refno = args_obj
                        .get("refno")
                        .and_then(Value::as_str)
                        .map(clean_refno_text)
                        .filter(|value| !value.is_empty())
                        .context(
                            "tool='attributes' 需要非空的 arguments['refno']（如 '24384/23262'）",
                        )?;
                    let service = crate::db_api::element_attributes().await?;
                    return store
                        .attributes_at(&snapshot_key, &raw_refno, service)
                        .await
                        .map_err(|error| anyhow::anyhow!("{error}"));
                }
                store.query(&snapshot_key, &tool).await
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

#[pyfunction]
pub fn drop_history(py: Python<'_>, snapshot_key: String) -> PyResult<()> {
    ensure_connected()?;
    py.detach(|| {
        runtime().block_on(async {
            let store =
                aios_database::fast_model::historical_model::HistoricalModelStore::global().await?;
            store.drop_snapshot(&snapshot_key).await
        })
    })
    .map_err(anyhow_to_py)
}

/// 刷新指定 refno 集的 `inst_relate` aabb，返回真发生变化的元素列表
/// `[{refno, noun}, ...]`（noun 留给调用方分辨面板与构件）。
///
/// `durable=True` 走定向增量入口（`update_inst_relate_aabbs_by_refnos_incremental`，
/// 生产上 TransformOnly / 定向 regen 用的就是它）：直写时把 AABB 指针与 spatial
/// epoch 放进同一个事务。默认 False 走普通刷新——包围盒确有变化时同样带 epoch
/// bump。两条路都不再逐目标排房间待办行：房间归属随生成根在任务内算、随模型块同事务
/// 落边（ADR-073 D1），绑定侧没有单独的房间入口，看结果走 `room.code|nodes|names`。
#[pyfunction]
#[pyo3(signature = (refnos, replace=false, durable=false))]
pub fn update_aabbs(
    py: Python<'_>,
    refnos: Vec<String>,
    replace: bool,
    durable: bool,
) -> PyResult<Py<PyAny>> {
    ensure_full()?;
    let value = py
        .detach(|| {
            runtime().block_on(async {
                aios_database::data_interface::initialization_phase::require_model_generation()?;
                let refnos = parse_refnos(refnos);
                let changes = if durable {
                    aios_database::fast_model::aabb_refresh::
                        update_inst_relate_aabbs_by_refnos_incremental(&refnos, replace)
                    .await?
                } else {
                    aios_database::fast_model::aabb_refresh::update_inst_relate_aabbs_by_refnos(
                        &refnos, replace,
                    )
                    .await?
                };
                anyhow::Ok(serde_json::Value::Array(
                    changes
                        .iter()
                        .map(|change| {
                            json!({
                                "refno": change.refno.to_string(),
                                "noun": change.noun,
                            })
                        })
                        .collect(),
                ))
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

fn insert_mesh_purge_fields(
    object: &mut serde_json::Map<String, Value>,
    purge: &aios_database::data_interface::mesh_purge::MeshPurgeReport,
) {
    object.insert("mesh_files_removed".into(), json!(purge.removed));
    object.insert("mesh_files_absent".into(), json!(purge.absent));
    object.insert("mesh_files_failed".into(), json!(purge.failed.len()));
    object.insert(
        "mesh_files_failed_detail".into(),
        purge
            .failed
            .iter()
            .map(|(mesh_id, reason)| json!({ "mesh_id": mesh_id, "reason": reason }))
            .collect(),
    );
    object.insert("inst_geo_removed".into(), json!(purge.inst_geo_removed));
    object.insert(
        "shared_unit_skipped".into(),
        json!(purge.shared_unit_skipped),
    );
    object.insert("in_use_kept".into(), json!(purge.in_use_kept));
    object.insert("lod1_removed".into(), json!(purge.lod1_removed));
}

/// 删失败的网格逐条告警（HTTP `annotate_geometry_purge` 的 `log::warn!` 同一口径；绑定走 stderr）。
fn warn_mesh_purge_failures(
    what: &str,
    purge: &aios_database::data_interface::mesh_purge::MeshPurgeReport,
) {
    for (mesh_id, reason) in &purge.failed {
        eprintln!("{what}：网格 {mesh_id} 删除失败（{reason}）");
    }
}

/// 删除元素（含其 pe 子树）的全部模型数据：对齐 HTTP `DELETE /api/v1/model/subtree`
/// （`handlers::model_delete_subtree` + `AiosDBManager::clear_model_scope`）。
///
/// 两段式：先对**全部** refno 做完解析、`GPWL`/`GPSET` 分组拒绝（服务端同口径）、经 `DirectTreeService`
/// 解出覆盖范围内的生成根（兼容普通节点与容器节点）、按 `model_read_route::route_for` 定路由并检查同库
/// 整库模型任务冲突，全部通过才开始删——任何一个被拒，一个都不删。取树 / 解根失败（树不可用、元素不存在、
/// OWNER 环、IO 失败）直接报错，与 HTTP 同口径，不回退空根集；子树里本来没有生成根时照常按请求节点清理。
/// 删除段逐个走 `scope_memory_only` 或持久清理路径，每个清理成功后调用
/// `model_scope_regen::discard_covered_by` 撤掉被覆盖的未完成重生成留痕；中途失败时报错列出此前已删除的 refno。
/// `refnos` 不能为空；`chunk_size` 仅校验 `> 0` 作兼容保留；`purge_meshes=True` 时一并清理范围内引用的孤儿
/// `.mesh` 与 `inst_geo` 行，删失败的网格逐条告警并进 `mesh_files_failed_detail`。
/// 入口过 `require_model_generation()` 初始化门：有意比 HTTP 严（HTTP 该 handler 入口不调）。
#[pyfunction]
#[pyo3(signature = (refnos, chunk_size=100, purge_meshes=false))]
pub fn delete_subtree(
    py: Python<'_>,
    refnos: Vec<String>,
    chunk_size: usize,
    purge_meshes: bool,
) -> PyResult<Py<PyAny>> {
    ensure_full()?;
    let value = py
        .detach(|| {
            runtime().block_on(async {
                use aios_database::data_interface::generation_root::configured_delivery_unit_types;
                use aios_database::data_interface::group_membership::is_group_noun;
                use aios_database::data_interface::mesh_purge::{ClearGeometry, MeshPurgeReport};
                use aios_database::data_interface::model_read_route::{
                    ModelReadRoute, route_for, scope_memory_only,
                };
                use aios_database::data_interface::model_scope_regen::discard_covered_by;
                use aios_database::data_interface::task_registry::TaskRegistry;
                use aios_database::fast_model::e3d_model_service::E3dModelService;

                aios_database::data_interface::initialization_phase::require_model_generation()?;
                anyhow::ensure!(!refnos.is_empty(), "refnos 不能为空");
                anyhow::ensure!(chunk_size > 0, "delete chunk_size must be greater than zero");

                let parsed_refnos: Vec<RefnoEnum> = refnos
                    .iter()
                    .map(|raw| parse_refno_enum(raw))
                    .collect::<anyhow::Result<_>>()?;
                let mgr = crate::db_api::manager().await?.clone();
                let tree = crate::db_api::direct_tree().await?;
                let geometry = if purge_meshes {
                    ClearGeometry::Purge
                } else {
                    ClearGeometry::Keep
                };
                let reject_concurrent_dbnum_task = |dbnum: u32| -> anyhow::Result<()> {
                    if let Some(task) = TaskRegistry::global().active_dbnum_model_ensure(dbnum) {
                        anyhow::bail!(
                            "dbnum={dbnum} 已有整库模型任务 {} 在运行；范围清理不与它并发写同一库",
                            task.task_id
                        );
                    }
                    Ok(())
                };

                // 第一段：全部 refno 核对完（分组、解根、路由、并发冲突）才动手，任何一个被拒都一个不删。
                let mut planned = Vec::with_capacity(parsed_refnos.len());
                for refno in parsed_refnos {
                    let refu = refno.refno();
                    let refno_pdms = refno.to_pdms_str();

                    let tree_for_noun = tree.clone();
                    let is_group = tokio::task::spawn_blocking(move || {
                        tree_for_noun
                            .noun_of(refu)
                            .is_ok_and(|noun| is_group_noun(&noun))
                    })
                    .await
                    .unwrap_or(false);
                    if is_group {
                        anyhow::bail!(
                            "{refno_pdms} 是分组（GPWL / GPSET）：分组只登记成员、不拥有模型，清理请对成员或它们的主链节点做"
                        );
                    }

                    let tree_for_roots = tree.clone();
                    let roots = tokio::task::spawn_blocking(move || {
                        let unit_types = configured_delivery_unit_types();
                        tree_for_roots.generation_roots_in_subtree(refu, &unit_types)
                    })
                    .await
                    .map_err(|error| {
                        anyhow::anyhow!("direct generation-root task failed: {error}")
                    })?
                    .with_context(|| format!("{refno_pdms} 解不出生成根"))?;

                    let route =
                        match E3dModelService::dbnum_for_roots(std::slice::from_ref(&refno_pdms))
                            .await
                        {
                            Ok(dbnum) => Some(route_for(dbnum).await?),
                            Err(_) => None,
                        };
                    let memory_only_dbnum = route
                        .filter(|route| !route.is_database())
                        .map(|route| route.dbnum);
                    if let Some(dbnum) = memory_only_dbnum {
                        reject_concurrent_dbnum_task(dbnum)?;
                    }
                    planned.push((refno, refno_pdms, roots, route, memory_only_dbnum));
                }

                // 第二段：逐个删。核对与删之间仍可能有整库任务起来，删前再查一次。
                let mut deleted_refnos: Vec<String> = Vec::with_capacity(planned.len());
                let mut results = Vec::with_capacity(planned.len());
                let mut routes: Vec<Option<ModelReadRoute>> = Vec::with_capacity(planned.len());
                let mut total_purge = MeshPurgeReport::default();

                for (refno, refno_pdms, roots, route, memory_only_dbnum) in planned {
                    let mgr = mgr.clone();
                    let lookup = tree.clone();
                    let clear = async move {
                        let purge = mgr.clear_model_scope(refno, &roots, geometry).await?;
                        discard_covered_by(refno, lookup).await;
                        anyhow::Ok(purge)
                    };
                    let cleared = match memory_only_dbnum {
                        Some(dbnum) => match reject_concurrent_dbnum_task(dbnum) {
                            Ok(()) => scope_memory_only(dbnum, clear).await,
                            Err(error) => Err(error),
                        },
                        None => clear.await,
                    };
                    let purge = cleared.with_context(|| {
                        if deleted_refnos.is_empty() {
                            format!("清理 {refno_pdms} 失败（它本身可能已部分清理）；此前没有 refno 被删除")
                        } else {
                            format!(
                                "清理 {refno_pdms} 失败（它本身可能已部分清理）；此前已删除的 refno: [{}]",
                                deleted_refnos.join(", ")
                            )
                        }
                    })?;

                    let mut item = json!({
                        "requested_refno": refno_pdms,
                        "scope": "exact_subtree",
                        "status": "deleted",
                        "purge_meshes": purge_meshes,
                    });
                    if let Some(purge) = purge {
                        warn_mesh_purge_failures(
                            &format!("model.delete_subtree {refno_pdms}"),
                            &purge,
                        );
                        if let Some(object) = item.as_object_mut() {
                            insert_mesh_purge_fields(object, &purge);
                        }
                        total_purge.removed += purge.removed;
                        total_purge.absent += purge.absent;
                        total_purge.inst_geo_removed += purge.inst_geo_removed;
                        total_purge.shared_unit_skipped += purge.shared_unit_skipped;
                        total_purge.in_use_kept += purge.in_use_kept;
                        total_purge.lod1_removed += purge.lod1_removed;
                        total_purge.failed.extend(purge.failed);
                    }
                    if let Some(route) = route
                        && let Some(object) = item.as_object_mut()
                    {
                        object.insert("dbnum".into(), json!(route.dbnum));
                        object.insert("model_source".into(), json!(route.source.as_str()));
                        object.insert(
                            "model_source_reason".into(),
                            json!(route.reason.map(|reason| reason.as_str())),
                        );
                    }
                    deleted_refnos.push(refno_pdms);
                    routes.push(route);
                    results.push(item);
                }

                let mut summary = json!({
                    "requested_refnos": deleted_refnos,
                    "scope": "exact_subtree",
                    "status": "deleted",
                    "purge_meshes": purge_meshes,
                    "results": results,
                });
                if let Some(object) = summary.as_object_mut() {
                    if purge_meshes {
                        insert_mesh_purge_fields(object, &total_purge);
                    }
                    if let Some(Some(first)) = routes.first()
                        && routes
                            .iter()
                            .all(|route| route.is_some_and(|r| r.dbnum == first.dbnum))
                    {
                        object.insert("dbnum".into(), json!(first.dbnum));
                        object.insert("model_source".into(), json!(first.source.as_str()));
                        object.insert(
                            "model_source_reason".into(),
                            json!(first.reason.map(|reason| reason.as_str())),
                        );
                    }
                }
                anyhow::Ok(summary)
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 整库清理指定 dbnum 的模型面（对齐 HTTP `DELETE /api/v1/dbnums/{dbnum}/model` 与
/// `fast_delete::wipe_dbnum_model_face`）。
///
/// 校验 `dbnum > 0`、`watch_scope::admits(dbnum)` 及同库无在飞批次/整库重建/即时生成任务；
/// `purge_meshes=True` 时先在生成锁内收键、删库面后再清理该库引用的孤儿 `.mesh` 与 `inst_geo` 行，
/// 删失败的网格逐条告警并进 `mesh_files_failed_detail`。生成锁 / 任务 / 写后台占着这个库
/// （`ModelFaceGenerationBusy`）时报错以 `model_face_generation_busy:` 开头，属可重试冲突。
#[pyfunction]
#[pyo3(signature = (dbnum, purge_meshes=false))]
pub fn delete_dbnum(py: Python<'_>, dbnum: u32, purge_meshes: bool) -> PyResult<Py<PyAny>> {
    ensure_full()?;
    let value = py
        .detach(|| {
            runtime().block_on(async {
                use aios_database::data_interface::batch_scheduler::BatchScheduler;
                use aios_database::data_interface::fast_delete::{
                    ModelFaceGenerationBusy, wipe_dbnum_model_face,
                };
                use aios_database::data_interface::mesh_purge::ClearGeometry;
                use aios_database::data_interface::model_rebuild;
                use aios_database::data_interface::task_registry::TaskRegistry;
                use aios_database::data_interface::watch_scope;

                aios_database::data_interface::initialization_phase::require_model_generation()?;
                anyhow::ensure!(dbnum > 0, "dbnum must be greater than zero");
                if !watch_scope::admits(dbnum) {
                    anyhow::bail!("{}", watch_scope::excluded_reason(dbnum));
                }
                if let Some(row) = BatchScheduler::global()
                    .snapshot()
                    .into_iter()
                    .find(|row| row.dbnum == dbnum)
                {
                    anyhow::bail!(
                        "dbnum {dbnum} 有任务在跑（{}，task_id={}），稍后再清理模型",
                        row.state,
                        row.task_id
                    );
                }
                if let Some(receipt) = model_rebuild::active_for_dbnum(dbnum) {
                    anyhow::bail!(
                        "dbnum {dbnum} 有整库重建在飞（task_id={}），稍后再清理模型",
                        receipt.task_id
                    );
                }
                if let Some(entry) = TaskRegistry::global().active_dbnum_model_ensure(dbnum) {
                    anyhow::bail!(
                        "dbnum {dbnum} 有整库即时生成在飞（task_id={}），稍后再清理模型",
                        entry.task_id
                    );
                }

                let geometry = if purge_meshes {
                    ClearGeometry::Purge
                } else {
                    ClearGeometry::Keep
                };
                let result = wipe_dbnum_model_face(dbnum, geometry)
                    .await
                    .map_err(|error| {
                        let busy = error
                            .chain()
                            .any(|cause| cause.downcast_ref::<ModelFaceGenerationBusy>().is_some());
                        if busy {
                            error.context("model_face_generation_busy")
                        } else {
                            error
                        }
                    })?;

                let mut payload = json!({
                    "dbnum": result.dbnum,
                    "scope": "model_face",
                    "status": "deleted",
                    "database": result.database.as_str(),
                    "ref0s": result.ref0s,
                    "range_statements": result.range_statements,
                    "elapsed_ms": result.elapsed_ms,
                    "model_source_after": "memory",
                    "purge_meshes": purge_meshes,
                });
                if let Some(purge) = &result.geometry {
                    warn_mesh_purge_failures(&format!("model.delete_dbnum {dbnum}"), purge);
                    if let Some(object) = payload.as_object_mut() {
                        insert_mesh_purge_fields(object, purge);
                    }
                }
                anyhow::Ok(payload)
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 把内容寻址 `.mesh`（L0 或 `lod=1` 粗网格）转为 GLB（glTF 2.0 二进制）字节串。
///
/// 校验 `is_valid_geo_hash` 后从 `meshes_dir` 读取 `.mesh` 并调用 `mesh_glb::plant_mesh_to_glb`；
/// 给定 `out_path` 时一并写入磁盘。连接层即可用（只读磁盘 `.mesh`）。
#[pyfunction]
#[pyo3(signature = (geo_hash, out_path=None, lod=0))]
pub fn export_glb(
    py: Python<'_>,
    geo_hash: String,
    out_path: Option<PathBuf>,
    lod: u8,
) -> PyResult<Py<PyBytes>> {
    ensure_connected()?;
    let bytes = py
        .detach(|| -> anyhow::Result<Vec<u8>> {
            anyhow::ensure!(
                aios_database::web_service::mesh_glb::is_valid_geo_hash(&geo_hash),
                "geo_hash 只允许字母、数字与下划线: {geo_hash}"
            );
            let base = aios_database::options::meshes_dir();
            let dir = match lod {
                0 => base,
                1 => aios_database::fast_model::mesh_lod1::lod1_dir(&base),
                other => anyhow::bail!("lod 只支持 0 或 1，收到 {other}"),
            };
            let mesh_path = dir.join(format!("{geo_hash}.mesh"));
            let raw = std::fs::read(&mesh_path).with_context(|| {
                if lod == 0 {
                    format!("网格 {geo_hash} 不存在（{}）", mesh_path.display())
                } else {
                    format!("网格 {geo_hash} 没有粗精度副本（{}）", mesh_path.display())
                }
            })?;
            let mesh = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                aios_core::shape::pdms_shape::PlantMesh::des_from_bytes(&raw)
            }))
            .map_err(|_| anyhow::anyhow!("网格 {geo_hash} 的 .mesh 归档已损坏"))?
            .with_context(|| format!("网格 {geo_hash} 不是合法的 .mesh 归档"))?;
            let glb = aios_database::web_service::mesh_glb::plant_mesh_to_glb(&mesh)?;
            if let Some(out_path) = out_path {
                if let Some(parent) = out_path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)
                        .with_context(|| format!("创建输出目录 {} 失败", parent.display()))?;
                }
                std::fs::write(&out_path, &glb)
                    .with_context(|| format!("写 GLB 文件 {} 失败", out_path.display()))?;
            }
            Ok(glb)
        })
        .map_err(anyhow_to_py)?;
    Ok(PyBytes::new(py, &bytes).unbind())
}

/// 实例变换线性部分（列主序三列）的逆转置，OBJ 导出用它变换法线：非均匀缩放下直接乘线性部分会把法线带偏。
/// 第二个返回值表示行列式为负：镜像实例的三角形绕向要翻，面才保持朝外。奇异矩阵退回线性部分本身。
fn obj_normal_basis(linear: [[f32; 3]; 3]) -> ([[f32; 3]; 3], bool) {
    let cross = |u: [f32; 3], v: [f32; 3]| {
        [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ]
    };
    let length = |v: [f32; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let [a, b, c] = linear;
    let bc = cross(b, c);
    let det = a[0] * bc[0] + a[1] * bc[1] + a[2] * bc[2];
    if !(det.abs() > f32::EPSILON * length(a) * length(b) * length(c)) {
        return (linear, false);
    }
    let over_det = |v: [f32; 3]| v.map(|x| x / det);
    (
        [over_det(bc), over_det(cross(c, a)), over_det(cross(a, b))],
        det < 0.0,
    )
}

fn obj_normal(basis: &[[f32; 3]; 3], normal: [f32; 3]) -> [f32; 3] {
    let v: [f32; 3] = std::array::from_fn(|i| {
        basis[0][i] * normal[0] + basis[1][i] * normal[1] + basis[2][i] * normal[2]
    });
    let length = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if length.is_finite() && length > 0.0 {
        v.map(|x| x / length)
    } else {
        [0.0; 3]
    }
}

/// 把一个元素（含子树）的已生成网格导出为 OBJ 目视检查。
///
/// 顶点用 `world_trans × inst.transform` 变换到世界坐标，法线用它线性部分的逆转置（镜像实例
/// 同时翻转三角形绕向），每个交付单元一个 `{refno}.obj`（内部按 geo_hash 分 `o` 组）。**连接层即可用**（读库 +
/// 读 mesh 文件 + 写 `dir`，不碰模型/增量数据）——刻意不设 full_init 门，
/// 服务在跑时也能导出。前提是模型已生成过（`.mesh` 文件在 meshes 目录里）。
#[pyfunction]
#[pyo3(signature = (refno, dir))]
pub fn export_obj(py: Python<'_>, refno: String, dir: PathBuf) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let value = py
        .detach(|| {
            runtime().block_on(async {
                // 交付单元根（EQUI/BRAN…）自身通常没有直接 inst_relate——实例挂在
                // 具体图元上。先按 `db.inst` 同款 anc 谓词把整棵子树的实例 refno
                // 收齐，再喂给生产同源的 query_valid_insts（有效实例口径的唯一权威，
                // 只按 key 直取、不做子树展开）。
                let normalized = crate::db_api::normalize_refno(&refno);
                let refno_u64 = {
                    use std::str::FromStr;
                    aios_core::RefU64::from_str(&normalized)
                        .map(|r| ((r.get_0() as u64) << 32) | r.get_1() as u64)
                        .map_err(|error| {
                            anyhow::anyhow!(
                                "refno {refno} 解析失败（{error}）——期待 =a/b、a/b 或 a_b 形制。\
                                 打包值解析不出来时 anc 谓词永不命中，宁可报错也不静默导出空集"
                            )
                        })?
                };
                // 只走 `anc CONTAINS`（idx_inst_relate_anc 索引查询）。anc 含自身，
                // 元素自己的实例行也被同一谓词圈住——不要再 OR 一个 `in = …` 臂：
                // `in` 上没有索引（preload.rs 的实测账：in 谓词全表扫 1.57s，
                // 图跳/索引 3.1ms），OR 会把整条谓词退化回全表扫。
                let ids = crate::db_api::take_json(
                    "SELECT VALUE record::id(id) FROM inst_relate WHERE anc CONTAINS $refno_u64;"
                        .into(),
                    vec![("refno_u64", json!(refno_u64))],
                )
                .await?;
                let inst_refnos: Vec<RefnoEnum> = ids
                    .as_array()
                    .map(|rows| {
                        rows.iter()
                            .filter_map(|row| row.as_str())
                            .map(parse_refno)
                            .collect()
                    })
                    .unwrap_or_default();
                if inst_refnos.is_empty() {
                    // 空结果分两种，必须说得出是哪种（plant-ui P3 同款纪律：anc 未
                    // 回填响亮失败带自愈指引，不静默降级）。存量行 anc 未回填的库上
                    // 子树收集会漏行；gen-model 启动序列的 backfill_inst_relate_anc
                    // 幂等自愈，只连库不启服务的调试进程才看得到未回填态。探针与
                    // rs-core `inst_relate_anc_ready` 同口径（LIMIT 1，全回填库扫
                    // 不到即通过；只在空结果分支付这一次扫描成本）。
                    let unfilled = crate::db_api::take_json(
                        "SELECT VALUE record::id(id) FROM inst_relate WHERE anc = NONE LIMIT 1;"
                            .into(),
                        vec![],
                    )
                    .await?;
                    if unfilled.as_array().is_some_and(|rows| !rows.is_empty()) {
                        anyhow::bail!(
                            "库里还有 anc 未回填的 inst_relate 行，子树收集不可信——\
                             先启动一次 gen-model（启动回填幂等自愈）再导"
                        );
                    }
                    anyhow::bail!(
                        "元素 {refno} 及其子树没有任何几何实例（模型没生成过？\
                         先 model.ensure 再导）"
                    );
                }
                let insts =
                    aios_database::data_interface::staging::query_valid_insts(&inst_refnos).await?;
                if insts.is_empty() {
                    anyhow::bail!(
                        "元素 {refno} 有 {} 个实例但全部缺 aabb/world_trans（生成没收口？\
                         先 model.ensure(force=True) 再导）",
                        inst_refnos.len()
                    );
                }
                let mesh_dir = aios_database::options::meshes_dir();
                std::fs::create_dir_all(&dir)
                    .with_context(|| format!("创建输出目录 {} 失败", dir.display()))?;

                // 整棵子树合成一个 {refno}.obj，内部按「实例_geo_hash」分 `o` 组；
                // 顶点/法线用各实例自己的 world_trans × inst.transform 变换到世界坐标。
                let mut obj = String::new();
                let mut vertex_base = 1usize;
                let mut triangles = 0usize;
                let mut exported = 0usize;
                let mut total_insts = 0usize;
                let mut missing = Vec::new();
                for geom_inst in &insts {
                    for inst in &geom_inst.insts {
                        total_insts += 1;
                        let mesh_path = mesh_dir.join(format!("{}.mesh", inst.geo_hash));
                        let Ok(mesh) =
                            aios_core::shape::pdms_shape::PlantMesh::des_mesh_file(&mesh_path)
                        else {
                            missing.push(inst.geo_hash.clone());
                            continue;
                        };
                        let matrix = (geom_inst.world_trans * inst.transform).to_matrix();
                        let columns = matrix.to_cols_array_2d();
                        let (normal_basis, mirrored) = obj_normal_basis(std::array::from_fn(|i| {
                            [columns[i][0], columns[i][1], columns[i][2]]
                        }));
                        let with_normals = mesh.normals.len() == mesh.vertices.len();
                        obj.push_str(&format!(
                            "o {}_{}\n",
                            geom_inst.refno.to_string().replace('/', "_"),
                            inst.geo_hash
                        ));
                        for vertex in &mesh.vertices {
                            let p = matrix.transform_point3(*vertex);
                            obj.push_str(&format!("v {} {} {}\n", p.x, p.y, p.z));
                        }
                        if with_normals {
                            for normal in &mesh.normals {
                                let [x, y, z] = obj_normal(&normal_basis, normal.to_array());
                                obj.push_str(&format!("vn {x} {y} {z}\n"));
                            }
                        }
                        for tri in mesh.indices.chunks_exact(3) {
                            let (a, mut b, mut c) = (
                                tri[0] as usize + vertex_base,
                                tri[1] as usize + vertex_base,
                                tri[2] as usize + vertex_base,
                            );
                            if mirrored {
                                std::mem::swap(&mut b, &mut c);
                            }
                            if with_normals {
                                obj.push_str(&format!("f {a}//{a} {b}//{b} {c}//{c}\n"));
                            } else {
                                obj.push_str(&format!("f {a} {b} {c}\n"));
                            }
                            triangles += 1;
                        }
                        vertex_base += mesh.vertices.len();
                        exported += 1;
                    }
                }
                let file = dir.join(format!("{normalized}.obj"));
                std::fs::write(&file, obj)
                    .with_context(|| format!("写 {} 失败", file.display()))?;
                let files = vec![json!({
                    "refno": normalized,
                    "path": file.display().to_string(),
                    "insts": total_insts,
                    "exported_insts": exported,
                    "triangles": triangles,
                })];
                anyhow::Ok(json!({ "files": files, "missing_meshes": missing }))
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

// ── sync ────────────────────────────────────────────────────────────────────

fn model_outcome_json(
    model: &aios_database::data_interface::task_end::TaskModelOutcome,
    units_total: usize,
    units_succeeded: usize,
    units_failed: usize,
) -> Value {
    use aios_database::data_interface::task_end::RoomGenerationStamp;

    let room_generation = match &model.room_generation {
        RoomGenerationStamp::Untouched => json!({
            "state": "untouched",
            "generation": Value::Null,
        }),
        RoomGenerationStamp::Cleared => json!({
            "state": "cleared",
            "generation": Value::Null,
        }),
        RoomGenerationStamp::Aligned(generation) => json!({
            "state": "aligned",
            "generation": generation,
        }),
    };
    json!({
        "all_roots_ok": model.all_roots_ok,
        "dead_roots": model.dead_roots,
        "catalogue_sessions": model.catalogue_sessions,
        "room_generation": room_generation,
        "units_total": units_total,
        "units_succeeded": units_succeeded,
        "units_failed": units_failed,
    })
}

/// 给一个从未解析过的 dbnum 补一次全量基线（首次入库），幂等收口水位。
///
/// 与自动 watcher / 手动更新走同一入口（`initialize_project_dbnum`）：
/// 身份门 → 全量解析 → 核对 `pe` 行数 → 水位一笔收尾；`with_model=True` 时在同一个初始化里
/// 双 lane 并行直写整库模型（`ModelHalf::Generate`）并在收尾一笔同时盖 `model_sesno`，
/// 默认 `with_model=False`（`ModelHalf::Skip`）只落属性面，模型留给启动核对排 ModelOnly。
///
/// 返回 `{dbnum, planned_roots, elements, with_model, confirmed_empty, model_stamped,
/// units_total, units_succeeded, units_failed, units, model, warnings, attribute_writer, model_writer}`。
/// 其中 `model` 来自 `TaskModelOutcome`（未跑模型时为 `None`）。
/// 为向后兼容旧调用方保留 `planned_roots`，其值恒等于 `elements`（本次初始化后该 dbnum
/// 的 `pe` 行数含 WORL，并非模型生成根数；空库为 0）。注意：对已入库的 dbnum 调用会重走收口
/// （水位落到文件最新会话），谨慎使用。
#[pyfunction]
#[pyo3(signature = (dbnum, project=None, with_model=false))]
pub fn baseline(
    py: Python<'_>,
    dbnum: u32,
    project: Option<String>,
    with_model: bool,
) -> PyResult<Py<PyAny>> {
    ensure_full()?;
    let value = py
        .detach(|| {
            runtime().block_on(async {
                use aios_database::data_interface::dbnum_initialize::ModelHalf;
                use aios_database::data_interface::manual_update::UnitGenStatus;

                if with_model {
                    aios_database::data_interface::initialization_phase::require_model_generation(
                    )?;
                }
                let mgr = crate::db_api::manager().await?;
                let project = project.unwrap_or_else(|| mgr.db_option.project_name.clone());
                let model_half = if with_model {
                    ModelHalf::Generate
                } else {
                    ModelHalf::Skip
                };
                let outcome = mgr
                    .initialize_project_dbnum(&project, dbnum, model_half)
                    .await?;
                let units_total = outcome.units.len();
                let units_failed = outcome
                    .units
                    .iter()
                    .filter(|unit| unit.status == UnitGenStatus::Failed)
                    .count();
                let units_succeeded = outcome
                    .units
                    .iter()
                    .filter(|unit| unit.status == UnitGenStatus::Generated)
                    .count();
                let model_summary = outcome.model.as_ref().map(|model| {
                    model_outcome_json(model, units_total, units_succeeded, units_failed)
                });
                anyhow::Ok(json!({
                    "dbnum": dbnum,
                    // 保留旧键名兼容既有脚本；真实口径为该 dbnum 的 pe 行数（与 elements 同值）。
                    "planned_roots": outcome.elements,
                    "elements": outcome.elements,
                    "with_model": with_model,
                    "confirmed_empty": outcome.confirmed_empty,
                    "model_stamped": outcome.model_stamped,
                    "units_total": units_total,
                    "units_succeeded": units_succeeded,
                    "units_failed": units_failed,
                    "units": outcome.units,
                    "model": model_summary,
                    "warnings": outcome.warnings,
                    "attribute_writer": {
                        "transactions": outcome.attribute_writer.transactions,
                        "bytes": outcome.attribute_writer.bytes,
                        "errors": outcome.attribute_writer.errors,
                        "conflict_retries": outcome.attribute_writer.conflict_retries,
                        "timeouts": outcome.attribute_writer.timeouts,
                        "elapsed_ms": outcome.attribute_writer.elapsed_ms,
                    },
                    "model_writer": {
                        "transactions": outcome.model_writer.transactions,
                        "bytes": outcome.model_writer.bytes,
                        "errors": outcome.model_writer.errors,
                        "conflict_retries": outcome.model_writer.conflict_retries,
                        "timeouts": outcome.model_writer.timeouts,
                        "elapsed_ms": outcome.model_writer.elapsed_ms,
                    },
                }))
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

// `sync.realign`（单库回退对齐）随 ADR-021 移除：回退由服务/绑定的手动入队路径
// 自动排成重建批次，worker 冻结点复核后整库清空重建（`wipe_dbnum_for_reinit`），
// 绑定侧的闭环入口是现成的 `incr.execute_manual`。

// ── room ────────────────────────────────────────────────────────────────────

// `room.drain` / `room.enqueue`（逐目标的房间重算待办行）随第二条异步账退役
// （ADR-072 D4 / D5）；`room.build_all`（`build_room_relations` 全量重建）随房间独立
// 流程整体删除（ADR-073 D1，S1）：房间归属随生成根在任务内算、随模型块同事务落边，
// 绑定侧不再有任何写房间的入口。留下的只有库层 surql 函数的只读直通
// （`fn::room_code` / `fn::get_room_nodes` / `fn::get_room_names`，d-831 库层资源保留）。

/// 元素的房间编码（`fn::room_code` 直通，连接层只读；无归属返回 None）。
#[pyfunction]
pub fn code(py: Python<'_>, refno: String) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let refno = crate::db_api::normalize_refno(&refno);
    let value = py
        .detach(|| {
            runtime().block_on(crate::db_api::take_json(
                "RETURN fn::room_code(type::thing('pe', $refno));".into(),
                vec![("refno", json!(refno))],
            ))
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 元素（BRAN 等）穿过的房间 PANE refno 列表（`fn::get_room_nodes` 直通）。
#[pyfunction]
pub fn nodes(py: Python<'_>, refno: String) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let refno = crate::db_api::normalize_refno(&refno);
    let value = py
        .detach(|| {
            runtime().block_on(crate::db_api::take_json(
                "RETURN fn::get_room_nodes(type::thing('pe', $refno));".into(),
                vec![("refno", json!(refno))],
            ))
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 元素穿过的房间号列表（`fn::get_room_names` 直通）。
#[pyfunction]
pub fn names(py: Python<'_>, refno: String) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let refno = crate::db_api::normalize_refno(&refno);
    let value = py
        .detach(|| {
            runtime().block_on(crate::db_api::take_json(
                "RETURN fn::get_room_names(type::thing('pe', $refno));".into(),
                vec![("refno", json!(refno))],
            ))
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

// ── spatial ─────────────────────────────────────────────────────────────────

// `spatial.status`（空间收敛积压 `{pending, retries, stalled}`）随空间副作用队列退役
// （ADR-072 D5）：空间树随任务的模型落库就地收敛，没有积压可报；树的健康看 `tree_status`。

/// 空间树状态（连接层只读）：原样透出 /health `spatial_tree` 那份渲染。
///
/// 键面以渲染半边（`aabb_tree::render_spatial_tree_status`）为唯一权威，形状钉
/// 也在那边——这里不复述全集，免得两处各说一套（G-02 契约迁移期间它正从九键
/// 走向十五键，复述必然过期）。稳定核：`entries`（当前内存树条目数）、
/// `file_epoch` / `db_epoch`、`drift`、`startup_verdict`。
///
/// 指纹现读现比（不是启动快照）：没有任务在飞而 `drift=true`，说明树相对库在
/// 静默漂移。
#[pyfunction]
pub fn tree_status(py: Python<'_>) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let value = py
        .detach(|| runtime().block_on(aios_database::fast_model::aabb_tree::spatial_tree_status()));
    pythonized(py, &value)
}

/// 导出内存空间树全部条目（连接层只读）：
/// `[{refno, noun, mins: [x,y,z], maxs: [x,y,z]}, ...]`，refno 为 `a_b` 形态。
///
/// `tree_status` 只给计数；「树 == 已提交指针」这条口径不变量此前在 Python 侧
/// 只能比条数，值级校验（逐条对 `inst_relate.aabb.d`）要靠这里。条目量级 ==
/// 库内可用指针数，一次性返回；筛选归调用方。**不做状态门**：诊断通道要在
/// 降级/重建中也能看到树的真实内容。
#[pyfunction]
pub fn tree_dump(py: Python<'_>) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let value = py.detach(|| {
        runtime().block_on(async {
            let tree = aios_core::room::room::GLOBAL_AABB_TREE.read().await;
            serde_json::Value::Array(
                tree.iter()
                    .map(|entry| {
                        json!({
                            "refno": format!("{}_{}", entry.refno.get_0(), entry.refno.get_1()),
                            "noun": entry.noun,
                            "mins": [entry.aabb.mins.x, entry.aabb.mins.y, entry.aabb.mins.z],
                            "maxs": [entry.aabb.maxs.x, entry.aabb.maxs.y, entry.aabb.maxs.z],
                        })
                    })
                    .collect(),
            )
        })
    });
    pythonized(py, &value)
}

// `spatial.reconcile`（消化空间意图行）随空间副作用队列退役（ADR-072 D5）：空间树随
// `persist_roots_batched` 就地收敛、快照置脏后空闲落盘；零售组合收工只需 `spatial.persist`。

/// 把内存空间树落盘。`force=False` 只在脏时写（返回是否真的写了）；
/// `force=True` 无条件写回并清脏标记。
///
/// `force=True` 只在 Ready/ReadyEmpty 放行（一致性闭环方案 §7）：重放/重建/降级
/// 中的树无条件覆盖快照，会把中间态或不可信内容写过好文件。脏位路径自带发布门，
/// 不额外拦。
#[pyfunction]
#[pyo3(signature = (force=false))]
pub fn persist(py: Python<'_>, force: bool) -> PyResult<bool> {
    ensure_full()?;
    py.detach(|| {
        runtime().block_on(async {
            if force {
                aios_database::fast_model::spatial_state::ensure_spatial_ready()?;
                aios_database::fast_model::aabb_tree::persist_aabb_tree().await?;
                anyhow::Ok(true)
            } else {
                aios_database::fast_model::aabb_tree::persist_aabb_tree_if_dirty().await
            }
        })
    })
    .map_err(anyhow_to_py)
}

/// 从库内包围盒指针全量重建空间树并立即落盘（树损坏/陈旧时的兜底）。
#[pyfunction]
pub fn rebuild(py: Python<'_>) -> PyResult<()> {
    ensure_full()?;
    py.detach(|| {
        runtime().block_on(aios_database::fast_model::aabb_tree::rebuild_tree_from_pointers())
    })
    .map_err(anyhow_to_py)
}

// ── 注册 ────────────────────────────────────────────────────────────────────

pub fn register(py: Python<'_>, m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(full_init, m)?)?;

    let incr = PyModule::new(py, "incr")?;
    incr.add_function(wrap_pyfunction!(apply_file, &incr)?)?;
    incr.add_function(wrap_pyfunction!(execute_manual, &incr)?)?;
    incr.add_function(wrap_pyfunction!(resolve_window, &incr)?)?;
    incr.add_function(wrap_pyfunction!(queue_pause, &incr)?)?;
    incr.add_function(wrap_pyfunction!(queue_resume, &incr)?)?;
    incr.add_function(wrap_pyfunction!(queue_status, &incr)?)?;
    incr.add_function(wrap_pyfunction!(release_source_handles, &incr)?)?;
    m.add_submodule(&incr)?;

    let model = PyModule::new(py, "model")?;
    model.add_function(wrap_pyfunction!(ensure, &model)?)?;
    model.add_function(wrap_pyfunction!(generate, &model)?)?;
    model.add_function(wrap_pyfunction!(ensure_dbnum, &model)?)?;
    model.add_function(wrap_pyfunction!(dbnum_roots, &model)?)?;
    model.add_function(wrap_pyfunction!(backfill_lod1, &model)?)?;
    model.add_function(wrap_pyfunction!(wait_durable, &model)?)?;
    model.add_function(wrap_pyfunction!(node_status, &model)?)?;
    model.add_function(wrap_pyfunction!(records, &model)?)?;
    model.add_function(wrap_pyfunction!(gen_history, &model)?)?;
    model.add_function(wrap_pyfunction!(query_history, &model)?)?;
    model.add_function(wrap_pyfunction!(drop_history, &model)?)?;
    model.add_function(wrap_pyfunction!(update_aabbs, &model)?)?;
    model.add_function(wrap_pyfunction!(delete_subtree, &model)?)?;
    model.add_function(wrap_pyfunction!(delete_dbnum, &model)?)?;
    model.add_function(wrap_pyfunction!(export_obj, &model)?)?;
    model.add_function(wrap_pyfunction!(export_glb, &model)?)?;
    m.add_submodule(&model)?;

    let room = PyModule::new(py, "room")?;
    room.add_function(wrap_pyfunction!(code, &room)?)?;
    room.add_function(wrap_pyfunction!(nodes, &room)?)?;
    room.add_function(wrap_pyfunction!(names, &room)?)?;
    m.add_submodule(&room)?;

    let spatial = PyModule::new(py, "spatial")?;
    spatial.add_function(wrap_pyfunction!(tree_status, &spatial)?)?;
    spatial.add_function(wrap_pyfunction!(tree_dump, &spatial)?)?;
    spatial.add_function(wrap_pyfunction!(persist, &spatial)?)?;
    spatial.add_function(wrap_pyfunction!(rebuild, &spatial)?)?;
    m.add_submodule(&spatial)?;

    let sync = PyModule::new(py, "sync")?;
    sync.add_function(wrap_pyfunction!(baseline, &sync)?)?;
    m.add_submodule(&sync)?;

    let modules = py.import("sys")?.getattr("modules")?;
    modules.set_item("aios_db.incr", &incr)?;
    modules.set_item("aios_db.model", &model)?;
    modules.set_item("aios_db.room", &room)?;
    modules.set_item("aios_db.spatial", &spatial)?;
    modules.set_item("aios_db.sync", &sync)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        AggRootOutcome, MAX_MODEL_RECORDS_ROOTS, aggregate_root_outcomes, all_scopes_failed,
        classify_scope_root_outcomes, clean_refno_text, conflict_reason, failed_scope_json,
        insert_mesh_purge_fields, model_outcome_json, model_retry_requeue_notice,
        normalize_endpoint, obj_normal, obj_normal_basis, page_records_across_roots,
        parse_refno_enum, root_failure_is_retryable, rows_drained_beyond_rebuild,
    };
    use aios_database::data_interface::batch_scheduler::QueueRow;
    use aios_database::data_interface::direct_store::DirectStoreError;
    use aios_database::data_interface::initialization_phase::{
        InitializationCoordinator, InitializationNotReady,
    };
    use aios_database::data_interface::on_demand_model::{
        ModelGenerationInProgress, ModelStaleAfterGeneration, ScopeRootFailure,
    };
    use aios_database::fast_model::model_memory_store::OverlayRejected;
    use serde_json::json;

    const OURS: (&str, &str, &str) = ("AvevaMarineSample", "1516", "127.0.0.1:8071");

    fn py_function_body<'a>(source: &'a str, signature: &str) -> &'a str {
        let tail = source
            .split_once(signature)
            .unwrap_or_else(|| panic!("missing Python entry point: {signature}"))
            .1;
        tail.split_once("\n///").map_or(tail, |(body, _)| body)
    }

    #[test]
    fn python_model_writes_observe_initialization_gates() {
        let source = include_str!("exec_api.rs");
        for name in ["update_aabbs", "delete_subtree", "delete_dbnum"] {
            let body = py_function_body(source, &format!("pub fn {name}("));
            assert!(
                body.contains("require_model_generation()?"),
                "{name} bypasses the shared model gate: {body}"
            );
        }

        let delete_subtree_body = py_function_body(source, "pub fn delete_subtree(");
        for required in [
            "clear_model_scope(",
            "discard_covered_by(",
            "ClearGeometry::Purge",
            "ClearGeometry::Keep",
            "route_for(",
        ] {
            assert!(
                delete_subtree_body.contains(required),
                "delete_subtree 必须对齐服务端清理链路（缺 {required}）: {delete_subtree_body}"
            );
        }
        for forbidden in ["direct_tree().await.ok()", ".unwrap_or_default()"] {
            assert!(
                !delete_subtree_body.contains(forbidden),
                "delete_subtree 取树 / 解根失败必须上抛（与 HTTP 同口径），不得静默回退（{forbidden}）"
            );
        }
        assert!(
            delete_subtree_body.contains("anyhow::ensure!(!refnos.is_empty()"),
            "delete_subtree 与 generate 一致：空列表报错"
        );
        let first_clear = delete_subtree_body
            .find("clear_model_scope(")
            .expect("clear exists");
        for precheck in [
            "generation_roots_in_subtree(",
            "is_group_noun(",
            "route_for(",
            "reject_concurrent_dbnum_task(dbnum)?",
        ] {
            let at = delete_subtree_body
                .find(precheck)
                .unwrap_or_else(|| panic!("delete_subtree 缺删除前核对 {precheck}"));
            assert!(
                at < first_clear,
                "delete_subtree 必须先核对完全部 refno 再删（{precheck} 在 clear 之后）"
            );
        }
        assert!(
            delete_subtree_body.contains("此前已删除的 refno"),
            "删除段中途失败要列出已删除的 refno"
        );

        let delete_dbnum_body = py_function_body(source, "pub fn delete_dbnum(");
        for required in [
            "wipe_dbnum_model_face(",
            "watch_scope::admits(",
            "ClearGeometry::Purge",
            "ClearGeometry::Keep",
        ] {
            assert!(
                delete_dbnum_body.contains(required),
                "delete_dbnum 必须对齐服务端整库清理链路（缺 {required}）: {delete_dbnum_body}"
            );
        }
        assert!(
            delete_dbnum_body.contains("error.context(\"model_face_generation_busy\")"),
            "delete_dbnum 的生成占用冲突要带可识别前缀: {delete_dbnum_body}"
        );
        // 房间侧曾有 build_all / drain 两个走 `require_postprocess()` 门的写入口：
        // drain 随第二条异步账退役（ADR-072 D5），build_all 随房间独立流程删除
        // （ADR-073 D1）——绑定里不再有房间写入口，这道门在这里没有可钉的对象。

        let full_init_body = py_function_body(source, "pub fn full_init(");
        assert!(
            full_init_body.contains("attach_room_resident_prepared().await"),
            "full_init 必须初始化常驻房间参照模型: {full_init_body}"
        );
        assert!(
            full_init_body.contains("restore_persisted_pause()"),
            "full_init 必须同步持久化队列暂停标志: {full_init_body}"
        );
        let manager_at = full_init_body
            .find("crate::db_api::manager().await?")
            .expect("full_init 初始化 manager");
        let rooms_at = full_init_body
            .find("attach_room_resident_prepared().await")
            .expect("full_init 预建房间");
        assert!(
            manager_at < rooms_at,
            "full_init 与 run_cli 同序：manager 在常驻房间模型之前"
        );
        let load_at = full_init_body
            .find("load_all_on(&aios_core::SUL_DB)")
            .expect("full_init 必须把库里的范围重生成留痕装进登记表");
        assert!(
            load_at
                < full_init_body
                    .find("install_loaded(rows)")
                    .expect("装进登记表"),
            "{full_init_body}"
        );
        assert!(
            !full_init_body.contains("resume_pending("),
            "full_init 只装载留痕、不续跑"
        );

        let manual_body = py_function_body(source, "pub fn execute_manual(");
        assert!(
            manual_body.contains("restore_persisted_pause().await?"),
            "execute_manual 判断暂停前必须同步持久化队列暂停标志: {manual_body}"
        );

        let ensure_dbnum_body = py_function_body(source, "pub fn ensure_dbnum(");
        assert!(
            ensure_dbnum_body.contains("restore_persisted_pause().await?"),
            "ensure_dbnum 判断暂停前必须同步持久化队列暂停标志: {ensure_dbnum_body}"
        );
        assert!(
            ensure_dbnum_body.contains("data_incremental()"),
            "ensure_dbnum 必须守卫 data_incremental=false 导致无法消费队列的场景: {ensure_dbnum_body}"
        );

        let export_obj_body = py_function_body(source, "pub fn export_obj(");
        assert!(
            export_obj_body.contains("aios_database::options::meshes_dir()"),
            "export_obj 必须走 options::meshes_dir(): {export_obj_body}"
        );

        assert_eq!(MAX_MODEL_RECORDS_ROOTS, 64);

        let queue = py_function_body(source, "pub fn queue_status(");
        for field in ["epoch_id", "blocked_by_phase", "shadowed"] {
            assert!(
                queue.contains(field),
                "queue_status misses {field}: {queue}"
            );
        }
    }

    #[test]
    fn release_source_handles_drops_cached_source_files_at_connect_layer() {
        let source = include_str!("exec_api.rs");
        let body = py_function_body(source, "pub fn release_source_handles(");
        assert!(
            body.contains("ensure_connected()?"),
            "release_source_handles 必须在连接层守门: {body}"
        );
        assert!(
            !body.contains("ensure_full()"),
            "release_source_handles 不得要求 full_init: {body}"
        );
        let tree = body
            .find("direct_tree::invalidate_all().await")
            .expect("tree");
        let attr = body
            .find("element_attributes::invalidate_all().await")
            .expect("attr");
        let read_view = body
            .find("mdb_read_store::invalidate_all()")
            .expect("read_view");
        let model_input = body
            .find("forget_all_cached_db_handles()")
            .expect("model_input");
        assert!(
            tree < attr && attr < read_view && read_view < model_input,
            "释放顺序必须与 increment_manager 失联释放一致: {body}"
        );
    }

    #[test]
    fn execute_manual_follows_the_http_execute_path() {
        let source = include_str!("exec_api.rs");
        let body = py_function_body(source, "pub fn execute_manual(");
        let read_through = body.find("is_read_through()").expect("读透分支");
        let enqueue = body.find(".enqueue_manual_update(").expect("扫描入队");
        assert!(
            read_through < enqueue,
            "读透形态必须在扫描入队之前分流，不制造数据批次、不推 applied_sesno: {body}"
        );
        let catalogue = body
            .find("reconcile_catalogue_versions_now(")
            .expect("目录版本核对");
        let generator = body
            .find("reconcile_generator_now(")
            .expect("生成器身份核对");
        let drain = body.rfind("drain_queue_until_empty(mgr)").expect("排空");
        assert!(
            enqueue < catalogue && catalogue < generator && generator < drain,
            "两项核对排在入队之后、排空之前，它们排出的模型重算随同一次排空做完: {body}"
        );
        assert_eq!(
            body.matches("arm_auto_work()").count(),
            2,
            "摄入与读透两条路都要上弦（同 /update/execute）: {body}"
        );
        assert!(
            body.contains("model_retry_requeue_notice(&receipt.model_retry_released)"),
            "放行重试的库绑定不重排模型补算，回执必须点名: {body}"
        );
    }

    #[test]
    fn model_retry_requeue_notice_names_released_dbnums() {
        use aios_database::data_interface::batch_scheduler::ModelRetryReleased;
        assert_eq!(model_retry_requeue_notice(&[]), None);
        let notice = model_retry_requeue_notice(&[
            ModelRetryReleased {
                dbnum: 7997,
                ..Default::default()
            },
            ModelRetryReleased {
                dbnum: 1112,
                ..Default::default()
            },
        ])
        .expect("有放行的库就要点名");
        assert!(notice.contains("7997, 1112"), "{notice}");
        assert!(notice.contains("/api/v1/update/execute"), "{notice}");
    }

    #[test]
    fn queue_status_reports_structured_blockers_like_http_queue() {
        let source = include_str!("exec_api.rs");
        let body = py_function_body(source, "pub fn queue_status(");
        assert!(
            body.contains("\"blockers\": initialization.blocked_by"),
            "queue_status 要与 GET /api/v1/queue 一样带结构化阻断: {body}"
        );
    }

    #[test]
    fn generate_aggregation_deduplicates_overlapping_roots_and_failures() {
        let failure = |root: &str, msg: &str, retryable: bool| ScopeRootFailure {
            generation_root: root.to_string(),
            error: msg.to_string(),
            retryable,
        };

        // 1. 互斥/重叠范围：SITE=[R1, R2] (R1 cached, R2 generated), ZONE=[R2] (cached)
        let site_roots = vec!["24381/1".to_string(), "24381/2".to_string()];
        let site_outcomes = vec![
            ("24381/1".to_string(), AggRootOutcome::Cached),
            ("24381/2".to_string(), AggRootOutcome::Generated),
        ];
        let zone_roots = vec!["24381/2".to_string()];
        let zone_outcomes = vec![("24381/2".to_string(), AggRootOutcome::Cached)];
        let (roots, cached, generated, failed, has_overlap) = aggregate_root_outcomes(&[
            (&site_roots, &site_outcomes),
            (&zone_roots, &zone_outcomes),
        ]);
        assert!(has_overlap);
        assert_eq!(roots, vec!["24381/1", "24381/2"]);
        assert_eq!((cached, generated, failed.len()), (1, 1, 0));

        // 2. 重叠失败根去重 + 后次重试成功覆盖前次失败
        let g1_roots = vec!["24381/1".to_string(), "24381/2".to_string()];
        let g1_outcomes = vec![
            ("24381/1".to_string(), AggRootOutcome::Generated),
            (
                "24381/2".to_string(),
                AggRootOutcome::Failed(failure("24381/2", "fail-1", true)),
            ),
        ];
        let g2_roots = vec!["24381/2".to_string(), "24381/3".to_string()];
        let g2_outcomes = vec![
            (
                "24381/2".to_string(),
                AggRootOutcome::Failed(failure("24381/2", "fail-1", true)),
            ),
            (
                "24381/3".to_string(),
                AggRootOutcome::Failed(failure("24381/3", "fail-2", false)),
            ),
        ];
        let (roots, cached, generated, failed, has_overlap) =
            aggregate_root_outcomes(&[(&g1_roots, &g1_outcomes), (&g2_roots, &g2_outcomes)]);
        assert!(has_overlap);
        assert_eq!(roots, vec!["24381/1", "24381/2", "24381/3"]);
        assert_eq!((cached, generated, failed.len()), (0, 1, 2));
        assert_eq!(failed[0].generation_root, "24381/2");
        assert_eq!(failed[1].generation_root, "24381/3");

        // 3. classify_scope_root_outcomes 仅当 failed 为空且混合时通过回执差异精确区分
        let classified = classify_scope_root_outcomes(
            &site_roots,
            &[],
            1,
            &Default::default(),
            &Default::default(),
            false,
        );
        assert_eq!(classified.len(), 2);
        assert!(matches!(classified[0].1, AggRootOutcome::Generated));
        assert!(matches!(classified[1].1, AggRootOutcome::Cached));
    }

    #[test]
    fn root_failure_retryable_matches_domain_classes() {
        let retryables = [
            anyhow::Error::new(ModelGenerationInProgress {
                root_refno: "24381/1".into(),
            }),
            anyhow::Error::new(ModelStaleAfterGeneration {
                root_refno: "24381/1".into(),
                reason: "stale",
            }),
            anyhow::Error::new(InitializationNotReady {
                snapshot: InitializationCoordinator::global().snapshot(),
            }),
            anyhow::Error::new(OverlayRejected),
            anyhow::Error::new(DirectStoreError::Session {
                dbnum: 7004,
                detail: "locked".into(),
            }),
            anyhow::anyhow!("RESIDENT_MODEL_UPDATING: loading"),
            anyhow::anyhow!("open \\\\share\\ams8000_0001: source changed"),
        ];
        for err in &retryables {
            assert!(
                root_failure_is_retryable(err),
                "should be retryable: {err:#}"
            );
        }
        assert!(!root_failure_is_retryable(&anyhow::anyhow!("几何坏了")));
    }

    fn item_body(body: &str) -> &str {
        body.split_once("\n}").map_or(body, |(head, _)| head)
    }

    #[test]
    fn ensure_is_a_single_scope_generate() {
        let source = include_str!("exec_api.rs");
        let ensure = item_body(py_function_body(source, "pub fn ensure("));
        assert!(ensure.contains("execute_single_scope("), "{ensure}");
        assert!(
            !ensure.contains("ensure_model_generated"),
            "model.ensure 不能回到 Surreal 属主链解根：那条链可能选出更粗的根，并绕过 model_read_route 与房间参照门"
        );
    }

    #[test]
    fn generate_keeps_finished_scopes_when_one_fails() {
        let source = include_str!("exec_api.rs");
        let generate = item_body(py_function_body(source, "pub fn generate("));
        assert!(!generate.contains("&settled_roots).await?"), "{generate}");
        for required in [
            "all_scopes_failed(",
            "\"failed_scopes\"",
            "\"failed_scope_count\"",
        ] {
            assert!(generate.contains(required), "generate 缺 {required}");
        }
    }

    #[test]
    fn single_failed_scope_surfaces_its_own_error() {
        let error = all_scopes_failed(vec![(
            "24381_1".into(),
            anyhow::Error::new(ModelGenerationInProgress {
                root_refno: "24381/1".into(),
            }),
        )]);
        assert!(error.downcast_ref::<ModelGenerationInProgress>().is_some());
        assert_eq!(
            error.chain().count(),
            1,
            "单个 refno 失败不应再包一层上下文: {error:#}"
        );
    }

    #[test]
    fn all_failed_scopes_are_named() {
        let error = all_scopes_failed(vec![
            ("24381_1".into(), anyhow::anyhow!("几何坏了")),
            (
                "pe:24381_2".into(),
                anyhow::Error::new(ModelGenerationInProgress {
                    root_refno: "24381/2".into(),
                }),
            ),
        ]);
        let text = format!("{error:#}");
        assert!(text.contains("2 个 refno 全部失败"), "{text}");
        assert!(
            text.contains("24381/1") && text.contains("几何坏了"),
            "{text}"
        );
        assert!(text.contains("24381/2"), "{text}");
    }

    #[test]
    fn failed_scope_entries_carry_retryability() {
        let busy = failed_scope_json(
            "pe:24381_2",
            &anyhow::Error::new(ModelGenerationInProgress {
                root_refno: "24381/2".into(),
            }),
        );
        assert_eq!(busy["requested_refno"], "24381/2");
        assert_eq!(busy["retryable"], true);
        let broken = failed_scope_json("not-a-refno", &anyhow::anyhow!("几何坏了"));
        assert_eq!(broken["requested_refno"], "not-a-refno");
        assert_eq!(broken["retryable"], false);
        assert_eq!(broken["error"], "几何坏了");
    }

    #[test]
    fn database_rebuild_wait_refuses_rows_the_drain_would_also_run() {
        let row = |dbnum: u32, state: &'static str| QueueRow {
            task_id: format!("task-{dbnum}-{state}"),
            dbnum,
            db_type: "DESI".into(),
            phase: "design",
            epoch_id: 1,
            blocked_by_phase: None,
            intent: "apply_window",
            reinit_trigger: None,
            model_start_sesno: None,
            state,
            start_sesno: 1,
            end_sesno: 2,
        };
        let quiet = rows_drained_beyond_rebuild(&[row(7997, "queued"), row(8000, "held")], 7997);
        assert!(quiet.is_empty(), "{quiet:?}");
        let blockers = rows_drained_beyond_rebuild(
            &[row(7997, "running"), row(8000, "queued"), row(8001, "held")],
            7997,
        );
        assert_eq!(blockers.len(), 2, "{blockers:?}");
        assert!(blockers[0].contains("dbnum=7997") && blockers[0].contains("state=running"));
        assert!(blockers[1].contains("dbnum=8000") && blockers[1].contains("state=queued"));

        let source = include_str!("exec_api.rs");
        let body = py_function_body(source, "pub fn ensure_dbnum(");
        let guard = body
            .find("rows_drained_beyond_rebuild(")
            .expect("ensure_dbnum 缺队列检查");
        let start = body
            .find("model_rebuild::start(")
            .expect("ensure_dbnum 缺 model_rebuild::start");
        assert!(guard < start, "队列检查必须在入队之前");
    }

    #[test]
    fn obj_normals_follow_the_inverse_transpose_and_mirrors_flip_winding() {
        let close = |actual: [f32; 3], expected: [f32; 3]| {
            actual
                .iter()
                .zip(expected)
                .all(|(a, e)| (a - e).abs() < 1e-5)
        };
        let s = 5f32.sqrt();
        // x 方向拉长 2 倍：平面 x + y = 0 的法线 (1,1,0) 变成 (1,2,0)/√5，直接乘矩阵会得到 (2,1,0)/√5。
        let (stretched, mirrored) =
            obj_normal_basis([[2.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        assert!(!mirrored);
        let normal = obj_normal(&stretched, [1.0, 1.0, 0.0]);
        assert!(close(normal, [1.0 / s, 2.0 / s, 0.0]), "{normal:?}");

        let (rotated, mirrored) =
            obj_normal_basis([[0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]]);
        assert!(!mirrored);
        let normal = obj_normal(&rotated, [1.0, 0.0, 0.0]);
        assert!(close(normal, [0.0, 1.0, 0.0]), "{normal:?}");

        let (mirror, mirrored) =
            obj_normal_basis([[-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        assert!(mirrored);
        let normal = obj_normal(&mirror, [1.0, 0.0, 0.0]);
        assert!(close(normal, [-1.0, 0.0, 0.0]), "{normal:?}");

        // 整体很小的缩放不能被当成奇异矩阵。
        let (tiny, _) = obj_normal_basis([[1e-3, 0.0, 0.0], [0.0, 2e-3, 0.0], [0.0, 0.0, 1e-3]]);
        let normal = obj_normal(&tiny, [1.0, 1.0, 0.0]);
        assert!(close(normal, [2.0 / s, 1.0 / s, 0.0]), "{normal:?}");

        let (flat, mirrored) = obj_normal_basis([[0.0; 3], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        assert!(!mirrored);
        assert_eq!(obj_normal(&flat, [1.0, 0.0, 0.0]), [0.0; 3]);
        assert!(close(obj_normal(&flat, [0.0, 1.0, 0.0]), [0.0, 1.0, 0.0]));

        let source = include_str!("exec_api.rs");
        let body = py_function_body(source, "pub fn export_obj(");
        assert!(
            body.contains("obj_normal(&normal_basis"),
            "export_obj 的法线要走逆转置"
        );
        assert!(
            body.contains("std::mem::swap(&mut b, &mut c)"),
            "镜像实例要翻绕向"
        );
    }

    #[test]
    fn refno_normalization_and_record_paging_helpers_work() {
        assert_eq!(clean_refno_text(" =24381/100677 "), "24381/100677");
        assert_eq!(clean_refno_text("pe:24381_100677"), "24381_100677");
        let parsed = parse_refno_enum("pe:24381_100677").unwrap();
        assert_eq!(parsed.to_pdms_str(), "24381/100677");
        assert!(parse_refno_enum("not-a-refno").is_err());

        let (items, total, next_cursor, per_root) = page_records_across_roots(
            vec![
                ("24381/1".to_string(), vec![1, 2]),
                ("24381/2".to_string(), vec![3, 4, 5]),
            ],
            1,
            2,
        );
        assert_eq!(items, vec![2, 3]);
        assert_eq!(total, 5);
        assert_eq!(next_cursor, Some(3));
        assert_eq!(
            per_root,
            vec![("24381/1".to_string(), 2), ("24381/2".to_string(), 3)]
        );
    }

    #[test]
    fn mesh_purge_and_task_model_outcome_json_contracts() {
        use aios_database::data_interface::mesh_purge::MeshPurgeReport;
        use aios_database::data_interface::task_end::{RoomGenerationStamp, TaskModelOutcome};
        use std::collections::BTreeMap;

        let report = MeshPurgeReport {
            removed: 3,
            absent: 1,
            failed: vec![("bad_key".to_string(), "permission denied".to_string())],
            inst_geo_removed: 2,
            shared_unit_skipped: 1,
            in_use_kept: 4,
            lod1_removed: 2,
        };
        let mut obj = serde_json::Map::new();
        insert_mesh_purge_fields(&mut obj, &report);
        assert_eq!(obj["mesh_files_removed"], json!(3));
        assert_eq!(obj["mesh_files_absent"], json!(1));
        assert_eq!(obj["mesh_files_failed"], json!(1));
        assert_eq!(
            obj["mesh_files_failed_detail"],
            json!([{ "mesh_id": "bad_key", "reason": "permission denied" }])
        );
        assert_eq!(obj["inst_geo_removed"], json!(2));
        assert_eq!(obj["shared_unit_skipped"], json!(1));
        assert_eq!(obj["in_use_kept"], json!(4));
        assert_eq!(obj["lod1_removed"], json!(2));

        let outcome = TaskModelOutcome {
            all_roots_ok: true,
            dead_roots: 0,
            catalogue_sessions: Some(BTreeMap::from([(7000, 12)])),
            room_generation: RoomGenerationStamp::Aligned("gen-v1".to_string()),
        };
        let summary = model_outcome_json(&outcome, 10, 10, 0);
        assert_eq!(summary["all_roots_ok"], json!(true));
        assert_eq!(summary["dead_roots"], json!(0));
        assert_eq!(summary["catalogue_sessions"], json!({"7000": 12}));
        assert_eq!(
            summary["room_generation"],
            json!({"state": "aligned", "generation": "gen-v1"})
        );
        assert_eq!(summary["units_total"], json!(10));
        assert_eq!(summary["units_succeeded"], json!(10));
        assert_eq!(summary["units_failed"], json!(0));
    }

    fn reason(health: serde_json::Value) -> Option<String> {
        conflict_reason(OURS.0, OURS.1, OURS.2, &health)
    }

    #[test]
    fn endpoint_normalization_folds_localhost_and_case() {
        assert_eq!(normalize_endpoint("localhost:8009"), "127.0.0.1:8009");
        assert_eq!(normalize_endpoint("LOCALHOST:8009"), "127.0.0.1:8009");
        assert_eq!(normalize_endpoint(" 127.0.0.1:8009 "), "127.0.0.1:8009");
        // 非回环主机名原样保留（只归一习惯差异，不做地址簿枚举）。
        assert_eq!(
            normalize_endpoint("192.168.31.58:8009"),
            "192.168.31.58:8009"
        );
    }

    #[test]
    fn different_project_is_unrelated() {
        assert_eq!(reason(json!({ "project": "ZDJ" })), None);
    }

    #[test]
    fn old_server_without_endpoint_is_conservatively_flagged() {
        // 0.1.18 及更早的 /health 不报 sul_db.endpoint：分不清就按最坏情况拦。
        let flagged = reason(json!({ "project": "AvevaMarineSample", "namespace": "1516" }));
        assert!(flagged.is_some());
        assert!(flagged.unwrap().contains("未报 SurrealDB 端点"));
    }

    #[test]
    fn same_project_on_a_different_database_is_cleared() {
        // 正是房间增量沙箱的形态：工程重名，但库是自己的一次性实例。
        assert_eq!(
            reason(json!({
                "project": "AvevaMarineSample",
                "namespace": "1516",
                "sul_db": { "endpoint": "localhost:8009" },
            })),
            None
        );
    }

    #[test]
    fn same_project_same_database_is_flagged_with_reason() {
        let flagged = reason(json!({
            "project": "AvevaMarineSample",
            "namespace": "1516",
            "sul_db": { "endpoint": "localhost:8071" },
        }));
        assert!(flagged.is_some());
        assert!(flagged.unwrap().contains("同库"));
    }

    #[test]
    fn different_namespace_on_same_database_is_cleared() {
        assert_eq!(
            reason(json!({
                "project": "AvevaMarineSample",
                "namespace": "9999",
                "sul_db": { "endpoint": "127.0.0.1:8071" },
            })),
            None
        );
    }

    #[test]
    fn numeric_namespace_serialization_still_matches() {
        // identity.namespace 历史上有过数字形态；按字符串比不受序列化形态牵连。
        let flagged = reason(json!({
            "project": "AvevaMarineSample",
            "namespace": 1516,
            "sul_db": { "endpoint": "127.0.0.1:8071" },
        }));
        assert!(flagged.is_some());
    }

    #[test]
    fn missing_namespace_is_conservatively_flagged() {
        // 端点已对上、namespace 读不到：按相同处理（保守），不放行。
        let flagged = reason(json!({
            "project": "AvevaMarineSample",
            "sul_db": { "endpoint": "localhost:8071" },
        }));
        assert!(flagged.is_some());
    }
}
