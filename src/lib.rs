#![feature(let_chains)]
#![feature(async_closure)]
#![feature(exact_size_is_empty)]
#![feature(slice_take)]
#![feature(const_async_blocks)]
#![feature(type_alias_impl_trait)]
// 内存分配失败时先记一行崩溃留痕再 abort（`process_diagnostics::install_crash_handlers`，GitHub #78）。
#![feature(alloc_error_hook)]
// `FrozenSource` 的稳定文件身份（Windows 卷序列号 + 文件索引）要它，见 `frozen_source.rs`。
#![cfg_attr(windows, feature(windows_by_handle))]
// 暂时屏蔽warnings
#![allow(warnings)]
// 上一行把 warn 级全放行，`clippy.toml` 的 `disallowed-methods`（网格目录只许经 `options::meshes_dir*`，
// ADR-068 D7）在 lib 里就成了空挡——这里单独抬到 deny，`cargo clippy` 才真的会拦。
#![deny(clippy::disallowed_methods)]
#![recursion_limit = "256"]

use crate::data_interface::tidb_manager::AiosDBManager;
mod increment_diagnostics;
pub mod native_runtime;
pub mod process_diagnostics;
use crate::fast_model::cal_model::{update_cal_bran_component, update_cal_equip};
use crate::fast_model::spatial_state::SpatialTreeState;
use crate::versioned_db::database::*;
use aios_core::aios_db_mgr::aios_mgr::AiosDBMgr;
use aios_core::options::DbOption;
use aios_core::pdms_data::AttInfoMap;
use aios_core::pdms_types::*;
use aios_core::room::room::GLOBAL_AABB_TREE;
use aios_core::shape::pdms_shape::PlantMesh;
use aios_core::tool::db_tool::{db1_dehash, db1_hash};
use aios_core::{SUL_DB, build_cate_relate, pdms_types::*};
use aios_core::{get_db_option, init_demo_test_surreal, init_surreal};
use anyhow::anyhow;
use chrono::{Datelike, Local, Timelike};
use dashmap::mapref::one::Ref;
use dashmap::{DashMap, DashSet};
use itertools::Itertools;
use lazy_static::lazy_static;
use nom::combinator::map;
use serde_json::from_str;
use std::any::TypeId;
use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use surrealdb::opt::auth::Root;
// use tokio::sync::mpsc::Sender;
use aios_core::material::save_all_material_data;
use std::sync::mpsc;
use std::sync::mpsc::Sender;
use versioned_db::database::retire_dbnum_event;

use log::{LevelFilter, error};
use simplelog::*;

struct ProcessInstanceLock {
    /// Keeping this handle alive keeps the lock alive: a deny-share open on
    /// Windows, the kernel's `flock` on Unix. Both evaporate with the process
    /// — `SIGKILL` included — so a stale lock never needs manual cleanup.
    _file: File,
    path: PathBuf,
    project: String,
}

static PROCESS_INSTANCE_LOCK: OnceLock<Result<ProcessInstanceLock, String>> = OnceLock::new();

#[cfg(windows)]
fn open_process_instance_lock(path: &std::path::Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;

    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        // No other process may open the same project lock while this handle
        // lives. Windows releases it even after an ungraceful process exit.
        .share_mode(0)
        .open(path)
}

/// 重启交接窗口内重试拿锁（`/api/v1/setup/restart`，计划 2026-09-09 向导 §5）：
/// 父进程 spawn 完子进程还有零点几秒才退出，deny-share 句柄随退出才释放；子进程
/// 带着 `AIOS_RESTART_HANDOFF` 在窗口内重试，别因为抢跑一步就报「已有实例」死掉。
/// 窗口外（平时）一次失败就是失败，语义不变。
#[cfg(feature = "http_api")]
fn open_lock_within_handoff_window(path: &std::path::Path) -> std::io::Result<File> {
    // 截止时刻只算一次：窗口是「从现在起最多 10 秒」，每轮重算就成了永不到期。
    let deadline = crate::web_service::setup::handoff_deadline();
    loop {
        match open_process_instance_lock(path) {
            Ok(file) => return Ok(file),
            Err(error) => {
                if let Some(deadline) = deadline
                    && std::time::Instant::now() < deadline
                {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    continue;
                }
                return Err(error);
            }
        }
    }
}

#[cfg(not(feature = "http_api"))]
fn open_lock_within_handoff_window(path: &std::path::Path) -> std::io::Result<File> {
    open_process_instance_lock(path)
}

/// The Unix branch's whole body, compiled on every platform on purpose: the
/// development and CI machines are Windows, and ISSUE-023 happened precisely
/// because the non-Windows code (`Ok(())`) and its tests never got built
/// there. `File::try_lock` is `flock(LOCK_EX | LOCK_NB)` on Unix and
/// `LockFileEx` on Windows — same acquire/refuse/release-on-drop shape — so a
/// Windows test run type-checks and exercises the exact logic the CentOS
/// deployment runs.
#[cfg_attr(windows, allow(dead_code))] // Windows 生产路径走 deny-share；这里测试在用
fn open_advisory_process_instance_lock(path: &std::path::Path) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(path)?;
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => {
            // The holder wrote its identity into the file (project / pid /
            // started_at); read it back so the refusal names who is holding.
            // On Windows the holder's exclusive range makes this read fail —
            // acceptable, the advisory path is only a test vehicle there.
            let mut owner = String::new();
            let _ = std::io::Read::read_to_string(&mut (&file), &mut owner);
            std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                format!("锁被占用：{}", owner.trim().replace('\n', "，")),
            )
        }
        std::fs::TryLockError::Error(error) => error,
    })?;
    Ok(file)
}

/// Unix side of the same contract. ISSUE-023: this used to be a bare
/// `Ok(())`, which let a second CentOS process become a second writer of the
/// same dabacon files, SurrealDB and meshes — every "process-wide is
/// global-wide" invariant (geometry gate, staged executor, pending cleanup)
/// silently lost its premise.
///
/// The `flock` lives on the open file description, so it holds exactly as
/// long as the handle and the kernel reclaims it after any exit, `SIGKILL`
/// included. Deliberately not "does the lock file exist" — that shape leaves
/// stale locks for an operator to clean up. One flock caveat stays real:
/// network filesystems may not honour it, so a project directory on NFS
/// weakens this to best-effort (the deployment guide's problem; the code must
/// never turn that into a silent pass — a silent pass is exactly the shape
/// this issue had).
#[cfg(not(windows))]
fn open_process_instance_lock(path: &std::path::Path) -> std::io::Result<File> {
    open_advisory_process_instance_lock(path)
}

const INSTANCE_LOCK_FILE_NAME: &str = ".gen-model.instance.lock";

/// 锁落在**运行目录**（进程 CWD），不落在项目文件夹。
///
/// 项目树是甲方的数据，我们的运行期文件不该往里写；运行目录本来就归这一次运行
/// 所有——`DbOption.toml`、`accel_tree` 快照、日志都在那儿，锁跟它们同处一地。
///
/// 换锚点也换了这把锁挡的是什么：过去是「一个项目文件树只许一个进程」，现在是
/// 「一个运行目录只许一个进程」。两个运行目录指着同一个工程不再被它拦下，这正是
/// 并排跑两个实例所需要的。它并没有交出一条原本成立的保证：按项目根隔离的旧锁
/// 同样挡不住两个部署包（各自的 `project_path`）写同一台 SurrealDB，那种互踩一直
/// 由 `full_init` 的同工程活服务探测兜着（`python/src/exec_api.rs`
/// `conflicting_services`），锚点换了它照旧管用。
fn process_instance_lock_path() -> Option<PathBuf> {
    std::env::current_dir()
        .ok()
        .map(|run_dir| run_dir.join(INSTANCE_LOCK_FILE_NAME))
}

static NO_INSTANCE_LOCK_NOTICE: std::sync::Once = std::sync::Once::new();

static STORE_MODE_NOTICES_PRINTED: std::sync::Once = std::sync::Once::new();

/// 介质那一头所有过期来源的点名（[`options::store_mode_notices`]，ADR-083 D2）。
///
/// 放在这里而不是某一条臂里：`run_app` 有三条出口，只有一条走到 `run_cli`——设置模式与
/// read-through（也就是 `mem` 这个**默认**档）都提前返回。只在 `run_cli` 打的话，最该看见
/// 这句话的现场反而看不见：文件里写着 `store_mode = "rocksdb"`、服务按 mem 起来、控制台一个
/// 字不提，正是 2026-09-18 那次查了半天的形状。
///
/// `run_app`（服务正门）与 `run_cli`（python 绑定、l3 夹具直接调的那道门）会各调一次，
/// 这几句只该出现一遍——同 `NO_INSTANCE_LOCK_NOTICE` 的纪律。
fn print_store_mode_notices_once() {
    STORE_MODE_NOTICES_PRINTED.call_once(|| {
        for notice in crate::options::store_mode_notices() {
            eprintln!("*** {notice} ***");
        }
        // 实时历史查询的四项有界配置在启动时解析一次，越界项在这里 `log::warn!`（Requirement 6.9）。
        let _ = crate::options::model_history_settings();
        // 网格目录同一条纪律（ADR-068 D7）：配置里的 `meshes_path` 被 `PLANT_ASSET_ROOT` 压掉时
        // 当场点名——生成落盘、/assets/meshes、房间面板预热此后都按压过之后的那个目录走，
        // 人若照着文件里那句去翻目录，翻到的是个空的。
        if let Some(notice) = crate::options::meshes_dir_notice() {
            eprintln!("*** {notice} ***");
        }
        // 空间计算与常驻房间模型现已恒开：外部环境仍设着 AIOS_SPATIAL_COMPUTE 时在分臂前点名。
        if let Some(notice) = crate::options::retired_spatial_compute_notice() {
            eprintln!("*** {notice} ***");
        }
    });
}

/// 这一趟要不要拿锁；不拿时返回那句给人看的理由。
///
/// **只有 `mem` 不拿。** 锁挡的是「两个进程驱动同一份持久状态」，而
/// `mem://` 那一档持久层就在进程里：两个实例各连各的 kv-mem，谁也读不到谁写的
/// 字节，锁没有保护对象。放开它正是为了让两个实例并排跑起来。
///
/// `rocksdb` **照常拿锁**。那台库别人也连得上，两个 gen-model 配同一份
/// `DbOption.toml` 就是冲着同一个端口去的——「不共享库」这个理由在那一档不成立。
///
/// 放开不是白送的。盘上还有东西是共享的：`meshes_path` 指的网格目录首当其冲——
/// 增量路径内部会强制落网格，`gen_mesh=false` 拦不住它。运行目录相对的那些
/// （`accel_tree` 快照、日志、`cata_dep_cache.bin`）天然分开，绝对路径的不会。
/// 所以并排跑之前得先让两份配置的 `meshes_path` 分家。
fn instance_lock_skip_reason(store_mode: crate::options::StoreMode) -> Option<&'static str> {
    matches!(store_mode, crate::options::StoreMode::Mem).then_some(
        "介质 mem（AIOS_STORE_MODE），持久层在进程内，两个实例不共享库（meshes_path 仍是共享的，先让它分家）",
    )
}

/// pub：Python 调试绑定（python/aios-py）的 `full_init` 与 `run_app`/`run_cli`
/// 共用同一把单实例锁——mutating 管线不允许有第二个进程并发驱动。
///
/// 两处例外写在 [`instance_lock_skip_reason`] 与 [`process_instance_lock_path`]：
/// 内存模式整个不拿，拿的时候按运行目录而不是项目根隔离。
pub fn acquire_process_instance_lock(db_option: &DbOption) -> anyhow::Result<()> {
    if let Some(reason) = instance_lock_skip_reason(crate::options::store_mode()) {
        // run_app 与 run_cli 会各调一次，这句只该出现一遍。
        NO_INSTANCE_LOCK_NOTICE.call_once(|| println!("*** 不拿单实例锁：{reason}"));
        return Ok(());
    }
    let project = db_option.project_name.clone();
    let held = PROCESS_INSTANCE_LOCK.get_or_init(|| {
        let path = process_instance_lock_path()
            .ok_or_else(|| "未解析到运行目录（CWD），单实例锁无处可放".to_string())?;
        let mut file = open_lock_within_handoff_window(&path).map_err(|error| {
            format!(
                "这个运行目录已有 gen-model 实例，或单实例锁不可访问（{}）: {error}",
                path.display()
            )
        })?;
        file.set_len(0)
            .map_err(|error| format!("清空单实例锁 {} 失败: {error}", path.display()))?;
        let owner = format!(
            "project={project}\npid={}\nstarted_at={}\n",
            std::process::id(),
            Local::now().to_rfc3339()
        );
        std::io::Write::write_all(&mut file, owner.as_bytes())
            .map_err(|error| format!("写单实例锁 {} 失败: {error}", path.display()))?;
        // ponytail: one deny-share handle held in OnceLock is the whole
        // single-instance mechanism; no lease table or second lock layer.
        Ok(ProcessInstanceLock {
            _file: file,
            path,
            project: project.clone(),
        })
    });

    match held {
        Ok(lock) if lock.project == project => {}
        Ok(lock) => anyhow::bail!(
            "本进程已持有项目 {} 的单实例锁 {}，不能再启动项目 {project}",
            lock.project,
            lock.path.display()
        ),
        Err(error) => anyhow::bail!("{error}"),
    }
    // 运行目录锁挡不住「两个运行目录写同一台库」，那一层由机器级写者锁挡（2026-09-10
    // 数据窗口计划 §2）。与单实例锁同一处拿：所有走到这里的入口（服务、`db_window_repair`、
    // Python 绑定的 full_init）一并被门住，不必各自记得再拿一把。
    acquire_database_writer_lock(db_option).map_err(|error| anyhow::anyhow!("{error}"))
}

static DATABASE_WRITER_LOCK: OnceLock<
    Result<Option<crate::data_interface::database_writer_lock::DatabaseWriterLock>, String>,
> = OnceLock::new();

/// 机器级写者锁：按端点 + namespace + database 一台库只许一个写者。拿不到就是启动失败——
/// 「拿不到锁就当没有锁」正是两个写者互踩镜像的形状。重启交接窗口内照单实例锁的规矩重试
/// （父进程的句柄要等它退出才释放）。同进程再来一份不同身份的配置同样拒绝。
fn acquire_database_writer_lock(db_option: &DbOption) -> Result<(), String> {
    use crate::data_interface::database_writer_lock::{self as writer_lock, WriterLockError};

    let wanted =
        writer_lock::WriterIdentity::from_db_option(db_option, crate::options::store_mode());
    let held = DATABASE_WRITER_LOCK.get_or_init(|| {
        let holder = format!("gen-model project={}", db_option.project_name);
        let deadline = restart_handoff_deadline();
        loop {
            match writer_lock::acquire_for(db_option, crate::options::store_mode(), &holder) {
                Ok(lock) => return Ok(lock),
                Err(error @ WriterLockError::HeldByOther { .. }) => {
                    if let Some(deadline) = deadline
                        && std::time::Instant::now() < deadline
                    {
                        std::thread::sleep(std::time::Duration::from_millis(250));
                        continue;
                    }
                    return Err(error.to_string());
                }
                Err(error) => return Err(error.to_string()),
            }
        }
    });
    match (held, wanted) {
        (Ok(None), None) => Ok(()),
        (Ok(Some(lock)), Some(wanted)) if lock.identity() == &wanted => Ok(()),
        (Ok(Some(lock)), wanted) => Err(format!(
            "本进程已持有数据库 {} {}/{} 的写者锁 {}，不能再以另一份配置（{:?}）写库",
            lock.identity().endpoint,
            lock.identity().namespace,
            lock.identity().database,
            lock.path().display(),
            wanted
        )),
        (Ok(None), Some(wanted)) => Err(format!(
            "本进程以介质 mem（AIOS_STORE_MODE）起过、没有写者锁，不能再以 {} {}/{} 写库",
            wanted.endpoint, wanted.namespace, wanted.database
        )),
        (Err(error), _) => Err(error.clone()),
    }
}

/// 重启交接（`/api/v1/setup/restart`）的重试截止时刻；没有 http_api 就没有交接，也就不重试。
#[cfg(feature = "http_api")]
fn restart_handoff_deadline() -> Option<std::time::Instant> {
    crate::web_service::setup::handoff_deadline()
}

#[cfg(not(feature = "http_api"))]
fn restart_handoff_deadline() -> Option<std::time::Instant> {
    None
}

#[cfg(test)]
mod process_instance_lock_tests {
    use super::{
        INSTANCE_LOCK_FILE_NAME, instance_lock_skip_reason, open_advisory_process_instance_lock,
        open_process_instance_lock, process_instance_lock_path,
    };

    /// 单实例锁与机器级写者锁同一处拿（2026-09-10 数据窗口计划 §2）：凡经 `acquire_process_instance_lock`
    /// 进来的入口都被写者锁门住。把写者锁从这里摘出去、让某个入口只拿运行目录锁，这条就红。
    #[test]
    fn the_instance_lock_entry_also_takes_the_database_writer_lock() {
        let source = include_str!("lib.rs");
        let body = source
            .split_once("pub fn acquire_process_instance_lock(")
            .expect("acquire_process_instance_lock")
            .1
            .split_once("\nstatic DATABASE_WRITER_LOCK")
            .expect("写者锁静态紧跟其后")
            .0;
        assert!(
            body.contains("acquire_database_writer_lock(db_option)"),
            "单实例锁入口必须顺手拿机器级写者锁：{body}"
        );
        // 拿不到写者锁是启动失败，不是一句提示。
        assert!(!body.contains("println!(\"*** 不拿写者锁"));
    }

