//! 运行期宿主对象 [`AiosDBManager`]：定义、从配置建起来、MDB 成员初始化。
//! 扫盘、手动更新、按需模型三块的方法各在自己的模块里（`increment_manager` / `manual_update` / `on_demand_model`）。

use std::collections::HashMap;
use std::fmt::{Debug, Formatter};
use std::sync::Arc;

use aios_core::accel_tree::acceleration_tree::{AccelerationTree, RStarBoundingBox};
use aios_core::options::DbOption;
use aios_core::pdms_types::*;
use dashmap::DashMap;
use futures::StreamExt;
use glam::Vec3;
use once_cell::sync::Lazy;
use parry3d::bounding_volume::{Aabb, BoundingVolume};
use parry3d::query::{Ray, RayCast};
use rayon::prelude::*;

use crate::consts::*;
use aios_e3d_record::db_file_registry::DbFileRegistry;
use crate::defines::{CACHED_MDB_SITE_MAP, CACHED_REFNO_BASIC_MAP};

#[derive(Clone)]
pub struct AiosDBManager {
    // `project_map`（每个项目一个 MySQL 连接池）2026-09-07 随 `feature = "sql"` 退役。
    pub projects: Vec<String>,

    pub needed_parse_files: Option<Vec<String>>,

    pub project_path: String, //整个项目的路径

    pub db_option: DbOption,

    /// 监控目录清单 + 文件名→全路径 + 文件头缓存（启动快照；摄入侧读 [`Self::watch_dirs`]）。
    pub watcher: Arc<aios_e3d_record::db_file_registry::DbFileRegistry>,

    // `mqtt_client` 2026-11-23 随 feature `mqtt`（sync_publisher / mqtt_service）退役。

    ///所有元素的tree
    pub rtree: Option<AccelerationTree>,

    /// 增量控制面运行时宿主。
    pub increment: Arc<crate::runtime_exec::increment_host::IncrementHost>,
}

/// Implements the `Debug` trait for `AiosDBManager`.
impl Debug for AiosDBManager {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "db manager project is {}", &self.project_path)
    }
}

// project + mdb + module
impl AiosDBManager {
    /// 从默认配置文件初始化
    pub async fn init_form_config() -> anyhow::Result<Self> {
        let increment = Arc::new(
            crate::runtime_exec::increment_host::IncrementHost::from_runtime(
                &Default::default(),
                crate::sul_db_link::LinkHandle::process(),
                crate::store_ops::task_registry::TaskRegistry::global(),
            ),
        );
        Self::init_form_config_with_increment(increment).await
    }

    pub async fn init_form_config_with_increment(
        increment: Arc<crate::runtime_exec::increment_host::IncrementHost>,
    ) -> anyhow::Result<Self> {
        let db_option = crate::get_db_option_ext().inner;
        Self::init_with_increment(&db_option, increment).await
    }

    //初始化watcher
    /// 看门狗的失败必须向上传播（T903）：过去这里 `.unwrap()`，init 失败直接 panic，
    /// 而 `async_watch` 静默返回 Ok 时又看不出任何异常。
    pub async fn exec_watcher(mgr: Arc<AiosDBManager>) -> anyhow::Result<()> {
        crate::runtime_exec::batch_worker::ensure_batch_worker(mgr.clone());
        mgr.init_watcher().await?;
        mgr.async_watch().await?;
        Ok(())
    }

    pub async fn spawn_exec_watcher(mgr: Arc<AiosDBManager>) -> anyhow::Result<()> {
        let f = tokio::spawn(async move {
            // 后台任务里 panic 只会毒死这一个 task 且往往无人查看，改为显式告警（T903）。
            crate::runtime_exec::batch_worker::ensure_batch_worker(mgr.clone());
            if let Err(e) = mgr.init_watcher().await {
                log::error!("init_watcher 失败，增量看门狗未启动: {e:?}");
                eprintln!("init_watcher 失败，增量看门狗未启动: {e:?}");
                return;
            }
            if let Err(e) = mgr.async_watch().await {
                log::error!("async_watch 退出，增量看门狗已停止: {e:?}");
                eprintln!("async_watch 退出，增量看门狗已停止: {e:?}");
            }
        });
        Ok(f.await?)
    }

    ///快速获得table名称
    pub fn get_table_name(&self, refno: RefU64) -> String {
        CACHED_REFNO_BASIC_MAP
            .get(&refno)
            .map(|x| x.get_table_name().to_string())
            .unwrap_or("UNSET".to_string())
    }

    /// 初始化 mdb：把这个 MDB 声明了哪些库解出来并登记，供后续按类型取用。
    /// 之前这里是个空壳（只有 `Ok(())`），于是「哪些库属于本 MDB」在初始化期
    /// `AvevaMarineSample /ALL` 声明的六个字典库有四个在 `AvevaCatalogue`
    /// 与 `SCB` 底下。猜错不报错，少一个字典库跟「这个 UDA 没值」长得一模一样。
    pub async fn init_mdb(&mut self, project: &str, mdb: &str, module: &str) -> anyhow::Result<()> {
        use crate::e3d_direct::mdb_membership;

        // 绑定并登记（ADR-085：启动是成员绑定的三个重做时刻之一，阶段行 `reason=startup` 由它打）。
        // `rebind` 是纯同步 IO（重扫搜索根 + 逐目录枚举），按它自己的注释要求进
        // spawn_blocking——共享盘上这一步可达几十秒，不能押着 tokio worker。
        let db_option = self.db_option.clone();
        let project_owned = project.to_string();
        let mdb_owned = mdb.to_string();
        let membership = tokio::task::spawn_blocking(move || {
            mdb_membership::rebind(
                &db_option,
                &project_owned,
                &mdb_owned,
                mdb_membership::RebindReason::Startup,
            )
        })
        .await
        .map_err(|error| anyhow::anyhow!("MDB 成员绑定任务异常结束: {error}"))??;
        let counts = membership.counts_by_type();
        let dictionaries = membership.dictionary_paths();
        let missing_dicts: Vec<&mdb_membership::MdbDatabase> = membership
            .unresolved()
            .filter(|database| database.styp == mdb_membership::DICT_STYP)
            .collect();
        // 两个数一起报。过去这一行左边写「按 STYP {8: 6}」、右边写「字典库 5 个」，
        // 矛盾摆在同一行上却没人看得出来，因为唯一解释它的那句话走 `log::warn!`
        println!(
            "MDB {} / {project} / module={module}：声明 {} 个库（按 STYP {counts:?}），\
             其中字典库 {} 个：盘上 {} 个，缺 {} 个",
            membership.mdb(),
            membership.databases().len(),
            membership.of_type(mdb_membership::DICT_STYP).count(),
            dictionaries.len(),
            missing_dicts.len()
        );
        for database in membership.of_type(mdb_membership::DICT_STYP) {
            if let (Some(path), Some(owner)) = (&database.path, &database.project) {
                println!("  字典库 [{owner}] {}", path.display());
            }
        }
        // 缺的那一份要自己站出来点名，不能让人拿两个计数去减：它定义的 UDA 之后
        for database in &missing_dicts {
            let line = format!(
                "字典库缺件 dbnum={} ({}) PROJ={}：MDB 声明了它，配置的项目目录里没有\
                 对应文件；它定义的 UDA 之后一律读成「没值」",
                database.dbnum, database.name, database.proj
            );
            println!("  {line}");
            log::warn!("MDB {} {line}", membership.mdb());
        }
        // 选主是这次唯一说得出「为什么是这个文件」的地方，而 dbnum 只在项目内唯一
        // ——同号在别的项目里还有文件、或声明的 PROJ 与实际落点不符，两件事都只有
        for database in membership.databases() {
            let (Some(path), Some(owner)) = (&database.path, &database.project) else {
                continue;
            };
            if database.off_declared_project(project) {
                println!(
                    "  dbnum={} ({}) 声明 PROJ={}，却在项目 {owner} 找到：{}",
                    database.dbnum,
                    database.name,
                    database.proj,
                    path.display()
                );
            }
            if !database.shadowed.is_empty() {
                println!(
                    "  dbnum={} 同号另有 {} 份被选主遮蔽（选中 [{owner}] {}）：{}",
                    database.dbnum,
                    database.shadowed.len(),
                    path.display(),
                    database
                        .shadowed
                        .iter()
                        .map(|other| other.display().to_string())
                        .collect::<Vec<_>>()
                        .join(" / ")
                );
            }
        }
        for problem in membership.problems() {
            println!("  MDB 成员选主：{problem}");
        }
        // 声明了却不在盘上的库要出声。它不是「本 MDB 没有这个库」，是部署缺件，
        let missing_others: Vec<String> = membership
            .unresolved()
            .filter(|database| database.styp != mdb_membership::DICT_STYP)
            .map(|database| {
                format!(
                    "{}({} STYP={})",
                    database.dbnum, database.name, database.styp
                )
            })
            .collect();
        if !missing_others.is_empty() {
            let line = format!(
                "声明了却不在盘上的非字典库 {} 个：{}",
                missing_others.len(),
                missing_others.join("、")
            );
            println!("  {line}");
            log::warn!("MDB {} {line}", membership.mdb());
        }
        Ok(())
    }

    ///初始化db manager
    pub async fn init(db_option: &DbOption) -> anyhow::Result<Self> {
        let increment = Arc::new(
            crate::runtime_exec::increment_host::IncrementHost::from_runtime(
                &Default::default(),
                crate::sul_db_link::LinkHandle::process(),
                crate::store_ops::task_registry::TaskRegistry::global(),
            ),
        );
        Self::init_with_increment(db_option, increment).await
    }