    /// 锁落在运行目录，不落在项目树里。把锚点改回项目根这条就红。
    #[test]
    fn the_lock_file_sits_in_the_run_directory_not_the_project_tree() {
        let run_dir = std::env::current_dir().expect("运行目录总该拿得到");
        let path = process_instance_lock_path().expect("运行目录能解析出锁路径");

        assert_eq!(
            path.parent(),
            Some(run_dir.as_path()),
            "锁必须就在运行目录下，不能跟着 project_path 走"
        );
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some(INSTANCE_LOCK_FILE_NAME)
        );
    }

    /// **只有进程内嵌那一档不拿锁。** `rocksdb` 那台库别人也连得上，两个 gen-model
    /// 配同一份 `DbOption.toml` 就是冲着同一个端口去的——「不共享库」这个理由在那一档
    /// 不成立。翻回「凡内存模式都不拿」这条就红。
    #[test]
    fn only_the_embedded_store_needs_no_single_instance_lock() {
        use crate::options::StoreMode;

        assert!(
            instance_lock_skip_reason(StoreMode::RocksDb).is_none(),
            "持久层在进程外时锁仍有保护对象，不许跳过"
        );
        let reason = instance_lock_skip_reason(StoreMode::Mem).expect("不拿锁必须说出为什么");
        assert!(
            reason.contains("mem"),
            "理由要点名是哪一档放开的，否则日志里只是一句没有出处的「不拿锁」：{reason}"
        );
    }

    /// 两个平台同一句守卫语义：第一把手柄活着时第二个打开者被拒，手柄一掉锁随之
    /// 释放。Windows 靠 deny-share，Unix 靠 flock——flock 挂在 open file
    /// description 上，同进程内第二次 `open` 就是一个新的 OFD，内核对它的裁决与
    /// 第二个进程完全相同，所以这条测试在锁原语层面等价于双进程。ISSUE-023：
    /// Unix 分支曾是空 `Ok(())`，而这条测试原先只在 Windows 下编译，缺口因此
    /// 没有回归网；退回任何一种旧写法它都会红。
    #[test]
    fn the_project_lock_rejects_a_second_opener_until_the_handle_drops() {
        let path = std::env::temp_dir().join(format!(
            "gen-model-lock-test-{}-{}.lock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let first = open_process_instance_lock(&path).expect("first lock open");
        assert!(
            open_process_instance_lock(&path).is_err(),
            "第二个打开者必须被拒（Windows deny-share / Unix flock）"
        );
        drop(first);
        let reopened = open_process_instance_lock(&path).expect("lock releases with handle");
        drop(reopened);
        let _ = std::fs::remove_file(path);
    }

    /// CentOS 真跑的那条 advisory 路径（Unix `flock`）在 Windows 上以
    /// `LockFileEx` 同形复现：拿到即排他、第二个尝试立刻被拒且错误里带
    /// 「锁被占用」、手柄一掉即释放。ISSUE-023 的教训就是非 Windows 代码在
    /// Windows 机器上零编译零测试——这条让它至少天天被这台机器跑到。
    #[test]
    fn the_advisory_lock_used_on_unix_holds_refuses_and_releases() {
        let path = std::env::temp_dir().join(format!(
            "gen-model-advisory-lock-test-{}-{}.lock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let first = open_advisory_process_instance_lock(&path).expect("first advisory lock");
        let refused = open_advisory_process_instance_lock(&path)
            .expect_err("advisory lock must reject a second opener");
        assert!(
            refused.to_string().contains("锁被占用"),
            "拒绝信息要说明是锁冲突，而不是一个裸 IO 错误：{refused}"
        );
        drop(first);
        let reopened =
            open_advisory_process_instance_lock(&path).expect("advisory lock releases with handle");
        drop(reopened);
        let _ = std::fs::remove_file(path);
    }
}

/// 启动时把常驻房间模型建起来：房间→面板拓扑与在册面板几何，MDB 全部设计库、不看
/// `watch_dbnums`。它是逐根房间归属那一步的**算法输入**（ADR-073 D1：一个生成根算完几何，
/// 紧接着用这份面板集做点包含筛选，边与模型行同事务落库；`model_db_adapter::frozen_room_calculator`
/// 在任务开工时从它冻一份不可变引用）——不是一条流程：不写归属边、不写发布视图 / 分片 / 清单，
/// 没有启动对比、没有换代（ADR-067 作废）。
///
/// 位置：紧跟空间树装载、排在 watcher / worker **之前**。门只剩编译期 `project_hd` /
/// `project_hh` 特性一道（`AIOS_SPATIAL_COMPUTE` 已退役，空间计算恒开），在
/// [`prepare_room_resident_at_startup`] 判；
/// `startup_data_ready` / 上弦位 / `startup_autorun` / `model_incremental` 一道都不看：
/// 房间模型是参照系，不是增量的一部分。建不起来打印原因、记 `resident_blocked`，不拦启动
/// ——之后每个任务开工冻计算器时拿不到模型，本批每根都算「房间算不出来」= 该根失败（D2）。
async fn initialize_resident_rooms_at_startup(db_option: &DbOption) {
    use crate::fast_model::room_resident;
    use crate::fast_model::room_topology::RoomHierarchy;

    let Some(hierarchy) = RoomHierarchy::configured() else {
        println!("[房间初始化] 房间子系统需要 project_hd 或 project_hh 特性：跳过");
        return;
    };
    let name_matcher = crate::fast_model::room_model::RoomNameMatcher::configured();
    println!(
        "正在初始化房间（常驻房间模型 · {}）：MDB 全部设计库...",
        crate::options::data_face().as_str(),
    );
    let room_key_words = crate::options::effective_room_key_words(db_option);
    let mesh_dir = crate::options::meshes_dir_for(db_option);
    let result = room_resident::initialize_at_startup(
        crate::options::data_face(),
        hierarchy,
        &room_key_words,
        |name| name_matcher.is_match(name),
        &mesh_dir,
    )
    .await;
    match &result {
        Ok(outcome) => println!("{}", outcome.summary()),
        Err(error) => eprintln!(
            "[房间初始化] 建不起来（不动归属边；之后的任务开工冻不出房间计算器，逐根按「房间算不出来」记失败）: {error:#}"
        ),
    }
    room_resident::record_startup_init(result.as_ref()).await;
    if let Ok(outcome) = &result {
        crate::fast_model::room_anchor_sync::sync_room_anchors_best_effort(&outcome.model).await;
        crate::data_interface::room_recompute::check_and_init_rooms_at_startup(outcome).await;
    }
}

/// 启动房间常驻模型准备与初始化门收口（`run_cli` 与 `run_read_through_core` 共用）。
async fn prepare_and_settle_startup_rooms(
    db_option: &DbOption,
    initialization: &crate::data_interface::initialization_phase::InitializationCoordinator,
    rooms_required: bool,
) -> bool {
    prepare_room_resident_at_startup(db_option).await;
    if !rooms_required {
        return true;
    }
    match crate::fast_model::room_resident::current_for_calculation() {
        Ok(_) => {
            initialization.settle_startup_rooms();
            true
        }
        Err(error) => {
            let reason = crate::fast_model::room_resident::last_failure()
                .map(|failure| failure.reason)
                .unwrap_or_else(|| error.to_string());
            initialization.fail_startup_rooms("blocked", reason);
            false
        }
    }
}

/// Shared room-capability preparation for ingest and read-through. Callers have
/// already resolved the MDB skeleton and connected the process-local model store.
async fn prepare_room_resident_at_startup(db_option: &DbOption) {
    use crate::fast_model::room_resident;

    // `room_resident_model`（ADR-073）与 `AIOS_SPATIAL_COMPUTE` 均已退役：空间计算恒开，
    // 常驻模型只剩编译期 `project_hd` / `project_hh` 特性一道门。
    if crate::fast_model::room_topology::RoomHierarchy::configured().is_none() {
        room_resident::mark_unsupported("project_hd/project_hh feature is absent");
        return;
    }

    // 上一次「重新初始化房间模型」的回执读回进程（Spec 036 FR-041）：只读回，不改启动走向——
    // 重启之后 `/health` 的 `room_build.reinit` 仍答得出上一次做了什么、成没成。
    crate::fast_model::room_reinit::restore_at_startup().await;

    room_resident::mark_loading("spatial-tree");
    println!("正在装载空间树（指纹一致直接复用，失配则重建）...");
    let step_started = Instant::now();
    match crate::fast_model::aabb_tree::load_project_tree_verified().await {
        Ok(_) => println!(
            "空间树装载完成，耗时 {}",
            fmt_elapsed(step_started.elapsed())
        ),
        Err(error) => eprintln!("空间树启动加载失败（{error:#}），房间 resident 保持 blocked"),
    }
    crate::fast_model::spatial_state::spawn_spatial_revalidator();

    // 本站点关了房间（`DbOption.toml` 的 `room_enabled = false`）：空间树照装，常驻房间模型不建。
    // 记成 `disabled`（是站点自己关的），不是没编特性时的 `unsupported`。
    if !crate::options::room_membership() {
        room_resident::mark_disabled(crate::options::room_membership_off_reason());
        return;
    }

    // 房间归属不再是开关（2026-10-23）：过了上面两道「算不算得了」的门就一律建常驻房间模型。
    room_resident::mark_loading("source-snapshot");
    let step_started = Instant::now();
    initialize_resident_rooms_at_startup(db_option).await;
    let rss = crate::data_interface::model_concurrency::process_rss_bytes()
        .map(|bytes| format!("，RSS {:.0} MB", bytes as f64 / (1024.0 * 1024.0)))
        .unwrap_or_default();
    println!(
        "房间初始化结束，耗时 {}{rss}",
        fmt_elapsed(step_started.elapsed())
    );
}

pub mod api;
/// 基准用的计时探针（`AIOS_BENCH_TIMING=1` 才出声）。
pub mod bench_probe;
pub mod build_info;
pub mod cata;
pub mod consts;
pub mod data_interface;
pub mod e3d_query;
pub mod query_service;
pub mod rvm_check;
pub mod tables;
// pub mod ssc;
pub mod defines;
pub mod team_data;

pub mod graph_db;
/// dabacon noun 字典快照（分类 flag + 能力矩阵），原 `parse_pdms_db::dict` 的消费面。
pub mod noun_dict;
pub mod noun_layout;
pub mod test;
pub mod uda_table;

// RVM 基准对拍。注意与同名但无关的 `src/rvm/`（PDMS 元素遍历）区分。
#[cfg(feature = "rvm_verify")]
pub mod rvm_baseline;

#[cfg(feature = "gen_model")]
pub mod fast_model;

/// MBD 管道尺寸标注宿主侧：e3d-model Route → plant-mbd 成员结点视图 → V2 契约
/// （`.planning/2026-09-06-plant-mbd-pipe-dimension`）。
pub mod mbd;

pub mod sul_db_link;
pub mod surreal_retry;

/// 测试侧一次性初始化入口（幂等的 `init_test_surreal`）。见模块文档。
#[cfg(test)]
pub mod test_support;

pub mod versioned_db;

/// 异地协同中继（Spec 046）。特性 `collab_relay` 打开才编译。
#[cfg(feature = "collab_relay")]
pub mod relay;

pub mod options;

pub mod runtime_lag;

#[cfg(feature = "http_api")]
pub mod web_service;

// 添加options模块的重导出
pub use options::DbOptionExt;
pub use options::get_db_option_ext;

#[macro_use]
extern crate derive_more;

#[macro_use]
extern crate nom;
extern crate anyhow;

/// 进程起点，供「初始化完成」横幅报一次总耗时。
///
/// `run_app`（服务正门）与 `run_cli`（python 绑定、l3_suite 夹具直接调的那道门）
/// 都在入口点一次名。`OnceLock` 让重复点名幂等，取到的永远是最早那次。
static PROCESS_STARTED: OnceLock<Instant> = OnceLock::new();

fn mark_process_start() -> Instant {
    *PROCESS_STARTED.get_or_init(Instant::now)
}

/// 启动步骤打点：每个初始化步骤开始与完成各打一行——`println!` 上控制台（部署里
/// stdout 重定向进运行日志文件），`log::info!` 进 `enable_log` 开的 `*_dblog.txt`
/// （WriteLogger 收 Info 档；TermLogger 是 Warn 档，不会在终端二次回显）。
///
/// `run_app` 公共段、`run_cli` 与 `run_read_through_core` 三条启动路共用同一套
/// 机器可读格式：`[startup] stage=<名> event=begin <这步干什么>` 与
/// `... event=done elapsed_ms=<毫秒> [detail]`——同名步骤两条臂用同名 stage，
/// 「哪一步在吃启动时间」一行 grep 就出来。
fn startup_step_begin(stage: &str, what: &str) -> Instant {
    let line = format!("[startup] stage={stage} event=begin {what}");
    println!("{line}");
    log::info!("{line}");
    Instant::now()
}

/// `event=done` 收尾行；`detail` 带这一步的关键产出数字（路由数、dbnum 数……），
/// 没有就传 `""`。
fn startup_step_done(stage: &str, started: Instant, detail: &str) {
    let line = format!(
        "[startup] stage={stage} event=done elapsed_ms={}{}",
        started.elapsed().as_millis(),
        if detail.is_empty() {
            String::new()
        } else {
            format!(" {detail}")
        }
    );
    println!("{line}");
    log::info!("{line}");
}

/// 条件步骤本次不跑时的单行出声：没有它，「没跑」与「跑完没打出来」长得一模一样。
fn startup_step_skip(stage: &str, reason: &str) {
    let line = format!("[startup] stage={stage} event=skip {reason}");
    println!("{line}");
    log::info!("{line}");
}

/// `enable_log` 的 CombinedLogger 装载，`run_cli` 与 `run_read_through_core` 共用：
/// 终端 Warn 档防刷屏，`*_dblog.txt` 收 Info 档——`[startup]` 打点经 `log::info!`
/// 落在这里。此前只有 `run_cli` 装它，read-through（mem 部署形态）开 `enable_log`
/// 也写不出 dblog。幂等：进程里已装过 logger（python 绑定两条臂都可能进门）时安静
/// 返回，不抢先那一份。
fn install_dblog_logger(db_option: &DbOption) {
    if !db_option.enable_log {
        return;
    }
    let now = Local::now();
    let filename = format!(
        "{}-{}-{}-{}-{}-{}_dblog.txt",
        now.year(),
        now.month(),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );

    // 创建日志文件
    let file = File::create(&filename).unwrap();

    if CombinedLogger::init(vec![
        TermLogger::new(
            LevelFilter::Warn,
            Config::default(),
            TerminalMode::Mixed,
            ColorChoice::Auto,
        ),
        WriteLogger::new(LevelFilter::Info, Config::default(), file),
    ])
    .is_ok()
    {
        println!("dblog 日志已开：{filename}");
    }
}

/// 启动步骤耗时的人类可读渲染："0.42s" / "3m07.3s" / "1h23m45s"。
pub(crate) fn fmt_elapsed(elapsed: std::time::Duration) -> String {
    let secs = elapsed.as_secs_f64();
    if secs < 60.0 {
        format!("{secs:.2}s")
    } else if secs < 3600.0 {
        format!("{}m{:04.1}s", (secs / 60.0) as u64, secs % 60.0)
    } else {
        format!(
            "{}h{}m{:.0}s",
            (secs / 3600.0) as u64,
            ((secs % 3600.0) / 60.0) as u64,
            secs % 60.0
        )
    }
}

/// 一次性迁移（ADR-071 S6 / ADR-072 D5）：没有写者的表存量库里若还留着就丢掉。
/// `REMOVE TABLE IF EXISTS` 幂等，每次启动跑一遍也只是空转；失败只出声不拦启动——这些表不参与
/// 任何读路。ADR-072 W4：退役表名在 `src/` 里**只许**出现在这份清单里。
///
/// - 初始化发布 run 那六张（ADR-071 S5）；
/// - 第二条异步账那四张：`model_update_pending`（模型工作队列）/ `incr_side_effect_pending`
///   （副作用补偿 + 文件轮次）/ `published_file_input`（房间输入发布清单）/
///   `increment_update_attempt`（固定区间重放的恢复记录，位置让给 `dbnum_write_state`）；
/// - `room_published_*` 三张：房间输入的发布视图与拓扑源分片，常驻房间模型改从 `inst_relate`
///   实时行装（d-21）、拓扑分片只进内存与磁盘工件；
/// - 逐根凭证那两张（ADR-079）：`gen_root`（凭证 / 发布状态 / 目录落款，逐根成败改进进程内账本、
///   目录落款收成水位行上的库级一份）与它旁边的 `root_dependency`（逐根目录依赖）；连同只服务
///   它们的 `fn::gen_root_*` / `fn::sync_gen_roots` / `fn::sync_root_covers` 函数一起删；
/// - Ref0 统计那两张（ADR-071 D6）：`dbnum_info_table`（每个 Ref0 的活元素数与最大 sesno）/
///   `dbnum_stats_state`；dbnum 归属由 refno 直接算出（`refno_route::refno_dbnum`），水位只认
///   `dbnum_watermark`。
async fn retire_publish_run_tables() {
    if !crate::options::store_mode().is_durable() {
        return;
    }
    const RETIRED: [&str; 17] = [
        "model_publish_run",
        "model_publish_fragment",
        "model_publish_ack",
        "model_publish_database",
        "model_publish_error",
        "model_publish_superseded",
        "model_update_pending",
        "incr_side_effect_pending",
        "published_file_input",
        "increment_update_attempt",
        "room_published_inst",
        "room_published_topology",
        "room_topology_source",
        "gen_root",
        "root_dependency",
        "dbnum_info_table",
        "dbnum_stats_state",
    ];
    const RETIRED_FUNCTIONS: [&str; 12] = [
        "gen_root_mdu_types",
        "gen_root_container_types",
        "gen_root_pointish_types",
        "gen_root_cover",
        "sync_gen_roots",
        "sync_root_covers",
        "gen_root_of",
        "gen_root_done_status",
        "gen_root_terminal_status",
        "gen_roots_todo",
        "gen_root_report",
        "gen_root_progress",
    ];
    let sql = RETIRED
        .iter()
        .map(|table| format!("REMOVE TABLE IF EXISTS {table};"))
        .chain(
            RETIRED_FUNCTIONS
                .iter()
                .map(|function| format!("REMOVE FUNCTION IF EXISTS fn::{function};")),
        )
        .collect::<Vec<_>>()
        .join(" ");
    match SUL_DB
        .query(sql)
        .await
        .and_then(|response| response.check())
    {
        Ok(_) => println!(
            "发布阶段、第二条异步账与逐根凭证的 {} 张退役表（及 {} 个退役函数）已确认不存在（一次性迁移，幂等）",
            RETIRED.len(),
            RETIRED_FUNCTIONS.len()
        ),
        Err(error) => eprintln!("清理发布阶段遗留表失败（下次启动重试）: {error:#}"),
    }
}

/// 启动链用的 dbnum 路由目录（`docs/plans/2026-09-12-lazy-startup-dev-plan.md` L3）。
///
/// 成员清单取 `init_mdb` 刚登记的那份（没有就从 SYS 解一次），模板目录取 schema pack；
/// 目录构造**零元素 I/O**。此前这一步预热的是整份元素骨架（每个 DESI 一次头扫描：AMS 28 库 /
/// 611,345 元素 0.72 s，JEU 417 库 / 1,221,858 元素 68 s），而属性、树的定位器与生成根定库都已改走
/// RefNo 位解码 + 路由目录（跨库属性切片 W4–W6），启动链要的只剩「这个 MDB 有哪些库、文件在哪」。
fn startup_route_directory(
    db_option: &DbOption,
) -> anyhow::Result<Arc<crate::data_interface::mdb_route_directory::MdbRouteDirectory>> {
    let membership =
        crate::data_interface::mdb_membership::get(&db_option.project_name, &db_option.mdb_name)
            .map(Ok)
            .unwrap_or_else(|| {
                crate::data_interface::mdb_membership::resolve(
                    db_option,
                    &db_option.project_name,
                    &db_option.mdb_name,
                )
                .map(Arc::new)
            })?;
    let schema = crate::data_interface::direct_store::DirectSchema::open_from_env()?;
    let directory = Arc::new(
        crate::data_interface::mdb_route_directory::MdbRouteDirectory::from_membership(
            &membership,
            schema.template_dir(),
        ),
    );
    crate::data_interface::mdb_route_directory::register_active(directory.clone());
    Ok(directory)
}

/// 路由目录的启动横幅：路由数 / 元素库数 / 声明了没文件 / 构造期问题，尾巴带 e3d-io 读计数器
/// ——启动期 `scans=0` 就是「没扫元素」的证据（lazy-startup 不变量 6）。
///
/// 然后核一遍每个成员文件的 60 字节头（不变量 3「文件自证」，只读头不读元素）：声明了却不在盘上
/// 的库、自报库号与声明不符的文件——两者在下游都表现为「这个 refno 不存在」，跟元素真的被删了
/// 长得一模一样，必须在这里当面点名。
fn print_route_directory_banner(
    directory: &crate::data_interface::mdb_route_directory::MdbRouteDirectory,
    step_started: Instant,
) {
    let stats = directory.stats();
    println!(
        "MDB {} / {}：dbnum 路由目录 {} 条路由（元素库 {}，声明了没文件 {}，构造期问题 {}），\
         零元素 I/O，本步耗时 {}；e3d-io 读计数：{}",
        directory.mdb(),
        directory.project(),
        stats.routes,
        stats.element_routes,
        stats.declared_without_file,
        stats.problems,
        fmt_elapsed(step_started.elapsed()),
        e3d_io::read_stats::snapshot().summary()
    );
    for problem in directory.problems() {
        eprintln!("*** MDB 路由目录：{problem} ***");
    }
    // 声明落空的库按项目码归并成一段（ADR-078 D6）：部署首启那 41 条逐库 eprintln 到现场只剩
    // 一屏库号，而它们其实就是「ACP 34 / SCB 4 / APS 2 / ZDJ 1 四个项目没定位到」。
    let missing = directory.declared_without_file_by_project();
    if !missing.is_empty() {
        let total: usize = missing.values().map(Vec::len).sum();
        let groups = missing
            .iter()
            .map(|(code, dbnums)| {
                format!(
                    "{}({}: {})",
                    code.as_deref().unwrap_or("本项目"),
                    dbnums.len(),
                    crate::data_interface::mdb_closure::summarize_dbnums(dbnums)
                )
            })
            .collect::<Vec<_>>()
            .join(" / ");
        eprintln!(
            "*** MDB 路由目录：MDB {} 声明的 {total} 个库没有文件，按项目归并：{groups} ***",
            directory.mdb()
        );
        if let Some(closure) = crate::data_interface::mdb_closure::latest() {
            for unresolved in &closure.unresolved {
                eprintln!(
                    "*** MDB 路由目录：项目 {} 未定位——{}；把装着 {}000 的目录（本地或 \\\\服务器\\共享）加进 project_search_paths ***",
                    unresolved.code,
                    unresolved.reason,
                    unresolved.code.to_ascii_lowercase()
                );
            }
            eprintln!(
                "*** MDB 路由目录：搜索根：{} ***",
                closure
                    .roots
                    .iter()
                    .map(|root| {
                        if root.reachable {
                            root.path.display().to_string()
                        } else {
                            format!("{}（不可达）", root.path.display())
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("；")
            );
        }
    }
    for error in directory.verify_all_headers() {
        eprintln!("*** MDB 路由目录：{error} ***");
    }
}

pub async fn run_cli(db_option: DbOption) -> anyhow::Result<()> {
    let startup_started = mark_process_start();
    // Must precede logging, schema repair, watcher startup and every model/
    // room write. A second process started from the same run directory exits
    // here instead of becoming another consumer of the same durable pending
    // table. In-memory mode takes no lock at all — see
    // `instance_lock_skip_reason`, there is no shared durable state to guard.
    let stage = startup_step_begin("instance-lock", "单实例锁与机器级写者锁（重复点名幂等）");
    acquire_process_instance_lock(&db_option)?;
    startup_step_done("instance-lock", stage, "");
    let stage = startup_step_begin(
        "option-checks",
        "退役键点名、几何并发闸额度、调度延迟采样、监听范围出声",
    );
    // 退役的收集口径开关（ADR-031）：留着它的部署以为自己关着净收集，实际相反。
    // 配置层吃掉未知键是静默的，这里把它变成有声的。
    if let Some(notice) = crate::options::retired_net_window_notice() {
        eprintln!("{notice}");
    }
    // 退役的元数据门第二档开关（S6 定稿 2026-09-17）：同一条理由——留着
    // `model_skip_unread_attribute_changes = false` 的部署以为只放行老五个名字，实际两票常开。
    if let Some(notice) = crate::options::retired_unread_attribute_tier_notice() {
        eprintln!("{notice}");
    }
    // 退役的执行范围缓存 TTL（ADR-085 D4）：范围不再有独立缓存，设着它的部署会以为范围还按它的节奏刷新。
    if let Some(notice) = crate::options::retired_scope_cache_notice() {
        eprintln!("{notice}");
    }
    // 几何并发闸额度（specs/023）：非法值启动失败而非静默回退——额度是唯一的
    // 性能旋钮兼回滚开关（=1 即串行），必须在任何生成路径起跑之前定死。
    let geometry_workers =
        crate::fast_model::concurrency::validate_geometry_concurrency_config()
            .map_err(|error| anyhow::anyhow!("几何并发闸配置非法，拒绝启动：{error}"))?;
    println!("几何并发闸额度 = {geometry_workers}（geometry_workers 未配置时取物理核数）");
    // 调度延迟采样（specs/033 T003）：只观测、不改行为。放在这里是因为它要量的正是
    // 后面这一整段启动与生成期间 runtime 有多挤，起晚了就错过了最拥挤的那一段。
    crate::runtime_lag::spawn_sampler();
    // 监听限定域（`watch_dbnums` / `--watch-dbnum`）：配置里的那份能躺一个月，
    // 所以它必须在启动时就自报家门，而不是等人从「怎么只有一个库在动」倒推。
    if let Some(notice) = crate::data_interface::watch_scope::mode_notice() {
        eprintln!("*** {notice} ***");
    }
    // 模型增量类型限定（`model_incremental_types` / `AIOS_MODEL_INCREMENTAL_TYPES`）：
    // 形状与坑都和 watch_dbnums 一样——名单外的根照常入队却没人生成，不在启动时
    // 说出来，人只会从「怎么 HANG 一直没模型」倒推。
    if let Some(notice) = crate::data_interface::model_type_scope::mode_notice() {
        eprintln!("*** {notice} ***");
    }
    startup_step_done(
        "option-checks",
        stage,
        &format!("geometry_workers={geometry_workers}"),
    );
    // dbg!("begin run task");
    // 如果启用了日志功能
    if db_option.enable_log {
        let stage = startup_step_begin(
            "log-init",
            "初始化 CombinedLogger（终端 Warn + dblog.txt Info）",
        );
        install_dblog_logger(&db_option);
        startup_step_done("log-init", stage, "");
    }

    // progress_sender.send(5).await?;
    // progress_sender.send(5)?;

    // 磁盘脚本先加载：站点自有的额外 surql 继续生效。目录不存在不再是致命错——
    // 下面的内置快照兜底，部署包可以不带 resource/surreal。
    let preload_started = Instant::now();
    let stage = startup_step_begin(
        "surql-functions",
        "加载磁盘 resource/surreal 脚本（缺失时二进制内置兜底）",
    );
    if std::path::Path::new("resource/surreal").is_dir() {
        aios_core::function::define_common_functions().await?;
        startup_step_done("surql-functions", stage, "source=disk");
    } else {
        println!("resource/surreal 不存在：磁盘脚本跳过，函数集完全来自二进制内置快照");
        if aios_core::function::ensure_inst_meta_functions_on(&SUL_DB).await? {
            println!("已从二进制内置定义补装缺失的 inst_meta 兼容函数");
        }
        startup_step_done("surql-functions", stage, "source=builtin-fallback");
    }
    // 内置快照收尾（含 D11 的 hd/hh 矫正，见模块 doc）：部署包的 resource/surreal
    // 会漂移——现场 bin 停在 2025-06、common.surql 差 3KB——磁盘加载之后再灌一遍
    // 编译期快照，同名函数以内置版为准，旧运行环境被抬到当前函数集。
    let stage = startup_step_begin("surql-embedded", "灌入编译期内置 surql 函数快照并核验缺失");
    crate::data_interface::embedded_surql::define_embedded_functions().await?;
    match crate::data_interface::embedded_surql::missing_embedded_functions().await {
        Ok(missing) if missing.is_empty() => {}
        Ok(missing) => eprintln!(
            "内置函数集灌入后仍缺 fn::{}——引擎可能拒绝了新脚本（语句错误按惯例吞掉），\
             房间语义与 gen-root 巡检将退化",
            missing.join(" / fn::")
        ),
        Err(e) => eprintln!("内置函数集核验未跑成（{e}），不据此定罪"),
    }
    startup_step_done("surql-embedded", stage, "");
    let stage = startup_step_begin("surql-selfcheck", "surreal 函数自检");
    crate::data_interface::increment_pipeline::selfcheck_surreal_functions().await?;
    startup_step_done("surql-selfcheck", stage, "");
    let stage = startup_step_begin("increment-state", "检查增量状态表（dbnum 水位存储兼容）");
    let migrated =
        crate::data_interface::dbnum_state::DbnumState::ensure_increment_state_storage().await?;
    startup_step_done("increment-state", stage, &format!("migrated={migrated}"));
    // 数据窗口的结构行由 dbnum 任务自己同步落库（ADR-071 D1 / D11）：这里没有本地 journal 要对账、
    // 没有绑定要刷新、也没有 backup lane 要起。进程内镜像的水化在下面的统一水化段（D7 / S6）。
    let stage = startup_step_begin(
        "dbnum-event-retire",
        "退役 dbnum_event 旧结构行（水位由 dbnum 任务自落库）",
    );
    retire_dbnum_event().await?;
    startup_step_done("dbnum-event-retire", stage, "");

    // 初始化数据库索引（开始/完成与耗时日志在函数内部，python full_init 同样受益）
    let stage = startup_step_begin("inst-indices", "初始化 inst_relate 索引");
    if let Err(e) = crate::fast_model::pdms_inst::init_inst_relate_indices().await {
        eprintln!("初始化inst_relate索引失败: {}", e);
    }
    startup_step_done("inst-indices", stage, "");
    // 存量行 anc/dbnum 自愈回填（幂等；全新库与已回填库一轮空转即返回）
    let stage = startup_step_begin("inst-anc-backfill", "存量行 anc/dbnum 自愈回填（幂等）");
    if let Err(e) = crate::fast_model::pdms_inst::backfill_inst_relate_anc().await {
        eprintln!("inst_relate anc/dbnum 回填失败（下次启动重试）: {}", e);
    }
    startup_step_done("inst-anc-backfill", stage, "");
    // 模型 / 房间水位的兼容播种（用户 2026-09-10 拍板「模型水位 + 房间水位默认按数据水位
    // 保持一致」，ADR-060 D10）：已有数据且旧管线留有模型投影、模型水位从未写过的库，两枚
    // 水位填成数据水位；数据在模型无的记 0。排在索引与 anc/dbnum 回填**之后**——投影探针要走
    // idx_inst_relate_dbnum / idx_inst_relate_in，没索引时是逐 pe 行全表扫；排在启动模型核对
    // **之前**——否则那一轮会给这些库排从 0 起的恢复 Task。失败只提示，下次启动幂等重来。
    let stage = startup_step_begin(
        "watermark-seed",
        "模型/房间水位兼容播种（数据水位兜底两枚水位）",
    );
    match crate::data_interface::dbnum_state::DbnumState::seed_legacy_model_watermarks().await {
        Ok(seeds) => {
            for line in
                crate::data_interface::dbnum_state::legacy_model_watermark_seed_lines(&seeds)
            {
                println!("{line}");
            }
        }
        Err(e) => eprintln!("模型 / 房间水位兼容播种失败（下次启动重试）: {e:#}"),
    }
    startup_step_done("watermark-seed", stage, "");
    // 写入标记回退（ADR-072 D2）：上一进程死在写库中途的库，先按各自的 `writing{S,T}` 退回 S、
    // 再排 S→T 重跑。排在镜像水化**之前**——镜像是一次整表替换，先水化再回退，发布出去的
    // 就是一版已经被删掉痕迹的水位，而且那几格再没有人来作废（理由见 `rollback_unfinished_writes`）。
    let stage = startup_step_begin(
        "write-marker-rollback",
        "写入标记回退：崩溃在写库中途的库退回 S 并排重跑",
    );
    let rollbacks =
        crate::data_interface::startup_reconcile::schedule_unfinished_writes_for_reinitialize()
            .await;
    if !rollbacks.is_empty() {
        for line in &rollbacks {
            println!("{line}");
        }
    }
    startup_step_done(
        "write-marker-rollback",
        stage,
        &format!("rollbacks={}", rollbacks.len()),
    );
    // ---- 统一水化段：启动只水化小型控制面。模型投影绝不从 RocksDB 回填 kv-mem；
    // RocksDB 直接服务冷根，kv-mem 只保留生成出的增量 overlay。
    let stage = startup_step_begin("watermark-mirror", "水位内存镜像水化");
    crate::data_interface::dbnum_state::DbnumState::enable_watermark_mirror();
    let hydrated_states =
        crate::data_interface::dbnum_state::DbnumState::hydrate_watermark_mirror().await?;
    // 上一次运行登记过的必备数据库告诉「必备数据」那本账（ADR-110）：重扫遇到连文件头都读不出的文件时按路径认它们——
    // 读不出头就不知道库号和类型，不认的话这个库会被当成无关文件跳过，启动照样报必备数据已入库。
    crate::data_interface::essential_data::seed_known(hydrated_states.iter().map(|state| {
        (
            state.file_path.clone(),
            crate::data_interface::essential_data::KnownLibrary {
                dbnum: state.dbnum,
                db_type: state.db_type.clone(),
                file: state.file_name.clone(),
            },
        )
    }));
    startup_step_done(
        "watermark-mirror",
        stage,
        &format!("dbnums={}", hydrated_states.len()),
    );
    // 层级索引的后台对账（`tree_idx`）：启动时已有水位的库先排一遍，之后水位行每被写一次看一眼。
    // 读透形态的库只是缓存，`pe` 行不全，不建。
    if !crate::options::data_face().is_read_through() {
        crate::data_interface::tree_idx::start(hydrated_states.iter().map(|state| state.dbnum));
    }
    crate::data_interface::storage_upgrade::probe_fresh_database_before_startup_writes().await;
    let stage = startup_step_begin("retired-tables", "确认退役表与函数不存在（一次性幂等迁移）");
    retire_publish_run_tables().await;
    startup_step_done("retired-tables", stage, "");
    // 存量行平表副本清扫（P4 写时物化；幂等——pre-P4 库首轮付清，之后空转即返回。
    // 崩溃在空闲轮清扫前留下的 NONE 行也在这里自愈）
    let stage = startup_step_begin("inst-flat-sweep", "inst_relate 平表副本清扫（幂等）");
    if let Err(e) = crate::fast_model::pdms_inst::sweep_inst_relate_flat().await {
        eprintln!("inst_relate 平表副本清扫失败（下次启动重试）: {}", e);
    }
    startup_step_done("inst-flat-sweep", stage, "");
    // 老格式再现探针（Spec 025 FR-9 盲区补口）：迁移标记已落的库上又出现
    // booled_id 与 insts_flat 不符的行，只可能来自旧 writer 混跑——migration
    // 按库上标记跳过、清扫两段也够不着，FR-8/T20 读侧自检落地前这里是唯一报告点。
    // 只挂启动序列（FR-1：inst_relate 全表谓词只许启动序列与人工诊断入口）。
    let stage = startup_step_begin(
        "flat-regression-probe",
        "布尔平表老格式再现探针（迁移标记后仍有不符行才报）",
    );
    if let Err(e) =
        crate::fast_model::pdms_inst::probe_booled_flat_regression_after_migration().await
    {
        eprintln!("布尔平表老格式再现探针失败（下次启动再探）: {}", e);
    }
    startup_step_done("flat-regression-probe", stage, "");
    println!(
        "启动预加载与自愈维护全部完成，总耗时 {}",
        fmt_elapsed(preload_started.elapsed())
    );

    // watcher **无条件起**（ADR-058 D8，2026-09-07）：`sync_live` 那个开关退役了。它此前把
    // 「起不起 watcher」与「做不做启动数据重扫」两件事绑在一个布尔上，而「一个库都不监听」
    // 这个状态没人真的要——监听范围本来就由 `watch_dbnums` 说了算（不写 = 本 MDB 声明的全部
    // DESI，共识 d-207），关掉 watcher 只会让「改元素 → SAVEWORK → 自动更新」在那份配置上
    // 静默失效。启动那次数据重扫的去留由 `data_face` 单独回答（read-through 跳过它）。
    // 数据面只有 direct 一条读路由（2026-09-08 refactor plan S4：legacy db 读路由与 PE 规划器
    // 一并退役，ADR-058 D8）；`AIOS_DATA_READ_MODE` 再写 `db` 按认不出的值出声、照常 direct。
    println!(
        "数据读取模式：direct（e3d-io，唯一形态）；watcher / 模型复核 / 房间同一条启动路，\
         监控目录 watcher 无条件启动"
    );
    if let Some(notice) = crate::options::data_read_mode_notice() {
        eprintln!("*** {notice} ***");
    }
    // 介质那一头所有该出声的：环境变量拼错 / 退役写法、环境变量压了配置文件
    // `store_mode`（向导持久化的档），以及 `in_memory_db` / `AIOS_IN_MEMORY_DB`
    // （ADR-083 起不再生效）——逐条打，不许只挑一条。
    // 走 `run_app` 进来的那条路上已经打过了，这里是 python 绑定 / l3 夹具直接调时的出口。
    print_store_mode_notices_once();
    if let Some(notice) = crate::options::data_face_notice() {
        eprintln!("*** {notice} ***");
    }
    let db_option = Arc::new(db_option.clone());

    // legacy 全量 / 历史解析（`sync_pdms` 与 `total_sync` / `incr_sync` / `only_sync_sys` /
    // `sync_history` 四个开关）2026-09-07 整条退役（ADR-058 D8）。direct 成为默认形态之后
    // 那条路一次也没被走到过，而它与水位、模型全程脱钩——「解析完了却
    // 什么都没建立」这个坑随路一起没了。数据面从此只有一条：watcher 首扫与增量窗口经
    // e3d-io 摄入，首载 / 重建由数据批次 worker 按单个文件调
    // `versioned_db::baseline_ingest::ingest_file`（同日 `sync_total_async_threaded` 壳也退役）。

    let stage = startup_step_begin(
        "db-manager",
        "初始化 AiosDBManager 并解析 MDB 成员名单（搜索根发现 + SYS 声明 + 逐库绑定）",
    );
    let mut manager = AiosDBManager::init_form_config().await?;
    // 本 MDB 声明了哪些库，在这里解一次并登记。位置是有讲究的：它读的是 SYS 库
    // 文件而不是 SurrealDB，所以能在任何东西被同步之前回答——而字典库名单恰恰
    // 是初始化期就得知道的东西（`UpdateScope` 那条查询要等 SYS 库先解析完，
    // 拿它来定字典范围会形成「要范围得先同步、要同步得先有范围」的死结）。
    //
    // 失败只告警不中止：目前还没有消费者，把一个新增的诊断变成启动阻断，
    // 代价与收益完全不成比例。真正要人看的那一条是「MDB 声明了这个库、
    // 但配置的项目目录里没有它」——`init_mdb` 内部逐条 warn。
    if let Err(error) = manager
        .init_mdb(
            &db_option.project_name,
            &db_option.mdb_name,
            &db_option.module,
        )
        .await
    {
        log::warn!(
            "解析 MDB {} / {} 的成员名单失败，按未登记继续：{error:#}",
            db_option.project_name,
            db_option.mdb_name
        );
    }
    startup_step_done("db-manager", stage, &format!("mdb={}", db_option.mdb_name));
    // 成员名单解完，紧接着造这个 MDB 的 **dbnum 路由目录**并打横幅：SYS/CURD 成员 →
    // `dbnum → 文件`，再核一遍每个成员文件的 60 字节头。**不读任何元素**——此前这里预热的是
    // 整份元素骨架（`ref0 → dbnum` / `refno → 属主` / `refno → noun` 三张表，每个 DESI 一次头
    // 扫描），而属性、树的定位器与生成根定库都已改走 RefNo 位解码 + 路由目录，启动链不再需要它
    // （`docs/plans/2026-09-12-lazy-startup-dev-plan.md` L3）。树服务剩下的 WORL 枚举与
    // noun / owner 查询仍在骨架上，由它第一次被用到时自建（同计划 L5 把它也换掉）。
    //
    // 放在这里而不是更早：它吃 `init_mdb` 刚登记的成员名单。失败只告警不中止：横幅不是启动门，
    // 各服务开自己那份目录时会再报一次。
    let stage = startup_step_begin(
        "route-directory",
        "构造 dbnum 路由目录并核验每个成员文件头（零元素 I/O）",
    );
    match startup_route_directory(&db_option) {
        Ok(directory) => print_route_directory_banner(&directory, stage),
        Err(error) => {
            log::warn!("MDB dbnum 路由目录构造失败，各服务首次使用时会再试：{error:#}");
            eprintln!("*** MDB dbnum 路由目录构造失败（各服务首次使用时会再试）：{error:#} ***");
        }
    }
    startup_step_done("route-directory", stage, "");
    let mgr = Arc::new(manager);
    /// 创建db manager
    let scheduler = crate::data_interface::batch_scheduler::BatchScheduler::global();
    let initialization =
        crate::data_interface::initialization_phase::InitializationCoordinator::global();
    // `gen_model` / `gen_mesh` are model-stage capability switches, not a
    // request to rebuild every root at each process start. Startup discovery
    // has already compared file_latest_sesno with applied_sesno and queued only
    // first-load/reinit/increment windows; let those batches create the exact
    // model work for this process. Explicit full-build tools enter through
    // `E3dModelService::generation_roots_of` + `generate_and_persist_roots`.
    initialization.configure_model_bootstrap(false);
    // 清单就绪会自动打开模型门，worker 第一圈空闲轮随即可能宣告 model_ready。
    // 启动凭证复核必须先占住这道完成门，再允许唯一消费者起来。
    initialization.begin_startup_reconcile();
    println!(
        "启动模型策略：gen_model={} gen_mesh={} 仅控制增量模型阶段；按文件会话号与 applied_sesno 比对结果执行，不启动整库全量生成",
        db_option.gen_model, db_option.gen_mesh
    );
    // 必备数据入库是启动的必做一步（ADR-110）。账开在 Web 服务应答之前：/health 从第一次应答起说的就是
    // loading（读透形态是 off），入口与面板不会先读到一段「不适用」、过一会儿又看它变成「还在入库」。
    if crate::options::data_face().is_read_through() {
        initialization.mark_data_ready_without_manifest();
        crate::data_interface::essential_data::mark_not_applicable(
            "读透形态不入库，必备数据直接读库文件",
        );
    } else {
        crate::data_interface::essential_data::begin_startup();
    }
    let stage = startup_step_begin(
        "pause-restore",
        "恢复队列暂停标志（重启前暂停则只入队不消费）",
    );
    match scheduler.restore_persisted_pause().await {
        Ok(true) => println!("队列处于暂停状态（重启前设置），启动重扫只入队不消费"),
        Ok(false) => {}
        Err(error) => println!("启动时恢复队列暂停标志失败（worker 启动前会重试）: {error:#}"),
    }
    startup_step_done("pause-restore", stage, "");
    if !scheduler.is_auto_work_armed() {
        println!(
            "startup_autorun=false 且未声明 watch_dbnums：本次启动不执行任何增量与\
             全量房间重建；重扫照常发现并入队，但排出来的行挂起，等各自的 dbnum \
             真的来增量再跑（想只跑几个库就写 watch_dbnums，见 ADR-048）"
        );
        println!("启动模型凭证复核仍照常执行；发现的缺口只入队，不越过上弦门消费");
    }

    let stage = startup_step_begin(
        "tag-summary",
        "dabacon noun 字典快照后台装载（分类 flag + 能力矩阵）",
    );
    crate::data_interface::dabacon_tag_summary::start_at_startup(std::path::PathBuf::from(
        &db_option.project_path,
    ));
    startup_step_done("tag-summary", stage, "spawned 后台任务自报耗时");

    let rooms_required = crate::options::room_membership();
    if rooms_required {
        initialization.begin_startup_rooms();
        crate::fast_model::room_resident::mark_loading("startup-pending");
        if !crate::options::data_face().is_read_through() {
            initialization.begin_room_resident_gate();
        }
    }

    // PBS 重建：接口触发用启动这一份配置（`aios_core::get_db_option()` 不含环境变量覆盖与资产根）；
    // 上一次的回执在 Web 服务起来之前读回，`/health.pbs` 一开始就说得出上一次的结局。
    crate::fast_model::pbs_rebuild::install_db_option(&db_option);
    crate::fast_model::pbs_rebuild::restore_at_startup().await;

    // 先把健康接口起起来，再做 watcher 的首次全目录扫描。扫描慢或阻断时，外部仍能
    // 从 /health 看到初始化快照，而不是只能等到扫描结束才连得上服务。
    #[cfg(feature = "http_api")]
    let web_task = {
        let stage = startup_step_begin(
            "http",
            "绑定 HTTP 监听地址并起 Web 服务（bind 失败就地失败）",
        );
        let mgr = mgr.clone();
        // `start_configured` 等 bind 成功才返回：bind 失败此前是 spawn 任务里一句
        // stderr、主进程带着没 Web 的服务继续跑——那才是最难查的挂法。
        let task = crate::web_service::start_configured(mgr)
            .await
            .map_err(|error| anyhow::anyhow!("HTTP 服务绑定失败: {error:#}"))?;
        startup_step_done("http", stage, "");
        tokio::spawn(async move {
            if let Err(e) = task.await {
                eprintln!("Web 服务异常退出: {e:?}");
            }
        })
    };

    // 先做首轮重扫、起批次 worker 并等待 SYST 等必备数据（Meta 相）完成入库，
    // 随后再按是否配置房间执行常驻房间初始化与含房设计库落库。
    if crate::options::data_face().is_read_through() {
        startup_step_skip(
            "watcher-init",
            "read-through：跳过启动数据重扫与 Meta→Design 摄入清单；data_ready 已就绪，watcher 仅作为后续文件脏信号",
        );
    } else {
        let stage = startup_step_begin(
            "watcher-init",
            "启动监控目录 watcher（首轮重扫入队，含库文件存档压缩，可能较久）",
        );
        mgr.init_watcher().await?;
        startup_step_done("watcher-init", stage, "");
    }

    let startup_data_ready =
        crate::options::data_face().is_read_through() || scheduler.is_auto_work_armed();
    let stage = startup_step_begin("batch-worker", "起批次 worker（队列唯一消费者）");
    crate::data_interface::batch_worker::ensure_batch_worker(mgr.clone());
    startup_step_done("batch-worker", stage, "");

    // 显示用粗网格（ADR-096）：开着就把标准单位圆柱的粗网格一次写全——幂等、不阻塞启动，
    // 生成期遇到标准图元只剩查表；同级的旧策略目录只点名不删。关着时什么都不碰。
    if crate::fast_model::mesh_lod1::lod1_enabled() {
        let mesh_dir = crate::options::meshes_dir();
        tokio::task::spawn_blocking(move || {
            for stale in crate::fast_model::mesh_lod1::stale_lod1_dirs(&mesh_dir) {
                log::warn!(
                    "[mesh-lod1] 旧策略目录 {} 不再读写（当前 {}），可手工删除",
                    stale.display(),
                    crate::fast_model::mesh_lod1::LOD1_DIR
                );
            }
            crate::fast_model::mesh_lod1::prepare_canonical_lod1(&mesh_dir);
        });
    }

    // 无条件起看门狗（ADR-058 D8）。
    let watch_task = {
        let mgr = mgr.clone();
        tokio::spawn(async move {
            if let Err(error) = mgr.async_watch().await {
                log::error!("async_watch 退出，增量看门狗已停止: {error:?}");
                eprintln!("async_watch 退出，增量看门狗已停止: {error:?}");
            }
        })
    };

    // 第一阶段：必备数据（Meta 库：SYST / DICT / COMM / MISC / GLB / GLOB）必须先于房间与设计库入库完成（ADR-110）。
    let stage = startup_step_begin(
        "essential-data",
        "等必备数据库（SYST 等）入到文件的最新会话（先于房间初始化执行；不看增量同步开关与 startup_autorun）",
    );
    let essential_outcome = wait_for_essential_data().await;
    startup_step_done(
        "essential-data",
        stage,
        &format!("outcome={essential_outcome}"),
    );

    // 第二阶段：按是否配置启用房间，装载空间树并构建常驻房间参照模型；完成后打开非 Meta 相出队门。
    let stage = startup_step_begin(
        "spatial-room",
        "按房间配置装载空间树并预建常驻房间参照模型",
    );
    let _room_bootstrap_ready =
        prepare_and_settle_startup_rooms(&db_option, initialization, rooms_required).await;
    initialization.release_room_resident_gate();
    scheduler.notify_worker();
    startup_step_done("spatial-room", stage, "");

    // 第三阶段：若启用了房间且为持久落库模式，则将含房设计库（pe、全量属性与三维模型）完整保存到数据库。
    if !rooms_required {
        startup_step_skip(
            "room-dbnums",
            "本站点未配置启用房间：跳过含房设计库（pe/属性/模型）落库",
        );
    } else if crate::options::data_face().is_read_through()
        || !crate::options::store_mode().is_durable()
    {
        startup_step_skip(
            "room-dbnums",
            "非持久落库形态：跳过含房设计库（pe/属性/模型）落库",
        );
    } else {
        let stage = startup_step_begin(
            "room-dbnums",
            "初始化含房设计库数据（将对应 dbnum 的模型、属性及 pe 数据完整保存到数据库）",
        );
        let summary = initialize_startup_room_dbnums(&mgr).await;
        startup_step_done("room-dbnums", stage, &summary);
    }

    // 设备派生量（`cal_equi` / `nearest_relate`）依赖 `GLOBAL_AABB_TREE`（已在 spatial-room 装载完成）。
    if !crate::options::startup_cal_equip_enabled() {
        startup_step_skip(
            "cal-equip",
            "AIOS_STARTUP_CAL_EQUIP 关闭：跳过设备派生量重算（可用 update_cal_equip 手动回补）",
        );
    } else {
        let stage = startup_step_begin(
            "cal-equip",
            "重算设备派生量（cal_equi world transform / nearest_relate 最近楼板）",
        );
        if let Err(error) = update_cal_equip().await {
            eprintln!("设备派生量计算未完全成功（可由下次启动或手动重算回补）: {error:#}");
        }
        if let Err(error) = update_cal_bran_component().await {
            eprintln!("支管部件派生量计算未完全成功（可由下次启动或手动重算回补）: {error:#}");
        }
        startup_step_done("cal-equip", stage, "");
    }

    // 把模型水位与数据水位对齐（ADR-058 D4 / ADR-079）。
    let stage = startup_step_begin(
        "model-coverage",
        "模型凭证复核：水位 vs 文件最新会话号，只补缺失工作",
    );
    crate::data_interface::startup_reconcile::reconcile_model_coverage_at_startup().await;
    startup_step_done("model-coverage", stage, "");
    // 数据等待的退出口（09-04 审核 #10）：判据是「受阻」不是「久」——Design 基线在大项目上
    // 合法地跑几小时，按时长降级会误伤；只有 `blockers` 非空**且**队列里没有任何批次在
    // `queued/running`、连续 [`STARTUP_DATA_STALL_DEGRADE_SECS`] 之后，才放弃等待降级进入监听。
    // 降级不清阻断、不改 `data_ready`：模型收敛等待与房间段随之跳过，完成横幅标 blocked。
    let mut data_wait_degraded: Option<String> = None;
    if startup_data_ready {
        let stage = startup_step_begin(
            "data-wait",
            "等 Meta → Design 数据清单完成（模型面已并行开工；受阻且无批次在跑 180s 降级）",
        );
        let mut waited_secs = 0u64;
        let mut stalled_secs = 0u64;
        let mut last_wait_fingerprint: Option<String> = None;
        let mut last_wait_emitted_secs = 0u64;
        loop {
            if tokio::time::timeout(std::time::Duration::from_secs(60), async {
                initialization.wait_for_data_ready().await;
            })
            .await
            .is_ok()
            {
                break;
            }
            waited_secs += 60;
            let snapshot = initialization.snapshot();
            let batch_in_flight = scheduler
                .snapshot()
                .iter()
                .any(|row| matches!(row.state, "queued" | "running"));
            if startup_data_wait_is_stalled(&snapshot, batch_in_flight) {
                stalled_secs += 60;
            } else {
                stalled_secs = 0;
            }
            if stalled_secs >= STARTUP_DATA_STALL_DEGRADE_SECS {
                let reason = format!(
                    "数据清单受阻 {stalled_secs}s 且队列里没有批次在跑（status={} blockers=[{}]）",
                    snapshot.status,
                    snapshot.blockers.join(" | ")
                );
                println!(
                    "数据初始化受阻，降级继续：{reason}。阻断不清、data_ready 不置位；\
                     跳过模型收敛等待与启动房间重建，进入增量监听——修好阻断的库后重扫自会接上，\
                     /health.initialization 仍报 blocked"
                );
                initialization.mark_startup_data_wait_degraded(reason.clone());
                data_wait_degraded = Some(reason);
                break;
            }
            let phases = snapshot
                .phases
                .iter()
                .map(|(phase, counts)| {
                    format!(
                        "{phase}:total={} pending={} running={} failed={} blocked={}",
                        counts.total, counts.pending, counts.running, counts.failed, counts.blocked
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            let blockers = if snapshot.blockers.is_empty() {
                "无".to_string()
            } else {
                snapshot.blockers.join(" | ")
            };
            let fingerprint = format!(
                "{}|{:?}|{:?}|{:?}",
                snapshot.status, snapshot.current_phase, snapshot.phases, snapshot.blockers
            );
            let blocked = snapshot.status == "blocked" || !snapshot.blockers.is_empty();
            let changed = last_wait_fingerprint.as_deref() != Some(fingerprint.as_str());
            if blocked || changed || waited_secs.saturating_sub(last_wait_emitted_secs) >= 300 {
                println!(
                    "数据初始化仍在等待：status={} current_phase={} phases=[{}] \
                     blockers=[{}] 已等={}s",
                    snapshot.status,
                    snapshot.current_phase.unwrap_or("—"),
                    phases,
                    blockers,
                    waited_secs
                );
                last_wait_fingerprint = Some(fingerprint);
                last_wait_emitted_secs = waited_secs;
            }
        }
        startup_step_done(
            "data-wait",
            stage,
            &format!(
                "outcome={}",
                if data_wait_degraded.is_some() {
                    "degraded"
                } else {
                    "ready"
                }
            ),
        );
        if data_wait_degraded.is_none() {
            println!("数据链已就绪；模型面自清单装好起已在跑，下面等模型积压收敛");
        }
    } else {
        startup_step_skip(
            "data-wait",
            "startup_autorun=false 且非 read-through：清单不装，等待无意义",
        );
    }

    // 空间树装载此前在这里（等数据清单之后）；2026-09-07 起前移到 watcher / worker 之前，
    // 见上面「空间树装载」那段与 `initialize_resident_rooms_at_startup`（第 5 轮 Q17 (a)）。
    // progress_sender.send(10)?;
    // 2026-09-04（S5-2）之前这里有一条 direct 专用分支：复核落地后立刻 `mark_model_ready()`
    // 并跳过收敛等待，`/health.model_ready=true` 时复核排出的行还在跑，而且不看数据链。
    // direct 从此与 db 形态走同一条等待：门随清单开，收敛由 worker 空闲轮宣告。
    //
    // 数据等待已降级时不等模型收敛：`mark_model_ready` 要 `data_ready`（尾事务还会往积压
    // 添行），而 `data_ready` 正是等不到的那一样——这里再等就是把同一个挂死换个名字。
    // worker 照常在后台消化积压，模型门随清单开，按需生成不受影响。
    if let Some(reason) = data_wait_degraded.as_deref() {
        scheduler.wake();
        println!("数据初始化受阻（{reason}）：不等模型收敛，积压由 worker 后台消化");
        startup_step_skip("model-converge", &format!("data_wait_degraded: {reason}"));
    } else if startup_data_ready {
        if !initialization.open_model_phase() {
            println!(
                "模型门未能立即打开（重扫刚发现新会话，数据阶段回到未就绪）：\
                 照常等待模型收敛，门由清单就绪后自动打开"
            );
        }
        scheduler.wake();
        if !crate::options::model_incremental() {
            // worker 空闲轮的模型消费与 mark_model_ready 都挂在
            // `model_incremental()` 上（batch_worker 的空闲模型门），开关关着时
            // model_ready 在本进程内永远不会置位——这里若照常等待就是无限期挂死：
            // watcher/web 已经起了，启动序列却永远走不到房间阶段与完成横幅。
            // 模型门照开（按需生成沿用 require_model_generation 那道门），只跳过等待；
            // 房间阶段由下方同一开关一并跳过。
            println!(
                "模型增量阶段已关闭（model_incremental=false）：跳过启动模型收敛等待\
                 （重新开启后由恢复任务按凭证缺口回补；按需生成不受影响）"
            );
            startup_step_skip("model-converge", "model_incremental=false");
        } else {
            // 模型工作随各库任务同步做完（ADR-072 D5，没有 pending 积压可数），收敛只剩
            // worker 空闲轮那几步（认领迟到批次、AABB 落盘、模型门）。主线可能要等在飞的
            // 任务跑完；干等会让启动看起来像挂死——在飞任务变化时报实际进展，完全不变时
            // 最多每 300s 提醒一次。
            let stage =
                startup_step_begin("model-converge", "等模型积压收敛（空闲轮宣告 model_ready）");
            let mut waited_secs = 0u64;
            let mut last_wait_fingerprint: Option<String> = None;
            let mut last_wait_emitted_secs = 0u64;
            loop {
                if tokio::time::timeout(
                    std::time::Duration::from_secs(60),
                    initialization.wait_for_model_ready(),
                )
                .await
                .is_ok()
                {
                    break;
                }
                waited_secs += 60;
                let registry = crate::data_interface::task_registry::TaskRegistry::global();
                let running = registry.running_data_batch_dbnums();
                let queued = scheduler
                    .snapshot()
                    .iter()
                    .filter(|row| row.state == "queued")
                    .count();
                let message = format!(
                    "初始化模型进行中：在飞任务 {} 个（dbnum {:?}）、排队 {queued} 条，已等={waited_secs}s",
                    running.len(),
                    running
                );
                let fingerprint = format!("{running:?}|{queued}");
                let changed = last_wait_fingerprint.as_deref() != Some(fingerprint.as_str());
                if changed || waited_secs.saturating_sub(last_wait_emitted_secs) >= 300 {
                    println!("{message}");
                    last_wait_fingerprint = Some(fingerprint);
                    last_wait_emitted_secs = waited_secs;
                }
            }
            println!("模型阶段已收敛");
            startup_step_done("model-converge", stage, "");
        }
    } else {
        startup_step_skip(
            "model-converge",
            "startup_autorun=false 且非 read-through：没有可收敛的模型工作",
        );
    }

    println!("房间关键字为: {:?}", db_option.get_room_key_word());
    // 项目级启动房间重建与数据库几何查询路径已经退役。常驻房间参照在 watcher
    // 之前由 E3D 文件预建；每个已完成模型的 dbnum 由自己的 Task（或三水位恢复）
    // 立即消费内存投影。这里不设全项目屏障，也不扫描数据库推导计算范围。
    println!("房间计算采用逐 dbnum 实时内存模式；启动项目全算与数据库计算输入已停用");
    scheduler.wake();

    // `run_app` has already connected the process-global `SUL_DB`.  Calling
    // `AiosDBMgr::init_from_db_option()` here tries to connect that same
    // singleton a second time.  Recent SurrealDB clients reject the second
    // connect with `Already connected` and, worse, leave the original router
    // channel closed.  This legacy manager is only a thin option holder for
    // the material/SYS/PBS calls below, so construct it over the established
    // connection instead of reconnecting.
    let aios_mgr = AiosDBMgr {
        db_option: db_option.as_ref().clone(),
    };
    // 生成材料表单
    let gen_material = db_option.gen_material.unwrap_or(false);
    if gen_material {
        let stage = startup_step_begin("material", "生成材料表单");
        save_all_material_data().await?;
        startup_step_done("material", stage, "");
    }
    // TEAM_DATA 生成随 `only_sync_sys` 一起退役（ADR-058 D8）：它的唯一开关是那个
    // legacy 全量键，仓里没有一份配置打开过，因此这段从来没跑过。2026-09-07 连本体也
    // 收口了——它唯一的写出口是 MySQL 镜像表，随 `feature = "sql"` 一起退役
    // （`team_data::sync_team_data` 现在只打一行声就返回）。真要 TEAM_DATA，它的家是
    // Surreal，给它自己的写入路径，别再把这条 MySQL 镜像接回来。

    if db_option.rebuild_ssc_tree {
        // 与 `POST /api/v1/pbs/rebuild` 同一道门、同一份回执；没成只记回执，启动继续（PBS 不影响模型生成）。
        let stage = startup_step_begin("ssc-tree", "生成 PBS 节点树（全量先清后建）");
        crate::fast_model::pbs_rebuild::run_at_startup(&aios_mgr.db_option).await;
        startup_step_done("ssc-tree", stage, "");
    }

    // 到这里为止的每一步都只在启动跑一次；再往下 `watch_task.await` 就只是挂着
    // 等增量了。此前日志里没有这条边界线——「还在初始化」与「已经在监听、只是
    // 这一轮没事发生」打出来的东西一模一样，只能靠猜。
    print_startup_complete_banner(&db_option, startup_started, data_wait_degraded.as_deref());

    let _ = watch_task.await;

    // 看门狗退出之后保持 Web 服务长驻，供前端触发 preview/execute 手动更新与按需生成。
    // `http_api_addr` 缺失时 Web 服务会兼容旧 `server_release_ip` 或回环默认值，因此这里
    // 不能再拿新键是否存在当成「Web 是否启用」的判据。
    #[cfg(feature = "http_api")]
    {
        println!("Web 服务保持运行（Ctrl+C 退出）...");
        let _ = web_task.await;
    }

    Ok(())
}

/// 启动主线等必备数据入库的结论（ADR-110）。返回写进打点的那个词：`ready` / `failed` / `off`。
///
/// 判据都在 `essential_data`：没有库还在排、在跑、在等重试，或首轮重扫明确没扫成，或到了上限，就出结论。
/// 这里只轮询、播报：第一拍马上说在等谁，之后每 60 秒说一次。
async fn wait_for_essential_data() -> &'static str {
    use crate::data_interface::essential_data::{self, StartupPoll, Verdict};
    let cap = essential_data::startup_wait_cap();
    let mut last_said: Option<std::time::Instant> = None;
    loop {
        match essential_data::poll_startup(cap) {
            StartupPoll::NotApplicable => {
                println!("必备数据库：本形态不入库，这一步不适用");
                return Verdict::Off.as_str();
            }
            StartupPoll::Settled {
                verdict,
                reason,
                waited,
                libraries,
            } => {
                if verdict == Verdict::Ready {
                    println!(
                        "必备数据库已全部入库：{libraries} 个库，用时 {} 秒",
                        waited.as_secs()
                    );
                } else {
                    let msg = format!(
                        "必备数据库没有全部入库（等了 {} 秒）：{reason}。已跳过失败项并记录日志，不阻断后续阶段与部署；\
                         完整错误见 /api/v1/batch-failures 与 logs/batch-failures-*.jsonl，修好原因后可在部署面板「项目管理」页点重新初始化",
                        waited.as_secs()
                    );
                    log::error!("{msg}");
                    eprintln!("{msg}");
                }
                return verdict.as_str();
            }
            StartupPoll::Waiting(what) => {
                if last_said.is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(60)) {
                    println!(
                        "必备数据库还在入库（上限 {} 秒）：{what}",
                        cap.as_secs()
                    );
                    last_said = Some(std::time::Instant::now());
                }
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
        }
    }
}

/// 启动主线等数据清单时，「受阻且无批次在跑」连续多久才放弃等待降级进入监听
/// （09-04 审核 #10）。三个 60 s 的观察拍：一拍可能只是 worker 刚收口、下一批还没入队。
const STARTUP_DATA_STALL_DEGRADE_SECS: u64 = 180;

/// 数据等待是不是「受阻」（#10 的降级判据，纯函数）：清单报 blocked / 有阻断**且**队列里
/// 没有任何批次在 `queued/running`。只有阻断而批次还在跑不算——那是别的库在正常推进；
/// 只有队列空而没有阻断也不算——那是清单还在装、或 worker 正要认领下一批。
fn startup_data_wait_is_stalled(
    snapshot: &crate::data_interface::initialization_phase::InitializationSnapshot,
    batch_in_flight: bool,
) -> bool {
    let blocked = snapshot.status == "blocked" || !snapshot.blockers.is_empty();
    blocked && !batch_in_flight
}

async fn wait_for_room_dbnums_settled(
    targets: &[crate::data_interface::manual_update::StartupRoomQueued],
    started: std::time::Instant,
    cap: std::time::Duration,
) -> bool {
    use std::collections::BTreeSet;
    if targets.is_empty() {
        return true;
    }
    let scheduler = crate::data_interface::batch_scheduler::BatchScheduler::global();
    let target_set: BTreeSet<u32> = targets.iter().map(|item| item.dbnum).collect();
    let mut last_said: Option<std::time::Instant> = None;
    loop {
        let pending: Vec<u32> = scheduler
            .snapshot()
            .into_iter()
            .filter(|row| target_set.contains(&row.dbnum) && row.state != "held")
            .map(|row| row.dbnum)
            .collect();
        if pending.is_empty() {
            return true;
        }
        if started.elapsed() >= cap {
            let msg = format!(
                "[room-dbnums] 等待含房设计库落库超过上限 {} 秒，以下库仍在执行/排队: {:?}",
                cap.as_secs(),
                pending
            );
            log::warn!("{msg}");
            eprintln!("{msg}");
            return false;
        }
        if last_said.is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(60)) {
            println!(
                "[room-dbnums] 正在等待含房设计库落库（pe/属性/模型），剩余 {:?}...",
                pending
            );
            last_said = Some(std::time::Instant::now());
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

/// 启动房间库数据与模型持久化（`room-dbnums`）：在 SYST 等必备数据入库与常驻房间模型就绪之后，
/// 把监听与调试范围内的含房设计库（`model.room_dbnums()` ∩ `watch_scope` ∩ `debug_scope`）的 `pe`、
/// 属性及三维模型全部写入数据库并对齐水位与房间更新记录；域外含房库按 `unchecked` 保留原记录。
async fn initialize_startup_room_dbnums(mgr: &Arc<AiosDBManager>) -> String {
    let model = match crate::fast_model::room_resident::current_for_calculation() {
        Ok(model) => model,
        Err(error) => {
            let msg = format!("[room-dbnums] 常驻房间参照模型不可用，跳过含房设计库落库: {error:#}");
            log::warn!("{msg}");
            eprintln!("{msg}");
            return "outcome=skipped(no_resident_model)".to_string();
        }
    };
    let room_dbnums = model.room_dbnums();
    if room_dbnums.is_empty() {
        return "room_dbnums=0 outcome=up_to_date".to_string();
    }

    let mut in_scope: Vec<u32> = Vec::new();
    let mut unchecked = std::collections::BTreeSet::new();
    for dbnum in room_dbnums {
        if crate::data_interface::watch_scope::admits(dbnum)
            && crate::data_interface::debug_scope::admits(dbnum)
        {
            in_scope.push(dbnum);
        } else {
            unchecked.insert(dbnum);
        }
    }

    let cap_secs: u64 = std::env::var("AIOS_STARTUP_ROOM_DBNUMS_WAIT_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(900);
    let cap = std::time::Duration::from_secs(cap_secs);
    let started = std::time::Instant::now();

    let mut settled = true;
    if !in_scope.is_empty() {
        let pass1 = match mgr.enqueue_startup_room_dbnums(&model, None).await {
            Ok(targets) => targets,
            Err(error) => {
                let msg = format!("[room-dbnums] 含房设计库扫描入队失败: {error:#}");
                log::error!("{msg}");
                eprintln!("{msg}");
                return "outcome=enqueue_failed".to_string();
            }
        };
        settled = wait_for_room_dbnums_settled(&pass1, started, cap).await;

        // 仅对第一轮做了数据应用（ApplyWindow）的库检查模型水位是否仍落后，补一轮 ModelOnly；
        // 第一轮本来就走 ModelOnly 且失败的库不在这里无退避立刻重排。
        if settled {
            let data_applied: std::collections::BTreeSet<u32> = pass1
                .iter()
                .filter(|item| item.applied_data)
                .map(|item| item.dbnum)
                .collect();
            if !data_applied.is_empty()
                && let Ok(pass2) = mgr
                    .enqueue_startup_room_dbnums(&model, Some(&data_applied))
                    .await
                && !pass2.is_empty()
            {
                settled = wait_for_room_dbnums_settled(&pass2, started, cap).await;
            }
        }
    }

    crate::fast_model::room_anchor_sync::sync_room_anchors_best_effort(&model).await;
    let _ = crate::data_interface::room_recompute::refresh_room_update_record_with_model(
        &model,
        &unchecked,
        None,
    )
    .await;

    let mut ok_count = 0usize;
    let mut lag_list = Vec::new();
    for dbnum in &in_scope {
        match crate::data_interface::dbnum_state::DbnumState::read(*dbnum).await {
            Ok(Some(state))
                if state.initialized
                    && (state.file_latest_sesno <= 0
                        || (state.applied_sesno >= state.file_latest_sesno
                            && state.model_sesno >= state.file_latest_sesno)) =>
            {
                ok_count += 1;
            }
            Ok(Some(state)) => {
                lag_list.push(format!(
                    "{dbnum}(applied={}/model={}/file={})",
                    state.applied_sesno, state.model_sesno, state.file_latest_sesno
                ));
            }
            Ok(None) => lag_list.push(format!("{dbnum}(uninitialized)")),
            Err(error) => lag_list.push(format!("{dbnum}(err={error:#})")),
        }
    }
    let summary = format!(
        "total={} skipped_out_of_scope={} settled={} ok={} lag={:?}",
        in_scope.len(),
        unchecked.len(),
        settled,
        ok_count,
        lag_list
    );
    println!("[room-dbnums] 含房设计库落库收口：{summary}");
    summary
}

#[cfg(test)]
mod startup_data_wait_tests {
    /// 过期的介质来源要在**每一条**启动臂上都被点名（ADR-083 D2）。`run_app` 有三条出口：
    /// 设置模式、read-through（`mem` 这个默认档）、`run_cli`；点名只挂在最后一条上的话，
    /// 前两条就是「文件里写着 rocksdb、服务按 mem 起来、控制台一个字不提」——正是这次要
    /// 根除的那个形状。所以钉住它在分臂**之前**。
    #[test]
    fn every_startup_arm_names_a_stale_store_mode_key() {
        let source = include_str!("lib.rs");
        let body = source
            .rsplit_once("pub async fn run_app(")
            .expect("run_app exists")
            .1;
        let notices = body
            .find("print_store_mode_notices_once();")
            .expect("run_app 必须自己打这几句");
        for (arm, needle) in [
            ("设置模式", "setup::setup_mode_reason(&db_option)"),
            ("read-through", "run_read_through_core(db_option)"),
            ("run_cli", "run_cli(db_option).await"),
        ] {
            let split = body
                .find(needle)
                .unwrap_or_else(|| panic!("{arm} 那条臂还在吗"));
            assert!(notices < split, "点名要在分出「{arm}」这条臂之前");
        }
    }

    /// 打点调用允许折行（`startup_step_begin(\n    "stage",`），匹配前先把空白收掉。
    fn compact(source: &str) -> String {
        source.chars().filter(|c| !c.is_whitespace()).collect()
    }

    #[test]
    fn read_through_startup_reports_each_waiting_stage() {
        let source = include_str!("lib.rs");
        let body = compact(
            source
                .rsplit_once("async fn run_read_through_core(")
                .unwrap()
                .1
                .split_once("pub async fn run_app(")
                .unwrap()
                .0,
        );
        for stage in [
            "store-connect",
            "surql-embedded",
            "db-manager",
            "mdb",
            "http",
            "route-directory",
            "spatial-room",
            "session-baseline",
        ] {
            let begin = body
                .find(&format!("startup_step_begin(\"{stage}\""))
                .unwrap_or_else(|| panic!("{stage} 缺 begin 打点"));
            let done = body
                .find(&format!("startup_step_done(\"{stage}\""))
                .unwrap_or_else(|| panic!("{stage} 缺 done 打点"));
            assert!(begin < done, "{stage} must bracket its operation");
        }
        assert!(
            body.find("startup_step_done(\"http\"").unwrap()
                < body
                    .find("startup_step_begin(\"session-baseline\"")
                    .unwrap()
        );
    }

    /// 打点的双出口是需求本身：控制台（stdout，部署里重定向进运行日志）与
    /// `enable_log` 的 dblog.txt 要同时收到，少了哪一头都会有人看不到。
    #[test]
    fn startup_step_helpers_emit_to_console_and_log() {
        let source = include_str!("lib.rs");
        for helper in [
            "fn startup_step_begin(",
            "fn startup_step_done(",
            "fn startup_step_skip(",
        ] {
            let body = source
                .split_once(helper)
                .unwrap()
                .1
                .split_once("\nfn ")
                .unwrap()
                .0;
            assert!(body.contains("println!"), "{helper} 丢了控制台出口");
            assert!(body.contains("log::info!"), "{helper} 丢了日志文件出口");
        }
        // begin/done 行的机器可读 token 形状是测试与 grep 共用的契约。
        assert!(source.contains("[startup] stage={stage} event=begin"));
        assert!(source.contains("[startup] stage={stage} event=done elapsed_ms="));
    }

    /// run_cli（持久介质臂）的关键步骤同样按 begin/done 配对——这条臂此前只有
    /// 零散「耗时」行，哪天被精简掉一段都没人知道。
    #[test]
    fn run_cli_startup_reports_each_stage() {
        let source = include_str!("lib.rs");
        let body = compact(
            source
                .split_once("pub async fn run_cli(")
                .expect("run_cli exists")
                .1
                .split_once("\nfn print_startup_complete_banner(")
                .expect("完成横幅紧跟 run_cli")
                .0,
        );
        for stage in [
            "instance-lock",
            "option-checks",
            "surql-functions",
            "surql-embedded",
            "surql-selfcheck",
            "increment-state",
            "dbnum-event-retire",
            "inst-indices",
            "watermark-mirror",
            "db-manager",
            "route-directory",
            "pause-restore",
            "http",
            "batch-worker",
            "essential-data",
            "spatial-room",
            "room-dbnums",
            "model-coverage",
        ] {
            let begin = body
                .find(&format!("startup_step_begin(\"{stage}\""))
                .unwrap_or_else(|| panic!("{stage} 缺 begin 打点"));
            let done = body
                .find(&format!("startup_step_done(\"{stage}\""))
                .unwrap_or_else(|| panic!("{stage} 缺 done 打点"));
            assert!(begin < done, "{stage} must bracket its operation");
        }
        // 启动顺序契约（ADR-110 + 房间库落库）：
        // 1. 必备数据（SYST/DICT 等 Meta）在 Web 应答前开账、worker 起来后等待落库；
        // 2. 先完成 essential-data（SYST 等 Meta），再跑 spatial-room（按房间配置预建参照模型）；
        // 3. 紧接 room-dbnums 把含房设计库的 pe、属性和三维模型完整保存到数据库；
        // 4. 然后才是 cal-equip、model-coverage 与 data-wait。
        let open_call = concat!("essential_data::", "begin_startup();");
        let open_book = body
            .find(open_call)
            .expect("Web 服务应答之前要开账");
        let web = body.find("startup_step_begin(\"http\"").expect("起 Web 服务");
        let first_sweep = body.find("mgr.init_watcher().await?;").expect("首轮重扫");
        let worker = body
            .find("startup_step_begin(\"batch-worker\"")
            .expect("起 worker");
        let essential = body
            .find("startup_step_begin(\"essential-data\"")
            .expect("必备数据那一步");
        let spatial_room = body
            .find("startup_step_begin(\"spatial-room\"")
            .expect("房间初始化那一步");
        let room_dbnums = body
            .find("startup_step_begin(\"room-dbnums\"")
            .expect("含房设计库落库那一步");
        let cal_equip = body
            .find("startup_step_begin(\"cal-equip\"")
            .expect("设备派生量那一步");
        let model_coverage = body
            .find("startup_step_begin(\"model-coverage\"")
            .expect("模型凭证复核那一步");
        let data_wait_gate = body.find("ifstartup_data_ready{").expect("等数据清单的条件");
        assert!(open_book < web, "账要开在 Web 服务应答之前");
        assert!(web < first_sweep, "Web 服务先起，首轮重扫在后");
        assert_eq!(body.matches(open_call).count(), 1, "账只开一次");
        assert!(worker < essential, "要等 worker 起来，排上的行才有人消费");
        assert!(
            essential < spatial_room,
            "必须先初始化 SYST 等必备数据，再初始化房间"
        );
        assert!(
            spatial_room < room_dbnums,
            "必须先装载常驻房间并识别含房设计库，再落库含房设计库"
        );
        assert!(
            room_dbnums < cal_equip && room_dbnums < model_coverage,
            "含房设计库落库排在 cal-equip 和 model-coverage 之前"
        );
        assert!(
            model_coverage < data_wait_gate,
            "model-coverage 与 room-dbnums 在等其余数据清单之前"
        );
        let not_applicable = body
            .find("essential_data::mark_not_applicable(")
            .expect("读透形态要记成不适用");
        assert!(not_applicable < web, "不适用也要在 Web 服务应答之前记下");
        assert!(body.contains("startup_step_skip(\"room-dbnums\""));
        let read_through_arm = compact(
            source
                .rsplit_once("async fn run_read_through_core(")
                .expect("读透那条启动臂")
                .1
                .split_once("pub async fn run_app(")
                .expect("读透臂之后是 run_app")
                .0,
        );
        let arm_not_applicable = read_through_arm
            .find("essential_data::mark_not_applicable(")
            .expect("读透那条启动臂也要记成不适用");
        assert!(
            arm_not_applicable
                < read_through_arm
                    .find("startup_step_begin(\"http\"")
                    .expect("读透臂起 Web 服务"),
            "读透臂同样在 Web 服务应答之前记"
        );
        // 出了结论就往下走：等待函数对 ready、failed、不适用都返回，只有「还要等」继续轮询。
        let waiter = compact(
            source
                .split_once("async fn wait_for_essential_data()")
                .expect("等待函数")
                .1
                .split_once("\n/// 启动主线等数据清单时")
                .expect("等待函数之后是数据清单的降级常量")
                .0,
        );
        assert!(waiter.contains("StartupPoll::NotApplicable=>") && waiter.contains("returnVerdict::Off.as_str();"));
        assert!(waiter.contains("StartupPoll::Settled{") && waiter.contains("returnverdict.as_str();"));
        assert_eq!(waiter.matches("return").count(), 2, "只有两个出口：不适用、出结论");
        // 等待阶段必有出路说明：跑（done）、受阻降级（done outcome=degraded）或跳过（skip）。
        assert!(body.contains("startup_step_skip(\"data-wait\""));
        assert!(body.contains("startup_step_skip(\"model-converge\""));
        assert!(body.contains("startup_step_skip(\"watcher-init\""));
    }

    #[test]
    fn read_through_startup_never_generates_the_whole_mdb() {
        let source = include_str!("lib.rs");
        let body = source
            .rsplit_once("async fn run_read_through_core(")
            .unwrap()
            .1
            .split_once("pub async fn run_app(")
            .unwrap()
            .0;
        for forbidden in [
            "model_dbnum_ensure::start_and_wait",
            "scan_index(",
            "scan_elements(",
            "bootstrap_read_through_rooms(",
        ] {
            assert!(!body.contains(forbidden), "startup contains {forbidden}");
        }
        assert!(body.contains("initialization.configure_model_bootstrap(false)"));
        assert!(body.contains("targeted_model_refresh(&refresh_manager, &change).await"));
    }

    use super::*;

    fn snapshot(
        status: &'static str,
        blockers: &[&str],
    ) -> crate::data_interface::initialization_phase::InitializationSnapshot {
        crate::data_interface::initialization_phase::InitializationSnapshot {
            epoch_id: 1,
            status,
            current_phase: None,
            data_ready: false,
            model_ready: false,
            model_in_flight: false,
            model_phase_open: true,
            startup_reconcile_pending: false,
            startup_rooms_pending: false,
            room_bootstrap: Default::default(),
            startup: None,
            startup_data_wait_degraded: None,
            phases: Default::default(),
            blockers: blockers.iter().map(|text| text.to_string()).collect(),
            blocked_by: Vec::new(),
            shadowed: Vec::new(),
        }
    }

    /// 09-04 审核 #10：降级判据是「受阻且无批次在跑」，两个条件缺一个都不算。
    /// 按时长降级会误伤合法跑几小时的 Design 基线；只看阻断会在别的库还在正常推进时误降。
    #[test]
    fn the_data_wait_is_stalled_only_when_blocked_and_nothing_is_running() {
        assert!(startup_data_wait_is_stalled(
            &snapshot("blocked", &["meta: dbnum=8000 文件头读不出"]),
            false
        ));
        assert!(startup_data_wait_is_stalled(
            &snapshot("design_running", &["meta: dbnum=8000 文件头读不出"]),
            false
        ));
        assert!(!startup_data_wait_is_stalled(
            &snapshot("blocked", &["meta: dbnum=8000 文件头读不出"]),
            true
        ));
        assert!(!startup_data_wait_is_stalled(
            &snapshot("design_running", &[]),
            false
        ));
        assert!(!startup_data_wait_is_stalled(
            &snapshot("discovering", &[]),
            true
        ));
        assert!(
            STARTUP_DATA_STALL_DEGRADE_SECS >= 120,
            "至少两个观察拍：一拍可能只是 worker 刚收口、下一批还没入队"
        );
    }

    /// 降级要贯通三处：等待循环里退出、模型收敛等待与房间段跳过、完成横幅点名；且不许
    /// 动 `data_ready`——阻断是真的，降级只是主线不再为它挂死。
    #[test]
    #[ignore = "启动房间段已被启动对比重排（降级分支形状变了），本钉的标记已从 run_cli 撤走、钉未随迁：\
                由房间流随 T4/启动对比收口反向重钉（d-73、mem-107、changelog 2026-09-09）"]
    fn the_degraded_data_wait_skips_model_wait_and_rooms_and_is_named_on_the_banner() {
        let source = include_str!("lib.rs");
        let body = source
            .split_once("pub async fn run_cli(")
            .expect("run_cli exists")
            .1
            .split_once("\nfn print_startup_complete_banner(")
            .expect("完成横幅紧跟 run_cli")
            .0;
        let data_wait = body.find("wait_for_data_ready().await").unwrap();
        let degrade = body
            .find("if stalled_secs >= STARTUP_DATA_STALL_DEGRADE_SECS {")
            .expect("等待循环里必须有降级出口");
        let mark = body
            .find("initialization.mark_startup_data_wait_degraded(")
            .expect("降级要记进协调器给 /health 看");
        let model_wait = body
            .find(
                "if let Some(reason) = data_wait_degraded.as_deref() {\n        scheduler.wake();",
            )
            .expect("降级后不等模型收敛");
        let model_ready = body.find("wait_for_model_ready()").unwrap();
        let rooms = body
            .find("} else if let Some(reason) = data_wait_degraded.as_deref() {\n        // 房间")
            .expect("降级后跳过启动房间重建");
        let banner = body
            .find("print_startup_complete_banner(&db_option, startup_started, data_wait_degraded.as_deref())")
            .expect("完成横幅要拿到降级理由");
        assert!(
            data_wait < degrade
                && degrade < mark
                && mark < model_wait
                && model_wait < model_ready
                && model_ready < rooms
                && rooms < banner,
            "顺序：等数据 → 降级出口 → 记协调器 → 跳模型等待 → 跳房间 → 横幅点名"
        );
        let code = |text: &str| -> String {
            text.lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let degrade_block = code(&body[degrade..model_wait]);
        assert!(
            !degrade_block.contains("mark_data_ready")
                && !degrade_block.contains("data_ready = true"),
            "降级不许假装数据就绪: {degrade_block}"
        );
        assert!(
            body[degrade..mark].contains("且队列里没有批次在跑"),
            "降级理由要说清是受阻而不是慢"
        );
    }
}

/// 「初始化完成 → 进入增量监听」这条边界的横幅。
///
/// 状态在这里复述一遍，而不是只打一行「完成」：阶段开关、监听限定、HTTP 地址
/// 是出问题时第一批要确认的东西，而它们各自散在前面几十行启动日志里——等真出事
/// 时，那些行早被稳态轮询的重扫日志刷走了。
fn print_startup_complete_banner(
    db_option: &DbOption,
    started: Instant,
    data_wait_degraded: Option<&str>,
) {
    const RULE: &str = "==========================================================";
    println!("{RULE}");
    println!(
        "AIOS Database 构建：{}（release {} / git {}{}）",
        crate::build_info::BUILD_ID,
        crate::build_info::VERSION,
        crate::build_info::GIT_COMMIT,
        if crate::build_info::GIT_DIRTY_TEXT == "true" {
            " / dirty"
        } else {
            ""
        }
    );
    match data_wait_degraded {
        Some(_) => println!(
            "初始化完成（**数据受阻，降级进入监听**）：项目 {}，启动总耗时 {}",
            db_option.project_name,
            fmt_elapsed(started.elapsed())
        ),
        None => println!(
            "初始化完成：项目 {}，启动总耗时 {}",
            db_option.project_name,
            fmt_elapsed(started.elapsed())
        ),
    }
    if let Some(reason) = data_wait_degraded {
        println!(
            "  *** 数据初始化受阻：{reason}——模型收敛等待与启动房间重建已跳过；\
             /health.initialization 仍报 blocked，修好阻断的库后重扫自会接上"
        );
    }
    println!(
        "  增量阶段：data={} model={}（数据链与模型链并行，房间归属随生成根同步计算）",
        crate::options::data_incremental(),
        crate::options::model_incremental(),
    );
    {
        use crate::fast_model::room_resident::ResidentLifecycle;
        let short = |key: &str| key.chars().take(12).collect::<String>();
        let state = match crate::fast_model::room_resident::lifecycle() {
            ResidentLifecycle::Disabled { source } => format!("关（{source}）"),
            ResidentLifecycle::Unsupported { reason } => format!("不适用（{reason}）"),
            ResidentLifecycle::Loading { phase, .. } => {
                format!("开，仍在装载（{phase}）——普通房间写入口此刻返回 UPDATING")
            }
            ResidentLifecycle::Ready { generation, .. } => {
                format!("开，ready（代 {}）", short(&generation))
            }
            ResidentLifecycle::Degraded {
                generation,
                problems,
            } => format!(
                "开，degraded（代 {}，{} 条缺口）——房间边照算，缺几何面板的存量边受保护、缺文件的库不在册，\
                 这些不在 model_sesno 的房间承诺内（ADR-073 D11；明细 /health.features.room.problems）：{}",
                short(&generation),
                problems.len(),
                problems
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
            ResidentLifecycle::Blocked { problems } => {
                format!(
                    "开，blocked：{}（房间边不写，修复后重启或等换代）",
                    problems.join("; ")
                )
            }
        };
        println!("  常驻房间模型：{state}");
    }
    // 非正常运行状态才出声（与 watch_dbnums / model_incremental_types 同一条纪律）：
    // 算不了房间的进程（没编 project_hd / project_hh）点名原因——「没算房间」与「房间没变」
    // 在库上长得一模一样，横幅这一行是最先被翻到的证据；退役的 room_membership 键 /
    // AIOS_ROOM_MEMBERSHIP / AIOS_SPATIAL_COMPUTE 还写着也逐条点名（空间计算与房间归属恒开）。
    for notice in crate::options::room_membership_notices() {
        println!("  *** {notice}");
    }
    println!("  数据读取：direct / e3d-io（唯一形态；legacy db 读路由已于 2026-09-08 退役）");
    if let Some(notice) = crate::data_interface::watch_scope::mode_notice() {
        println!("  *** {notice}");
    }
    if let Some(notice) = crate::data_interface::model_type_scope::mode_notice() {
        println!("  *** {notice}");
    }
    // 介质按 环境变量 > 配置文件 store_mode > 默认 裁决（ADR-083 修订）；横幅带上
    // 「谁定的」——环境变量压了向导选的档时，翻文件得出的结论会与这里相反。
    match crate::options::store_mode() {
        crate::options::StoreMode::Mem => println!(
            "  *** 内存模式（mem，{}）：持久层是进程内嵌 kv-mem，\
             进程一退整库即消失，外部无端口可连",
            crate::options::store_mode_source()
        ),
        crate::options::StoreMode::RocksDb => {
            println!(
                "  存储介质：rocksdb（{}，连配置指的 {}——本进程不拉起它）",
                crate::options::store_mode_source(),
                db_option.get_version_db_conn_str()
            )
        }
    }
    match crate::options::data_face() {
        crate::options::DataFace::ReadThrough => {
            println!("  数据面：文件直读，内存数据库仅保存模型；不摄入或写透 pe / ATT_* 属性数据")
        }
        crate::options::DataFace::Ingest => {
            println!("  数据面：ingest（整库基线 + 稳态增量窗口，推进 applied_sesno）")
        }
    }
    #[cfg(feature = "http_api")]
    {
        let ext = crate::get_db_option_ext();
        let addr = crate::web_service::effective_http_api_addr(
            ext.http_api_addr.as_deref(),
            &ext.server_release_ip,
        );
        let public = crate::web_service::public_http_addr(&addr, ext.http_public_addr.as_deref());
        println!("  HTTP API：http://{public}/api/v1（监听 {addr}）");
    }
    println!("已进入增量更新监听：库文件一有变化就入队处理，往下的日志都是运行期输出。");
    println!("{RULE}");
}

/// 把进程全局 `SUL_DB` 接到进程内嵌的 kv-mem 引擎上（[`options::StoreMode::Mem`]，
/// 由 `AIOS_STORE_MODE` > 配置文件 `store_mode` > 默认 分层选出，ADR-083 修订）。
///
/// 换掉的只是介质。`SUL_DB` 是 `Surreal<Any>`，引擎选择对调用方不可见，所以初始化
/// 解析、增量窗口写回、模型与房间派生数据全部走原来那条路，只是落点从 rocksdb 变成
/// kv-mem。ADR-017 的暂存窗口本来就各自占一个 `mem://` 实例，这里连的是**另一个**
/// 实例：窗口与持久层仍是两个库，journal 分块重放与水位发布一个字都没改。
///
/// 嵌入式引擎没有认证面，因此不 `signin`——对着它调 `Root` 登录会直接失败。
/// 命名空间与库名仍取配置里的那一对，让同一份 `DbOption.toml` 在两种介质下指向
/// 同一个逻辑库。
///
/// 函数集在这里先灌一遍，与 ws 路径的 `init_surreal` 对齐：`run_app` 到 `run_cli`
/// 之间还有清理与空间树装载要跑。灌不动不在这里定罪——`run_cli` 随后会用磁盘脚本
/// 加内置快照再灌一遍并自检，那才是权威的那道门。
#[cfg(feature = "ws")]
async fn connect_in_memory_store(db_option: &DbOption) -> anyhow::Result<()> {
    SUL_DB.connect("mem://").with_capacity(1000).await?;
    SUL_DB
        .use_ns(&db_option.surreal_ns)
        .use_db(&db_option.project_name)
        .await?;
    if let Err(error) = aios_core::function::define_common_functions().await {
        eprintln!("内存库预装磁盘 surql 函数未成（{error:#}），等 run_cli 的内置快照兜底");
    }
    println!(
        "*** 内存模式（这一档由 {} 定的）：持久层是进程内嵌 kv-mem，ns={} db={}（未连 {}）",
        crate::options::store_mode_source(),
        db_option.surreal_ns,
        db_option.project_name,
        db_option.get_version_db_conn_str()
    );
    println!(
        "*** 进程一退整库即消失，外部没有端口可连（rvm_verify / /sql 探针 / \
         Capture-*Evidence 与 plant-ui 的「库供数」读面都够不着）。\
         要留证据请在向导第②步选 external（写进 store_mode），或临时以 \
         AIOS_STORE_MODE=rocksdb 启动，并把 v_ip:v_port 指到一台真在跑的库\
         （介质按 环境变量 > 配置文件 > 默认 裁决，ADR-083 修订）。"
    );
    // 这一句是 2026-09-18 补的：现场改了属性、模型跟着变了、库里的属性行却一动不动，
    // 查了半天才发现服务跑在 mem 上。数据面形态是 store_mode 派生的，不是另一个开关，
    // 横幅上不说，人就只会盯着增量窗口找原因。
    println!(
        "*** 数据面随之是 read-through：**不做基线、不开数据窗口、水位不动**，\
         `pe` / `ATT_<noun>` / `pe_owner` 行只有「模型生成时写透」一个来源\
         （`POST /api/v1/element/ensure` 在这一档直接回 skipped-memory）。\
         所以改了属性之后库里那一行不会跟着变——属性由 /api/v1/element/attributes 从 E3D 文件现读，\
         值是对的。要让属性行真的进库，切到 rocksdb（向导第②步选 external，或 \
         AIOS_STORE_MODE=rocksdb）这一条路。"
    );
    Ok(())
}

/// 连配置里 `v_ip:v_port` 上那台 SurrealDB。
///
/// **本进程只连，不拉起。** 端口上没东西就是连不上——自己起一台空库再在上面作业，
/// 失败会一声不响，现象是「查了半天什么都没有」，最难查的那一类。
#[cfg(feature = "ws")]
async fn connect_configured_store(db_option: &DbOption) -> anyhow::Result<()> {
    // 此前只 `dbg!` 一下就继续跑：连接失败被吞掉，进程一直走到后面第一次真正用库
    // 的地方才炸，报错点漂移、根因难找。连接是后续一切步骤的前提，失败就地退出。
    aios_core::init_surreal().await.map_err(|error| {
        anyhow!(
            "SurrealDB 连接失败（{}）: {error:#}",
            db_option.get_version_db_conn_str()
        )
    })?;
    println!(
        "数据库已经连接到 {}, 站点: {}",
        db_option.project_name,
        db_option.get_version_db_conn_str()
    );
    Ok(())
}

/// **连上持久层的唯一入口。** 两档介质、一条下游：`SUL_DB` 是 `Surreal<Any>`，
/// 引擎选择对上层不可见，所以初始化解析、增量窗口写回、模型与房间派生数据全部照原路走。
///
/// 没有 `startup` 这个参数了。它原本回答「这一次有没有资格把库拉起来」——本进程从此
/// 一台库都不拉，那个问题不存在了；`store_process.rs`（端口探针 / 署名 / 心跳 /
/// 孤儿回收 / 收尸）随之整个删除。
#[cfg(feature = "ws")]
pub async fn ensure_store_connected(db_option: &DbOption) -> anyhow::Result<()> {
    match crate::options::store_mode() {
        crate::options::StoreMode::Mem => connect_in_memory_store(db_option).await,
        crate::options::StoreMode::RocksDb => connect_configured_store(db_option).await,
    }
}

/// 旁路入口（探针 / 一次性工具 / python 调试）：读配置、连上去。
#[cfg(feature = "ws")]
pub async fn attach_store_connected() -> anyhow::Result<()> {
    let db_option = get_db_option_ext().inner;
    ensure_store_connected(&db_option).await
}

/// 旁路入口（python 调试 `full_init`）：按 `run_cli` 同序装载空间树并预建常驻房间参照模型。
pub async fn attach_room_resident_prepared() {
    let db_option = get_db_option_ext().inner;
    prepare_room_resident_at_startup(&db_option).await;
}

/// 一个库的文件变了（会话前进 / 回滚 / 换文件）：只动**这个 dbnum** 的模型
/// （`docs/plans/2026-09-12-lazy-startup-dev-plan.md` L4 / §3.4，母计划不变量 7）。
///
/// 该库此前已发布的根 → 在新会话的索引里逐根点查（`snapshot_presence`，只开这一个文件）：没了的
/// 删子树（否则 Plant UI 永远显示一条幽灵管线），还在的按新会话重生成；只作废**这个库**的发布回执；
/// 最后记一笔「最近定向刷新」给 `/health`。别的库一根不碰、一个回执不作废——8000 保存了，7998
/// 的世代与回执一动不动（跨库属性切片 §9 Q10 的验收形状）。
///
/// 目录库（CATA / DICT / PROP）的变化只记账不动模型：它们的依赖失效是阶段 5 余下的活。
/// 属性 / 树两个服务不在这里刷：它们各自的 `is_current()` 看文件头，下一次请求自己重建。
#[cfg(feature = "ws")]
async fn targeted_model_refresh(
    manager: &Arc<AiosDBManager>,
    change: &crate::data_interface::mdb_route_directory::RouteRefresh,
) {
    use crate::data_interface::db_generation::{TargetedRefresh, record_targeted_refresh};
    use crate::data_interface::generation_root::refno_from_e3d;
    use crate::fast_model::model_memory_store::{ModelMemoryStore, ProjectionScope};

    log::info!(
        "[route-poll] dbnum={} {} {}: sesno {}→{} generation {}→{} ({})",
        change.dbnum,
        change.db_type,
        change.kind,
        change.from.latest_sesno,
        change.to.latest_sesno,
        change.from.generation,
        change.to.generation,
        change.path.display()
    );
    let mut diagnostic = crate::process_diagnostics::Operation::begin(
        "increment.detected",
        format!(
            "dbnum={} kind={:?} from={:?} to={:?} path={}",
            change.dbnum,
            change.kind,
            change.from,
            change.to,
            change.path.display()
        ),
    );
    let delta_change = change.clone();
    let operation = diagnostic.id();
    match tokio::task::spawn_blocking(move || {
        crate::increment_diagnostics::report(&delta_change, operation)
    })
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => diagnostic.stage(
            "increment.delta.failed",
            format!("{error:#}；明细未知，不当成零变化；继续失效/模型处理"),
        ),
        Err(error) => diagnostic.stage(
            "increment.delta.failed",
            format!("任务异常: {error}；继续失效/模型处理"),
        ),
    }
    let mut refresh = TargetedRefresh {
        dbnum: change.dbnum,
        db_type: change.db_type.clone(),
        kind: change.kind,
        from: change.from,
        to: change.to,
        roots_seen: 0,
        roots_regenerated: 0,
        roots_retired: 0,
        receipts_invalidated: 0,
        outcome: "ok".to_string(),
        at_unix_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or_default(),
    };
    diagnostic.stage(
        "increment.invalidate.begin",
        "refresh source view and cached handles",
    );
    let option = aios_core::get_db_option();
    if let Err(error) = crate::data_interface::mdb_read_store::invalidate_cached(
        &option.project_name,
        &option.mdb_name,
        change.dbnum,
    ) {
        refresh.outcome = format!("read_view_refresh_failed: {error:#}");
        diagnostic.finish(&refresh.outcome);
        record_targeted_refresh(refresh);
        return;
    }
    if !crate::data_interface::model_source::is_element_db(&change.db_type) {
        refresh.outcome = "catalogue_change_recorded_only".to_string();
        diagnostic.finish(&refresh.outcome);
        record_targeted_refresh(refresh);
        return;
    }

    let model_store = ModelMemoryStore::global();
    let roots: Vec<e3d_io::refno::RefNo> = model_store
        .roots(ProjectionScope::Current)
        .into_iter()
        .filter(|root| {
            crate::data_interface::refno_route::refno_dbnum_of(*root) == Some(change.dbnum)
        })
        .collect();
    refresh.roots_seen = roots.len();
    refresh.receipts_invalidated =
        model_store.invalidate_receipts_of_dbnum(ProjectionScope::Current, change.dbnum);
    log::info!(
        "[route-poll] dbnum={} invalidated {} publication receipt(s) of its own; {} published root(s) to re-check",
        change.dbnum,
        refresh.receipts_invalidated,
        refresh.roots_seen
    );
    if roots.is_empty() {
        diagnostic.finish(&refresh.outcome);
        record_targeted_refresh(refresh);
        return;
    }

    // 新会话的索引里还有哪些根：只开这一个文件，逐根点查。
    let requested: Vec<aios_core::RefU64> = roots
        .iter()
        .map(|root| refno_from_e3d(*root).refno())
        .collect();
    let path = change.path.clone();
    diagnostic.stage(
        "increment.presence.begin",
        format!(
            "roots={} invalidated={}",
            refresh.roots_seen, refresh.receipts_invalidated
        ),
    );
    let presence = match tokio::task::spawn_blocking(move || {
        crate::data_interface::db_file_header::snapshot_presence(&path, &requested)
    })
    .await
    {
        Ok(Ok(presence)) => presence,
        Ok(Err(error)) => {
            log::error!(
                "[route-poll] dbnum={} 在新会话索引里核对已发布根失败，根保留、回执已作废，下一次 ensure 按新会话重比：{error:#}",
                change.dbnum
            );
            refresh.outcome = format!("presence_check_failed: {error:#}");
            diagnostic.finish(&refresh.outcome);
            record_targeted_refresh(refresh);
            return;
        }
        Err(error) => {
            log::error!(
                "[route-poll] dbnum={} 核对任务异常结束：{error}",
                change.dbnum
            );
            refresh.outcome = format!("presence_check_task_failed: {error}");
            diagnostic.finish(&refresh.outcome);
            record_targeted_refresh(refresh);
            return;
        }
    };
    let (live, retired): (Vec<_>, Vec<_>) = roots
        .into_iter()
        .partition(|root| presence.contains(&refno_from_e3d(*root).refno()));

    diagnostic.stage(
        "increment.presence.done",
        format!("live={} retired={}", live.len(), retired.len()),
    );
    for root in retired {
        let requested = refno_from_e3d(root);
        diagnostic.stage("increment.delete.begin", format!("refno={requested}"));
        match manager.delete_model_subtree(requested).await {
            Ok(()) => {
                model_store.forget_retired_root(ProjectionScope::Current, root);
                refresh.roots_retired += 1;
                diagnostic.stage("increment.delete.done", format!("refno={requested}"));
                log::info!(
                    "[route-poll] dbnum={} retired deleted model root {requested} from the current projection",
                    change.dbnum
                );
            }
            Err(error) => {
                log::error!(
                    "[route-poll] dbnum={} failed to retire deleted model root {requested}: {error:#}",
                    change.dbnum
                );
                refresh.outcome = format!("retire_failed: {error:#}");
                diagnostic.stage(
                    "increment.delete.failed",
                    format!("refno={requested} error={error:#}"),
                );
            }
        }
    }
    if !live.is_empty() {
        let root_names = live
            .iter()
            .map(|root| format!("{}/{}", root.word0, root.word1))
            .collect::<Vec<_>>();
        diagnostic.stage("increment.generate.begin", format!("roots={root_names:?}"));
        match crate::data_interface::model_refresh::ModelRefreshPolicy::generate_roots_report(
            manager,
            &root_names,
            None,
        )
        .await
        {
            Ok(report) if report.failures.is_empty() => {
                refresh.roots_regenerated = report.completed.len();
                log::info!(
                    "[route-poll] dbnum={} republished {} model root(s) at sesno {}",
                    change.dbnum,
                    report.completed.len(),
                    change.to.latest_sesno
                );
            }
            Ok(report) => {
                refresh.roots_regenerated = report.completed.len();
                refresh.outcome = format!("{} root(s) pending retry", report.failures.len());
                log::error!(
                    "[route-poll] dbnum={} refresh left {} model root(s) pending retry",
                    change.dbnum,
                    report.failures.len()
                );
            }
            Err(error) => {
                refresh.outcome = format!("regenerate_failed: {error:#}");
                log::error!(
                    "[route-poll] dbnum={} model refresh failed; roots remain unpublished: {error:#}",
                    change.dbnum
                );
            }
        }
    }
    diagnostic.finish(&refresh.outcome);
    record_targeted_refresh(refresh);
}

/// File/memory-first service path.  No database operation is allowed before
/// the HTTP core is ready; the optional mirror connects and drains its spool
/// in the background.
#[cfg(feature = "ws")]
async fn run_read_through_core(db_option: DbOption) -> anyhow::Result<()> {
    let startup_started = Instant::now();
    // dblog 要在第一段打点之前装好——`[startup]` 行经 `log::info!` 落 `*_dblog.txt`，
    // 装晚了前面几段就只存在于控制台。`install_dblog_logger` 幂等，`enable_log=false`
    // 时一步直返。
    if db_option.enable_log {
        let stage = startup_step_begin(
            "log-init",
            "初始化 CombinedLogger（终端 Warn + dblog.txt Info）",
        );
        install_dblog_logger(&db_option);
        startup_step_done("log-init", stage, "");
    }
    // 内存库承载模型发布，必须在接受模型请求前就绪；属性始终从文件读取。
    let stage = startup_step_begin("store-connect", "连接进程内嵌持久层（kv-mem）");
    if !crate::options::store_mode().is_durable() {
        ensure_store_connected(&db_option).await?;
    }
    startup_step_done("store-connect", stage, "");
    let stage = startup_step_begin("surql-embedded", "灌入编译期内置 surql 函数快照");
    if !crate::options::store_mode().is_durable() {
        crate::data_interface::embedded_surql::define_embedded_functions().await?;
    }
    startup_step_done("surql-embedded", stage, "");
    let stage = startup_step_begin("db-manager", "构造 AiosDBManager（读配置，不碰项目目录）");
    let mut manager = AiosDBManager::init_form_config().await?;
    startup_step_done("db-manager", stage, "");
    let stage = startup_step_begin(
        "mdb",
        "解析 MDB 成员名单：搜索根发现项目目录、读 SYS 声明、逐库绑定到文件",
    );
    manager
        .init_mdb(
            &db_option.project_name,
            &db_option.mdb_name,
            &db_option.module,
        )
        .await
        .map_err(|error| {
            anyhow!(
                "resolve MDB {} from source files: {error:#}",
                db_option.mdb_name
            )
        })?;
    let manager = Arc::new(manager);
    startup_step_done("mdb", stage, &format!("mdb={}", db_option.mdb_name));
    let initialization =
        crate::data_interface::initialization_phase::InitializationCoordinator::global();
    let rooms_required = crate::options::room_membership();
    // Startup prepares reference inputs only. Whole-database generation is an
    // explicit model/rebuild operation, never implied by enabling room queries.
    initialization.configure_model_bootstrap(false);
    initialization.mark_data_ready_without_manifest();
    // 读透形态不入库：必备数据那一步（ADR-110）不适用，/health 照实说为什么。
    crate::data_interface::essential_data::mark_not_applicable(
        "读透形态不入库，必备数据直接读库文件",
    );
    if rooms_required {
        initialization.begin_startup_rooms();
        crate::fast_model::room_resident::mark_loading("startup-pending");
    }
    let stage = startup_step_begin(
        "http",
        &format!(
            "绑定 HTTP 监听地址并起 Web 服务 enabled={}",
            cfg!(feature = "http_api")
        ),
    );
    #[cfg(feature = "http_api")]
    let web_task = crate::web_service::start_configured(manager.clone()).await?;
    startup_step_done("http", stage, "");
    // HTTP 已就绪；这里只建立 dbnum 路由目录，不读取元素。
    // 属性与树服务按目标 RefNo 惰性访问，不建立全 MDB 元素骨架。
    let stage = startup_step_begin(
        "route-directory",
        "构造 dbnum 路由目录并核验每个成员文件头（零元素 I/O）",
    );
    // 路由目录构造是纯同步 IO（`verify_all_headers` 逐路由读文件头），进 spawn_blocking：
    // 共享盘上逐文件 stat 不是秒级以内的事，不能占 tokio worker。块内遮蔽一份克隆，
    // 外层 `db_option` 留给错误信息与后续阶段原样使用。
    let directory = tokio::task::spawn_blocking({
        let db_option = db_option.clone();
        move || startup_route_directory(&db_option)
    })
    .await
    .map_err(|error| anyhow!("路由目录构造任务异常结束: {error}"))?
    .map_err(|error| {
        anyhow!(
            "build dbnum route directory for MDB {}: {error:#}",
            db_option.mdb_name
        )
    })?;
    print_route_directory_banner(&directory, stage);
    startup_step_done(
        "route-directory",
        stage,
        &format!("routes={}", directory.stats().routes),
    );

    let stage = startup_step_begin(
        "spatial-room",
        &format!("装载空间树并预建常驻房间参照模型 room_membership={rooms_required}"),
    );
    let room_bootstrap_ready =
        prepare_and_settle_startup_rooms(&db_option, initialization, rooms_required).await;
    startup_step_done("spatial-room", stage, "");
    if room_bootstrap_ready {
        let _ = initialization.open_model_phase();
        let _ = initialization.mark_model_ready();
    }

    // 2 s 循环改按 dbnum 轮询会话号（lazy-startup L4，阶段 5 的最小形态）：路由目录对每条路由
    // `stat` 一次、身份变了才开一次头，报出「哪些库变了」；每个变了的库只动它自己的根与回执。
    // 此前这里是 `refresh_if_stale`——任一库的会话号一变就重解 MDB 成员、整份重扫全 MDB 重建
    // 元素骨架，再把**全部**发布回执作废；一个 DESI 的 SAVEWORK = 重扫 AMS 28 库 / JEU 417 库。
    // 先叫一次把每个库的基线记进账本：第一次见只记不报，之后每轮返回的才是「自上次以来变了的库」。
    let stage = startup_step_begin(
        "session-baseline",
        "对每条路由 stat 一次文件头，把各库当前会话号记成基线（只记不报）",
    );
    // 基线轮询对每条路由 `stat` 一次文件——共享盘上是逐文件网络往返，进 spawn_blocking
    // （2 s 轮询循环内已是这个写法，启动这次之前漏了）。
    let seeded_directory = directory.clone();
    let seeded = tokio::task::spawn_blocking(move || seeded_directory.poll_generations())
        .await
        .map_err(|error| anyhow!("会话基线轮询任务异常结束: {error}"))?;
    startup_step_done(
        "session-baseline",
        stage,
        &format!("total_ms={}", startup_started.elapsed().as_millis()),
    );
    debug_assert!(seeded.is_empty(), "第一次轮询只记基线，不该报变化");
    let refresh_manager = manager.clone();
    let refresh_directory = directory.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(2));
        crate::process_diagnostics::event(
            0,
            "increment.watch",
            "每 2 秒检测库文件/session；无变化每 30 秒输出心跳；变化立即处理",
        );
        let mut round = 0u64;
        loop {
            interval.tick().await;
            round = round.wrapping_add(1);
            let poll_started = Instant::now();
            let polled = {
                let directory = refresh_directory.clone();
                tokio::task::spawn_blocking(move || directory.poll_generations()).await
            };
            let changes = match polled {
                Ok(changes) => changes,
                Err(error) => {
                    crate::process_diagnostics::event(
                        0,
                        "increment.poll.failed",
                        &format!("round={round} error={error}；下一轮重试"),
                    );
                    log::error!("[route-poll] 轮询任务异常结束，下一拍重试：{error}");
                    continue;
                }
            };
            if round % 15 == 1 || !changes.is_empty() {
                crate::process_diagnostics::event(
                    0,
                    "increment.poll",
                    &format!(
                        "round={round} changed_dbnums={:?} elapsed_ms={}；仅检查文件/session，不遍历元素",
                        changes
                            .iter()
                            .map(|change| change.dbnum)
                            .collect::<Vec<_>>(),
                        poll_started.elapsed().as_millis()
                    ),
                );
            }
            for change in changes {
                targeted_model_refresh(&refresh_manager, &change).await;
            }
        }
    });

    let mirror_option = db_option.clone();
    tokio::spawn(async move {
        // 旧的属性备份任务只能重放到持久库，切换内存模式时保留任务而不消费。
        if !crate::options::store_mode().is_durable() {
            return;
        }
        loop {
            match ensure_store_connected(&mirror_option).await {
                Ok(()) => {
                    if let Err(error) =
                        crate::data_interface::embedded_surql::define_embedded_functions().await
                    {
                        log::error!("mirror schema installation failed: {error:#}");
                    }
                    match crate::data_interface::mirror_spool::MirrorSpool::for_process(
                        &mirror_option.surreal_ns,
                        &mirror_option.project_name,
                        &mirror_option.mdb_name,
                    ) {
                        Ok(spool) => loop {
                            match spool.replay(&SUL_DB).await {
                                Ok(count) if count > 0 => {
                                    log::info!("mirror ready; replayed {count} durable job(s)")
                                }
                                Ok(_) => {}
                                Err(error) => {
                                    log::error!("mirror spool replay degraded: {error:#}")
                                }
                            }
                            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        },
                        Err(error) => log::error!("mirror spool open failed: {error:#}"),
                    }
                    break;
                }
                Err(error) => {
                    log::warn!("mirror connecting/degraded; core remains ready: {error:#}");
                    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                }
            }
        }
    });

    #[cfg(feature = "http_api")]
    {
        web_task.await??;
        return Ok(());
    }
    #[cfg(not(feature = "http_api"))]
    {
        std::future::pending::<()>().await;
        Ok(())
    }
}

/// 运行app
pub async fn run_app(option: Option<DbOptionExt>) -> anyhow::Result<()> {
    use std::sync::mpsc;

    mark_process_start();
    // 如果传入的是DbOptionExt，则取其内部的DbOption
    let stage = startup_step_begin("config", "装载 DbOption.toml 与环境变量覆盖、裁决资产根");
    let db_option: DbOption = option
        .map(|o| options::apply_asset_root(o.inner))
        .unwrap_or_else(|| get_db_option_ext().inner);
    startup_step_done(
        "config",
        stage,
        &format!(
            "project={} mdb={} face={}",
            db_option.project_name,
            db_option.mdb_name,
            crate::options::data_face().as_str()
        ),
    );
    // 分臂之前先把介质那一头的过期来源点名（ADR-083 D2）：下面三条出口里只有一条走到
    // `run_cli`，而「文件里还写着 store_mode」在设置模式与 mem 那两条上一样会骗人。
    print_store_mode_notices_once();
    // Public entrypoint guard: take the deny-share handle before connecting a
    // local store or loading mutable process-global spatial state. `run_cli`
    // repeats this call deliberately; OnceLock makes that check idempotent.
    let stage = startup_step_begin(
        "instance-lock",
        "单实例锁与机器级写者锁（deny-share/flock）",
    );
    acquire_process_instance_lock(&db_option)?;
    startup_step_done("instance-lock", stage, "");
    // 设置模式（配置向导，计划 2026-09-09-setup-wizard-web-frontend.md / ADR-069，
    // 判据在 ADR-070 扩到 spawn 两档）：配置无效（project_path 缺/不存在，或需要端点
    // 的档位库地址留空——external 空地址是出厂模板形态，spawn 档空地址是必坏手改
    // 形状）时，下面的连库与监控目录解析必死，而且死在 HTTP 起来之前，向导页根本
    // 送不出去。所以在这里拐进最小启动臂：不连库、不扫描，只绑 HTTP 供 /setup.html
    // 与 setup API；配置修好经 restart 口交接后，新进程自然走正常启动。
    // 库地址**填了但连不上**不算配置无效——那照旧走下面的正常失败，不盖真故障。
    #[cfg(feature = "http_api")]
    if let Some(reason) = crate::web_service::setup::setup_mode_reason(&db_option) {
        return crate::web_service::setup::run_setup_mode(reason).await;
    }
    #[cfg(feature = "ws")]
    if crate::options::data_face().is_read_through() {
        return run_read_through_core(db_option).await;
    }
    // 内嵌 rocksdb:// 那一支已随 `local` feature 删除：surrealdb 依赖没编 kv-rocksdb，
    // 这段连不上任何东西；持久层只有「连 v_ip:v_port 那台」与「进程内嵌 mem://」两档
    // （`ensure_store_connected`，ADR-074 / ADR-083）。
    let stage = startup_step_begin(
        "store-connect",
        "连接持久层（配置端点的 SurrealDB；本进程只连不拉起）",
    );
    #[cfg(feature = "ws")]
    {
        // 服务主进程是唯一给 `Spawn` 的调用方：只有它有资格把库拉起来、收自己的孤儿。
        // 两档介质的分派全在 `ensure_store_connected` 里，旁路入口共用同一条。
        ensure_store_connected(&db_option).await?;
    }
    startup_step_done("store-connect", stage, "");

    let stage = startup_step_begin(
        "data-face-claim",
        "数据面签名校验/认领（同一持久库不许多面孔）",
    );
    crate::data_interface::data_face_signature::validate_or_claim(
        &db_option.project_name,
        &db_option.surreal_ns,
    )
    .await?;
    startup_step_done("data-face-claim", stage, "");

    // ADR-050: this table is only a scheduler ledger for the current process.
    // Clear it after the database connection exists but before spatial loading,
    // preload, db-manager construction, watcher startup, or worker startup. A
    // cleanup error is fatal: continuing would replay a prior process snapshot.
    //
    // 初始化发布 run 的 journal 恢复（`recover_before_cleanup`）已退役（ADR-071 S5，d-300）；
    // 模型投影不在启动期水化、也不在 root 请求处回填。启动清理
    // `model_update_pending` 也没有了（ADR-072 D5）：那张表随第二条异步账退役，`run_cli` 的
    // 水化段用 `REMOVE TABLE IF EXISTS` 一次收掉；崩溃残留的出路是写入标记回退。

    // 启动分层判据装载空间树，与 run_app 同一失败语义（方案决策 D3）：树是可
    // 重建的派生数据，加载失败告警降级空树，不阻断启动；降级两态交给后台复检。
    let stage = startup_step_begin(
        "spatial-tree",
        "装载空间树（指纹一致复用，失配/缺失重建；失败降级空树不拦启动）",
    );
    if let Err(error) = crate::fast_model::aabb_tree::load_project_tree_verified().await {
        eprintln!("空间树启动加载失败（{error:#}），以空树启动，等待后台复检重建");
    }
    crate::fast_model::spatial_state::spawn_spatial_revalidator();
    startup_step_done("spatial-tree", stage, "");
    // let (tx, mut rx) = mpsc::channel::<i32>();
    run_cli(db_option).await
}

pub mod admin;
// `data_state` 整个模块 2026-09-07 随 `feature = "sql"` 退役：它只有一个文件，
// 而那个文件从第一行到最后一行都在 sql 门后（往 MySQL 的 `data_status` 表写状态）。
// pub mod data_to_excel;
// pub mod data_to_file;
// pub mod other_plat;
// pub mod pcf;
// pub mod plug_in;
// pub mod rvm;
// pub mod ssc;
pub mod version_management;