    pub async fn init_with_increment(
        db_option: &DbOption,
        increment: Arc<crate::runtime_exec::increment_host::IncrementHost>,
    ) -> anyhow::Result<Self> {
        let dir = db_option.project_path.to_string();
        let projects = db_option.get_project_dir_names().clone();

        // 监控目录逐项目解析：本地盘与共享目录（UNC / 映射盘）混排都要认，而且一个
        // 而过去这里是 `collect_db_dirs(..).unwrap_or_default()`，失败连一个字都不留。
        let plan = crate::e3d_direct::project_paths::plan_watch_dirs(db_option);
        // 「这个目录属于哪个项目」只有解析这一刻知道，摄入侧靠它给批次定归属。
        crate::e3d_direct::project_paths::record_watch_dir_owners(&plan);
        let db_paths = plan.dirs();
        println!(
            "监控目录解析（共 {} 个库目录）:\n{}",
            db_paths.len(),
            plan.describe()
        );
        // 闭包那一句（ADR-078 D6）：搜索根几个、哪个不可达、闭包几个项目、外部库定位了几个。
        if let Some(closure) = crate::e3d_direct::mdb_closure::latest() {
            println!("{}", closure.banner_line());
            if let Some(notice) =
                crate::e3d_direct::mdb_closure::included_projects_notice(db_option, &closure)
            {
                println!("{notice}");
            }
        }
        for problem in plan.problems() {
            log::warn!("监控目录解析失败: {problem}");
            eprintln!("监控目录解析失败: {problem}");
        }
        // 逐项目归档：一个项目解析不出库目录，外在表现就是「服务在跑但这个项目什么都
        for project in &plan.projects {
            match project.problem.as_deref() {
                Some(problem) => {
                    crate::store_ops::parse_error::note_dir_failure(&project.project, problem)
                }
                None => crate::store_ops::parse_error::note_dir_success(&project.project),
            }
        }
        // 这份名单来自配置、就是全集，所以不在名单里的在册项目一律销账：从配置里
        crate::store_ops::parse_error::note_dir_scope(
            &plan
                .projects
                .iter()
                .map(|project| project.project.clone())
                .collect(),
        )
        .await;
        // 启动入口：进程起来时还没有任务库，账本只能落本进程的库。
        if let Err(error) = crate::store_ops::parse_error::flush().await {
            log::warn!("{error:#}");
        }
        let watcher = DbFileRegistry::new(db_paths);
        Ok(Self {
            projects,
            needed_parse_files: None,
            project_path: dir,
            db_option: db_option.clone(),
            watcher: Arc::new(watcher),
            rtree: None,
            increment,
        })
    }

    ///获得当前mdb下的site参考号
    pub async fn get_site_refnos(&self) -> anyhow::Result<Vec<RefU64>> {
        // let world_refno = self.get_desi_world().await?.refno;
        // let r = self
        //     .await?
        //     .unwrap_or_default()
        //     .collect();
        Ok(vec![])
    }
}

#[tokio::test]
async fn test_get_attr() -> anyhow::Result<()> {
    // let mut mgr = AiosDBManager::init_form_config().await?;
    // let refno: RefU64 = RefI32Tuple((23584, 8)).into();
    // let v = mgr.get_attr(refno).await?;
    // println!("v={:?}", v.to_string_hashmap());

    // mgr.cache_geos_data("Sample", "SAMPLE").await?;

    Ok(())
}

#[test]
fn test_compute_distance() {
    let x = Vec3::new(19373.929, -2923.338, 15286.0);
    let y = Vec3::new(19381.39, -2894.83, 15286.0);
    let arrive = x.distance(y);
    let z = Vec3::new(19381.39, -2865.362, 15286.0);
    let leave = z.distance(y);
    let inst_a = Vec3::new(28.508010864257812, 7.4603271484375, 0.0);
    let inst_b = Vec3::new(0.0, 0.0, 0.0);
    let inst_dis = inst_a.distance(inst_b);
    dbg!(&inst_dis);
    dbg!(&arrive);
    dbg!(&leave);
}

/// 缺一个字典库的后果是「这个 UDA 没值」，所以它必须跟报数走同一个出口。
/// 2026-08-27 的沙箱：`init_mdb` 打出「按 STYP {8: 6}……其中字典库 5 个」，
/// 而解释这 6→5 的那一句走 `log::warn!`；配置里 `enable_log = false`，logger
/// 自相矛盾地摆了一整天。`log::warn!` 可以留着给有 logger 的部署，但
/// **`println!` 不能少**。
#[test]
fn a_missing_dictionary_is_printed_not_only_logged() {
    let source = include_str!("db_manager_host.rs");
    let body = source
        .split_once("pub async fn init_mdb(")
        .expect("init_mdb 还在")
        .1
        .split_once("pub async fn init(")
        .expect("init_mdb 收尾在 init 之前")
        .0;

    let counted = body
        .find("缺 {} 个")
        .expect("报数那一行要同时给出盘上几个、缺几个，不能只报一个数让人自己减");
    let listed = body
        .find("字典库缺件")
        .expect("缺的那一份要点名，光有计数说不出是哪一个");
    assert!(counted < listed, "先报数、再逐条点名");

    let block = &body[listed..];
    let end = block.find("\n        }").expect("缺件那段有结尾");
    assert!(
        block[..end].contains("println!"),
        "缺件必须走 println!：enable_log = false 时 log::warn! 一个字都不会出现"
    );
}
