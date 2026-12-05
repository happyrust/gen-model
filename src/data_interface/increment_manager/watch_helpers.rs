#[allow(unused_imports)]
// 标准库导入
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

// AIOS核心模块导入
use aios_core::options::DbOption;
use aios_core::pdms_types::*;
use aios_core::pe::SPdmsElement;
use aios_core::tool::db_tool::db1_dehash;
use aios_core::version::{backup_data, backup_owner_relate};
use aios_core::{RefU64Vec, RefnoEnum};
use aios_core::{get_default_name, get_pe};
use anyhow::Context;

// 异步和工具库导入
use indexmap::{IndexMap, IndexSet};
use itertools::Itertools;
use notify::{Config, PollWatcher, RecommendedWatcher, RecursiveMode, Watcher};

use crate::data_interface::db_file_header;
use crate::data_interface::db_file_header::DbBasicInfo;
use crate::data_interface::db_file_registry::DbFileRegistry;
use crate::data_interface::ele_ops::{EleOperationData, EleOperationDetail, ModifiedElement};

// 其他依赖导入
use petgraph::visit::Walker;
use tokio::fs::create_dir_all;
use walkdir::WalkDir;

// 本地模块导入
use crate::data_interface::debug_scope;
use crate::data_interface::interface::PdmsDataInterface;
use crate::data_interface::project_paths::{MountState, path_starts_with};
use crate::data_interface::sesno_range::COLD_START_DB_TYPES;
use crate::data_interface::sweep_log;
use crate::data_interface::tidb_manager::AiosDBManager;
use crate::data_interface::update_scope::UpdateScope;
use crate::data_interface::watch_scope;
use crate::fast_model::aabb_refresh::update_inst_relate_aabbs_by_refnos_incremental;
use crate::fast_model::*;
use tracing_subscriber::fmt::format;

use crate::consts::PDMS_ELEMENTS_TABLE;

/// 增量更新信息结构体
///
/// 用于存储和跟踪数据库中元素的增量变化信息
#[derive(Debug, Default, Clone)]
pub struct IncrementInfo {
    /// 元素的引用编号
    pub refno: RefU64,
    /// 数据库编号
    pub db_no: i32,
    /// 元素的属性映射
    pub attr: NamedAttrMap,
    /// 子元素的引用编号列表
    pub children: RefU64Vec,
    /// 元素的操作类型(增加/修改/删除)
    pub operation: EleOperation,
}

/// 这个文件名是不是一个 AVEVA 库文件。三位项目前缀打头，后面只认两种形态：
///
/// - `<前缀><库号>` 带或不带 `_<四位序号>`——`ams1112_0001`、`acp250705_0001`、
///   `TES1000_0001`，以及没有序号的老形态 `ams3001`、`zdj7209`、`TES001`；
/// - `<前缀>sys` / `com` / `mis` / `glb`——项目的系统、通信、杂项与 Global 库。
///   **`amssys` 就是 SYST 库 8191**，MDB 与 CURD 都存在它里面，认不出它等于
///   让本期执行范围再也刷新不了；Global Project 的 MDB 可从 `jeusys` 跨库引用
///   `jeuglb` 中的 DB 声明，漏掉 `glb` 同样会让范围为空。
///
/// 大小写不敏感：TEST 项目整套用的是大写 `TES…`，按小写认会把它 85 个库全吞掉。
///
/// 这是**白名单**，与 [`should_exclude_file`] 那份扩展名黑名单
/// 相反。黑名单只挡得住它列举过的东西，挡不住 `ams1112_0001 copy`、
/// `ams1112_0001 copy 3`、`ams1112_0001_old` 这类人手复制的副本——它们没有扩展名、
/// 头部与正本一字不差，于是 dbnum 1112 一口气拿到五个候选文件，整个库被判成
/// 「同号重复」而阻断。原先那条「名字含 `-` 就跳过」接不住带空格的副本，也接不住
/// `ams7997_0001.codex-before-d03-delete-20260727` 这种带日期后缀的备份。
///
/// 规则拿真实项目校过：`D:/AVEVA/Projects/E3D3.1` 下 8 个项目的库目录，999 个
/// 编号库 + 每项目的 sys/com/mis（Global Project 另有 glb）+ 一批无序号老库全部命中，
/// 杂项一个不漏地弃掉。
pub fn is_project_runtime_db_file_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() > 3
        && bytes[..3].iter().all(u8::is_ascii_alphabetic)
        && matches!(
            name[3..].to_ascii_lowercase().as_str(),
            "sys" | "com" | "mis" | "glb"
        )
}

pub fn is_pdms_db_file_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() <= 3 || !bytes[..3].iter().all(u8::is_ascii_alphabetic) {
        return false;
    }
    let rest = &name[3..];
    if is_project_runtime_db_file_name(name) {
        return true;
    }
    // `<库号>` 或 `<库号>_<四位序号>`，别的一律不是。
    let (dbnum, seq) = match rest.split_once('_') {
        Some((dbnum, seq)) => (dbnum, Some(seq)),
        None => (rest, None),
    };
    if dbnum.is_empty() || !dbnum.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    seq.is_none_or(|seq| seq.len() == 4 && seq.bytes().all(|b| b.is_ascii_digit()))
}

/// 这个文件该不该被排除在监控之外（扩展名 / 系统文件 / 隐藏文件黑名单）。
///
/// 只挡它列举过的东西——挡不住 `ams1112_0001 copy` 这类没有扩展名的人手副本，
/// 那是 [`is_pdms_db_file_name`] 白名单的职责。两道门合起来才是
/// [`is_candidate_db_file`]，调用方一律用后者，不要单独用这一道。
pub(crate) fn should_exclude_file(file_path: &std::path::Path) -> bool {
    // 获取文件扩展名
    if let Some(extension) = file_path.extension() {
        if let Some(ext_str) = extension.to_str() {
            let ext_lower = ext_str.to_lowercase();

            // 排除的文件扩展名列表
            let excluded_extensions = [
                "com",    // COM可执行文件
                "exe",    // Windows可执行文件
                "dll",    // 动态链接库
                "sys",    // 系统文件
                "tmp",    // 临时文件
                "temp",   // 临时文件
                "log",    // 日志文件
                "bak",    // 备份文件
                "backup", // 备份文件
                "old",    // 旧文件
                "cache",  // 缓存文件
                "lock",   // 锁文件
                "pid",    // 进程ID文件
                "swp",    // Vim交换文件
                "swo",    // Vim交换文件
                "~",      // 临时备份文件
            ];

            if excluded_extensions.contains(&ext_lower.as_str()) {
                log::debug!("排除文件（扩展名）: {:?}", file_path);
                return true;
            }
        }
    }

    // 获取文件名
    if let Some(file_name) = file_path.file_name() {
        if let Some(name_str) = file_name.to_str() {
            let name_lower = name_str.to_lowercase();

            // 排除的文件名模式
            let excluded_patterns = [
                "thumbs.db",   // Windows缩略图缓存
                "desktop.ini", // Windows桌面配置
                ".ds_store",   // macOS文件夹配置
                "~$",          // Office临时文件前缀
            ];

            // 检查是否匹配排除模式
            for pattern in &excluded_patterns {
                if pattern.starts_with("~$") && name_lower.starts_with("~$") {
                    log::debug!("排除文件（临时文件）: {:?}", file_path);
                    return true;
                } else if name_lower == *pattern {
                    log::debug!("排除文件（系统文件）: {:?}", file_path);
                    return true;
                }
            }

            // 中继落盘的临时文件：`.incoming` 与 `.bak.*`（`name.bak.s12` 的扩展名不是 bak，
            // 上面的扩展名黑名单挡不住）。正式库文件没有这些后缀。
            if name_lower.ends_with(".incoming")
                || name_lower.ends_with(".bak")
                || name_lower.contains(".bak.")
            {
                log::debug!("排除文件（中继落盘临时文件）: {:?}", file_path);
                return true;
            }

            // 排除以点开头的隐藏文件（Unix风格）
            if name_str.starts_with('.') && name_str.len() > 1 {
                log::debug!("排除文件（隐藏文件）: {:?}", file_path);
                return true;
            }
        }
    }

    false
}

/// 这个路径是不是一个**候选库文件**：两道门都过才算。
///
/// 1. [`should_exclude_file`]——扩展名 / 系统文件黑名单；
/// 2. [`is_pdms_db_file_name`]——AVEVA 库命名白名单。
///
/// 三条自动路径（启动重扫 `sweep_watch_dirs`、文件事件 `async_watch`、重复 dbnum
/// 复查 `duplicate_dbnums_across_watch_dirs`）与手动候选扫描
/// (`manual_update::scan_project_candidates`) 必须共用这一个谓词。
///
/// 自动侧曾经只过黑名单。少的那道白名单不是「多解析几个杂项文件」的效率问题，
/// 而是**整个库停更**：`ams1112_0001 copy` 这类人手复制的副本没有扩展名、
/// 头部与正本一字不差，黑名单挡不住，于是 dbnum 1112 拿到两个候选、被 F6 判成
/// 「同号重复」而阻断，此后一条批次都不入队。现场只有一行 println，而手动预览
/// （它过了白名单）看到的是唯一候选、报告「无异常」——面板上永远查不出
/// 水位为什么不动。
///
/// 不在这里做 `is_file()`：那要多一次 stat，而三个调用点各自都已排除目录。
pub fn is_candidate_db_file(path: &std::path::Path) -> bool {
    if should_exclude_file(path) {
        return false;
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        log::debug!("跳过文件名无法解析为 UTF-8 的条目: {}", path.display());
        return false;
    };
    if !is_pdms_db_file_name(name) {
        log::debug!("跳过不合 AVEVA 库命名的文件（副本 / 备份 / 杂项）: {name}");
        return false;
    }
    true
}

/// 「项目运行态」系统库：MDB / DB / CURD 这些**项目自身**的结构数据。
///
/// 与 DICT 目录库的区别是数据域，不是类型高低：DICT 是被主项目依赖的数据，
/// 跨项目引用是正常业务；SYST/COMM/MISC/GLB/GLOB 描述的是「那个项目自己怎么组织」，
/// 对本库毫无意义。而且 dbnum 在 AVEVA 里只在**项目内**唯一 —— 三个项目的
/// sys 库都是 8191，本库的状态层（`dbnum_watermark` 记录 id、`pe.dbnum` 聚合）却全部按裸
/// dbnum 做键，放进来就是三份数据抢同一行。
pub const PROJECT_RUNTIME_SYS_TYPES: [&str; 5] = ["SYST", "COMM", "MISC", "GLB", "GLOB"];

/// 这个库是不是「别的项目的运行态系统库」。
pub(crate) fn is_foreign_runtime_sys(db_option: &DbOption, project: &str, db_type: &str) -> bool {
    PROJECT_RUNTIME_SYS_TYPES.contains(&db_type)
        && !project
            .trim()
            .eq_ignore_ascii_case(db_option.project_name.trim())
}

pub(crate) fn is_foreign_design_data(db_option: &DbOption, project: &str, db_type: &str) -> bool {
    (db_type.eq_ignore_ascii_case("DESI") || db_type.eq_ignore_ascii_case("ISOD"))
        && !project
            .trim()
            .eq_ignore_ascii_case(db_option.project_name.trim())
}

/// 启动诊断日志里的有效 `e3d_version`。
///
/// DbOption 未配置时与 schema 加载保持同一口径：有模板目录覆盖就标出覆盖，
/// 否则明确标出产品默认值。这样
/// 「证据说的是什么」与「实际选的是什么」会并排出现在同一行。
pub(crate) fn configured_e3d_version_label() -> String {
    match crate::options::configured_e3d_version() {
        Ok(Some(version)) => version,
        Ok(None)
            if std::env::var_os(crate::data_interface::direct_store::TEMPLATE_DIR_ENV)
                .is_some() =>
        {
            format!(
                "explicit({})",
                crate::data_interface::direct_store::TEMPLATE_DIR_ENV
            )
        }
        Ok(None) => format!(
            "{}(default)",
            crate::data_interface::direct_store::DEFAULT_E3D_VERSION
        ),
        Err(error) => format!("读取失败({error})"),
    }
}

/// e3d-io 探针读到的版本证据，压成一段 `key=value`。
///
/// 探针只会给到「哪个字段、什么原始值、会话页在哪」，从不给出版本结论——目前没有任何
/// 库字段被证明能分开 2.1 与 3.1。字段名照 e3d-io 的 [`e3d_io::VersionEvidenceSource`]。
pub(crate) fn version_evidence_summary(evidence: &e3d_io::DatabaseVersionEvidence) -> String {
    format!(
        "field={} raw_value={:?} raw_text={:?} session_page={:?}",
        evidence.source.field_name(),
        evidence.raw_value,
        evidence.raw_text,
        evidence.session_page
    )
}

/// 页 0 与所选 session 上的版本邻近事实。
///
/// 三项都只作排障：CRINFO 是创建工具，TMPLVN 是模板兼容版本，DAB tag 是该
/// session 的最后写入引擎。任何一项都不得在这里映射成 `e3d210/e3d31`。
pub(crate) fn header_diagnostics_summary(evidence: &e3d_io::DatabaseHeaderDiagnostics) -> String {
    format!(
        "header_crinfo={:?} header_tmplno={} header_tmplvn={} header_format={:?} \
         header_session_page={} header_session_number={} session_dab_tag={:?}",
        evidence.creation_info,
        evidence.template_type_name.as_deref().unwrap_or("unknown"),
        evidence.template_version,
        evidence.header_format,
        evidence.session_page.page,
        evidence.session_number,
        evidence.dabacon_version_tag
    )
}

pub(crate) fn read_header_diagnostics_summary(path: &std::path::Path) -> String {
    match e3d_io::database_header_diagnostics(path) {
        Ok(evidence) => header_diagnostics_summary(&evidence),
        Err(error) => format!("header_diagnostics_error={error}"),
    }
}

/// 增量摄入的唯一判定：**本期 MDB 声明的 DESI**。
///
/// 只剩两条判据：
///
/// 1. 别的项目的运行态系统库（SYST/COMM/MISC/GLB/GLOB）永远不进——这不是可配的口味，
///    dbnum 在 AVEVA 里只在项目内唯一，三个项目的 sys 库都是 8191，而本库的状态层
///    全部按裸 dbnum 做键，放进来就是三份数据抢同一行；
/// 2. [`UpdateScope::admits`]——SYS meta（SYST/DICT/COMM/MISC/GLB/GLOB）放行，因为 MDB 的成员
///    名单本身就存在这些库里；其余只认本 MDB 声明过的 DESI。
///
/// 从前这里还串着一道 `should_process_database`：类型白名单 + `only_sync_sys` +
/// `exclude_db_nums` + `manual_db_nums`。它们制造的是同一句「不在本期执行范围」下的
/// 两种成因——「MDB 里没有这个库」与「有人在配置里把它划掉了」在现场长得一模一样。
/// issue #10 卡的正是这个：7999 被 `manual_db_nums` 挡着，watcher 每 30 秒发现一次
/// 增量、每次都跳过，而模型树看起来只是「不更新」。范围现在只由 MDB 定，手写名单
/// 不再参与增量判定（`manual_db_nums` / `exclude_db_nums` 仍供全量模型生成与按需
/// 基线解析使用，见 legacy 基线解析模块与 `manual_update::baseline_sync_options`）。
pub(crate) fn in_scope_with(
    db_option: &DbOption,
    scope: &UpdateScope,
    project: &str,
    db_type: &str,
    db_num: u32,
) -> bool {
    // 一个 Surreal 库只服务一个主项目。别的项目的运行态系统库不属于本库的数据域
    // ——这不是「异常阻断」，是压根不在摄入范围内，两者不能混为一谈。
    if is_foreign_runtime_sys(db_option, project, db_type) {
        log::debug!(
            "忽略非主项目的运行态系统库: project={project} db_type={db_type} dbnum={db_num}"
        );
        return false;
    }
    // DESI/ISOD dbnums are only unique within an AVEVA project, while the
    // durable data/model tables are keyed by bare dbnum. Do not let a foreign
    // project's same-number design file enter the primary project's queue.
    if is_foreign_design_data(db_option, project, db_type) {
        log::debug!("忽略非主项目的设计库: project={project} db_type={db_type} dbnum={db_num}");
        return false;
    }
    // 监听限定与调试限定收窄的是 watcher **自己扫出来**的活。按 dbnum 点名的入口
    // （`UpdateScope::unrestricted`）不是扫出来的——调用方已经指定了要哪个库，这两道门
    // 再关着就只会把点名挡掉，而且报出来的还是「未找到 dbnum」（2026-09-15 现场：1112
    // 不在 `watch_dbnums` 名单里，`initialize_project_dbnum_baseline` 找不到它）。
    // 跨项目那两道过滤（上面）照旧：那不是口味，是数据域。
    if !scope.is_unrestricted() {
        if !watch_scope_admits(db_type, db_num) {
            return false;
        }
        if !debug_scope_admits(db_type, db_num) {
            return false;
        }
    }
    scope.admits(db_type, db_num)
}

/// 监听限定（`DbOption.toml` 的 `watch_dbnums` / `serve --watch-dbnum`）对这个库
/// 放不放行。
///
/// SYS meta 永不受限，理由与 [`debug_scope_admits`] 逐字相同：MDB 的成员名单就存在
/// SYST/DICT/COMM/MISC/GLB/GLOB 里，圈掉它们只会得到一个「什么都没发现」的假现场。
///
/// 排在调试限定**之前**：两道门都关着时，人该先听见能跨重启活下去的那一道
/// ——命令行参数进程一停就没了，配置里的名单能躺一个月（issue #10 就是这么来的）。
///
/// 没配置、没给开关时恒为 `true`，判定与本特性引入前逐位相同。
pub fn watch_scope_admits(db_type: &str, db_num: u32) -> bool {
    COLD_START_DB_TYPES.contains(&db_type) || watch_scope::admits(db_num)
}

/// 命令行调试限定（`--debug-dbnum`）对这个库放不放行。
///
/// SYS meta 永不受限：MDB 的成员名单就存在 SYST/DICT/COMM/MISC/GLB/GLOB 里，圈掉它们就解不出
/// 「目标库在不在范围内」，只会得到一个「什么都没发现」的假现场（计划
/// `2026-08-17-dbnum-increment-trace-plan.md` D3）。
///
/// 没给开关时恒为 `true`，判定与本特性引入前逐位相同——这条由
/// [`debug_scope::admits`] 的单测与本模块的
/// `an_unset_debug_scope_leaves_the_scope_verdict_untouched` 一起钉着。
pub(crate) fn debug_scope_admits(db_type: &str, db_num: u32) -> bool {
    COLD_START_DB_TYPES.contains(&db_type) || debug_scope::admits(db_num)
}

/// 「这个库为什么被跳过」的唯一分发点。
///
/// 监听限定、调试限定与 MDB 范围判定是三种成因，**必须给三种说法**。它们说同一
/// 句话正是 issue #10 的病灶：7999 被 `manual_db_nums` 划掉，日志与「MDB 里没这个
///库」一字不差，于是没人看得出是自己在配置里划的。
pub(crate) fn skip_reason(scope: &UpdateScope, db_type: &str, db_num: u32) -> String {
    if !watch_scope_admits(db_type, db_num) {
        return watch_scope::excluded_reason(db_num);
    }
    if !debug_scope_admits(db_type, db_num) {
        return debug_scope::excluded_reason(db_num);
    }
    out_of_scope_reason(scope, db_type, db_num)
}

/// 「这个库为什么被跳过」——说给盯着控制台的人听。
///
/// 光说「不在本期执行范围」是句同义反复：人接着要问的一定是「哪个 MDB、它到底
/// 声明了什么」。范围只由 MDB 定之后这个答案是确定的，那就把它直接写进日志。
pub(crate) fn out_of_scope_reason(scope: &UpdateScope, db_type: &str, db_num: u32) -> String {
    let declared = scope.declared_desi().count();
    let extra = scope.extra_dbnums().count();
    if db_type != "DESI" {
        return format!(
            "不在本期执行范围，跳过数据库: 类型={db_type}, 编号={db_num}\
             （参与类型为 Meta、CATA 与 MDB 声明的 DESI，{db_type} 不参与）"
        );
    }
    format!(
        "不在本期执行范围，跳过数据库: 类型={db_type}, 编号={db_num}\
         （MDB {} 的 CURD 里没有它，extra_element_dbnums 补充名单里也没有；\
         本期声明了 {declared} 个 DESI，补充 {extra} 个）",
        scope.mdb()
    )
}

/// 同一句范围告警只说一次。
///
/// 文件事件是定时轮询（默认 [`DEFAULT_WATCH_POLL_SECS`] 一轮，间隔越短这条越
/// 要紧），范围没解出来的话每一轮都会重算出同一句话；
/// 每轮都打等于把它埋进自己的噪声里。换了一句（比如 MDB 从「一条都没有」变成
/// 「有但 CURD 是空的」）就该重新说。
pub(crate) fn warn_scope_once(warning: &str) {
    use std::sync::Mutex;
    static LAST: Mutex<String> = Mutex::new(String::new());

    let mut last = match LAST.lock() {
        Ok(last) => last,
        Err(poisoned) => poisoned.into_inner(),
    };
    if *last == warning {
        return;
    }
    last.clear();
    last.push_str(warning);
    println!("{warning}");
}

impl IncrementInfo {
    /// 检查元素是否被修改
    ///
    /// # 返回值
    ///
    /// * `bool` - 如果元素被修改返回true，否则返回false
    #[inline]
    pub fn is_modified(&self) -> bool {
        matches!(self.operation, EleOperation::Modified)
    }

    /// 检查元素是否被删除
    ///
    /// # 返回值
    ///
    /// * `bool` - 如果元素被删除返回true，否则返回false
    #[inline]
    pub fn is_deleted(&self) -> bool {
        matches!(self.operation, EleOperation::Deleted)
    }

    /// 检查元素是否为新增
    ///
    /// # 返回值
    ///
    /// * `bool` - 如果元素是新增的返回true，否则返回false
    #[inline]
    pub fn is_added(&self) -> bool {
        matches!(self.operation, EleOperation::Add)
    }
}

/// MySQL批量处理的大小常量
pub(crate) const BATCH_SIZE: usize = 100;

/// 更新world transform的批量大小（较小，因为涉及复杂计算）
pub(crate) const TRANSFORM_BATCH_SIZE: usize = 50;

/// 查询inst_relate数据的批量大小（最小，避免查询超时）
pub(crate) const QUERY_BATCH_SIZE: usize = 20;

/// 只认监控目录的**直属**文件。
///
/// 「能被摄入的文件集」必须等于「能被监听到的文件集」：`async_watch` 注册的是
/// `RecursiveMode::NonRecursive`，子目录里的库文件收不到任何变更事件。摄入它们
/// 只会在库里留下一份此后永不更新、看起来却很新鲜的数据（B4）。需要覆盖某个
/// 子目录时，把它配成监控目录，而不是把遍历放深。
pub(crate) const INGEST_MAX_DEPTH: usize = 1;

/// PollWatcher 子集观察轮的默认间隔（秒），`AIOS_WATCH_POLL_SECS` 覆盖。
///
/// 这一层单独决定**发现延迟**，但它不是一个「每 N 秒一轮」的时钟：notify 8.0.0 的
/// poll 线程是**整轮 rescan 跑完之后**才 `recv_timeout(interval)`（`poll.rs` 里那句
/// TODO 说的正是 v7 曾想从 delay 里减掉扫描耗时、至今没减）。所以真实周期是
/// 「rescan 自身耗时 + rescan 被回调卡住的时间 + 本间隔」。
///
/// 想调小它之前先看清代价：rescan 对**每一个**变化 path 单独发一条事件、不合并，
/// 而每条候选事件今天都会换来一轮完整清单重扫。一次 SAVEWORK 碰 K 个库文件就是
/// K 轮。间隔调小不会改变 K，只会让同一次保存跨到更多轮 rescan 里去。
/// 决定负载的是「每次保存产生多少轮重扫」，不是「单轮重扫多快」——后者本地实测
/// 0.35~0.83s（442~524 个库），共享盘上没有实测。
///
/// 共享盘另有一道地板：Windows SMB 客户端默认缓存目录元数据约 10s。
pub(crate) const DEFAULT_WATCH_POLL_SECS: u64 = 30;

/// 周期对账整面重扫的默认间隔（秒），`AIOS_WATCH_RECONCILE_SECS` 覆盖，0 = 关闭。
///
/// 它是兜底而不是响应路径。数据批次第一次失败就停自动重跑
/// （`batch_worker::DATA_BATCH_PARK_AFTER`），调短这个间隔不会多给几次自动重试，
/// 只会让下一次重扫更早打出「本轮不自动重跑」。空闲轮 panic 仍按
/// `batch_worker::MAX_ATTEMPTS` 计轮次。
pub(crate) const DEFAULT_WATCH_RECONCILE_SECS: u64 = 300;

/// 两轮 watch 触发的完整重扫之间的最小间隔（秒），`AIOS_WATCH_MIN_SWEEP_GAP_SECS`
/// 覆盖，0 = 不限频。
///
/// 它治的是「一次保存 = K 轮重扫」：事件只把 [`WatchSweepGate`] 置脏，闸在最小
/// 间隔内不再开第二轮，间隔一到补**恰好一轮**。注意这是限频不是丢弃——闸内到达的
/// 变化留在 dirty 位上，一定会被后面那一轮接住（`take_due` 的语义就是这条）。
///
/// 与「事件只标脏、判定必须走完整清单」不冲突：闸只改什么时候调那条权威路径，
/// 不新增任何按事件的局部判定。
pub(crate) const DEFAULT_WATCH_MIN_SWEEP_GAP_SECS: u64 = 5;

/// watch 事件触发完整重扫的限频闸：首事件立刻开一轮，闸内的后续变化攒成一位脏，
/// 间隔一到补**恰好一轮**。
///
/// 为什么需要它：notify 8.0.0 的 `rescan` 对每个变化 path 单独发一条事件，
/// 事件之间没有任何合并，而每条候选事件今天都换来一轮完整清单重扫。一次 SAVEWORK
/// 碰 K 个库文件就是 K 轮背靠背的重扫，K 轮扫出来的还是同一份结论。
///
/// 为什么不能简单地「刚扫完 N 秒内直接丢掉事件」：闸内到达的那次变化完全可能是
/// **上一轮重扫之后**才发生的新保存，丢掉它就只能等下一次周期对账（默认 300s）。
/// 所以脏位只能被真正跑出去的那一轮清掉，不能被限频清掉——`take_due` 与
/// [`Self::wait_until_due`] 成对，后者负责让调用方一定会在闸开时再回来一次。
#[derive(Debug, Default)]
pub(crate) struct WatchSweepGate {
    pub(crate) dirty: bool,
    pub(crate) last_run: Option<Instant>,
}

/// 回调攒给事件循环的东西：变化过的候选路径与监控器自身报的错，**只用于日志**。
///
/// 为什么不在回调里直接 `println!`：回调是在 notify 的两把锁内同步执行的，而
/// `println!` 要拿 stdout 锁——输出被重定向到一个没人读的管道时它会阻塞，于是又凑
/// 出与旧 `block_on(send)` 同一类的死锁。这里换成一段没有任何 I/O 的短临界区。
///
/// 路径只喂日志这一条纪律是硬的：判定必须回到完整清单重扫（守卫测试
/// `every_scanner_gates_on_the_shared_candidate_predicate` 钉的就是这个）。两个上限
/// 是为了让一个疯狂 churn 的目录撑不大它。
#[derive(Debug, Default)]
pub(crate) struct WatchPendingNotes {
    pub(crate) paths: BTreeSet<PathBuf>,
    pub(crate) errors: Vec<String>,
}

impl WatchPendingNotes {
    pub(crate) const MAX_PATHS: usize = 64;
    pub(crate) const MAX_ERRORS: usize = 16;

    pub(crate) fn note_paths<'a>(&mut self, paths: impl IntoIterator<Item = &'a PathBuf>) {
        for path in paths {
            if self.paths.len() >= Self::MAX_PATHS {
                break;
            }
            self.paths.insert(path.clone());
        }
    }

    pub(crate) fn note_error(&mut self, error: String) {
        if self.errors.len() < Self::MAX_ERRORS {
            self.errors.push(error);
        }
    }
}

impl WatchSweepGate {
    pub(crate) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// 欠着一轮且已过最小间隔时取走这次重扫资格（清脏、记时间）；否则返回 false
    /// 并**保留脏位**。
    pub(crate) fn take_due(&mut self, now: Instant, min_gap: std::time::Duration) -> bool {
        if !self.dirty {
            return false;
        }
        if let Some(last_run) = self.last_run
            && now.duration_since(last_run) < min_gap
        {
            return false;
        }
        self.dirty = false;
        self.last_run = Some(now);
        true
    }

    /// 还欠着一轮时，距离闸打开还要等多久（可以立刻开则是零）；不欠时为 `None`。
    ///
    /// 事件循环靠它排一个定时唤醒。少了这一步，最后一次变化会一直挂在脏位上，
    /// 直到下一条事件或下一拍对账才被顺带扫出去——那正是限频不该付的代价。
    pub(crate) fn wait_until_due(
        &self,
        now: Instant,
        min_gap: std::time::Duration,
    ) -> Option<std::time::Duration> {
        if !self.dirty {
            return None;
        }
        Some(match self.last_run {
            Some(last_run) => min_gap.saturating_sub(now.duration_since(last_run)),
            None => std::time::Duration::ZERO,
        })
    }
}

/// 一次保存/burst 的默认落定窗口（毫秒），`AIOS_WATCH_SETTLE_MS` 覆盖（限幅 `0..=2000`）。
///
/// E3D `SAVEWORK` 会在 ~200-500ms 内连续触碰二十多个库文件，落定后再从 `notes`
/// 排空合并，避免后续几份文件被 `min_sweep_gap`（5s）挡到下一轮。
pub(crate) const DEFAULT_WATCH_SETTLE_MS: u64 = 350;
pub(crate) const MAX_WATCH_SETTLE_MS: u64 = 2000;

/// 原生 OS 监控不可用且开启了 `watch_dbnums` 时，主动库头探测的默认间隔（秒）。
pub(crate) const DEFAULT_WATCH_HEADER_PROBE_FALLBACK_SECS: u64 = 5;

/// 主动库头探测单轮最多探测的文件数（按活跃度排序截断，避免无边界 SMB 读）。
pub(crate) const MAX_HEADER_PROBE_PATHS: usize = 32;

/// 缺省关闭。只有显式真值才挂 OS 原生监控；口径与 `options::parse_bool_flag` 相同
/// （`1`/`true`/`yes`/`on` 为开，`0`/`false`/`no`/`off` 为关，空串和认不出的值都当关）。
pub(crate) fn parse_native_events_flag(raw: Option<&str>) -> bool {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    match trimmed.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => {
            log::warn!(
                "[watch] 无法识别 AIOS_WATCH_NATIVE_EVENTS={trimmed:?}，保持默认关闭"
            );
            false
        }
    }
}

pub(crate) fn native_events_enabled() -> bool {
    parse_native_events_flag(std::env::var("AIOS_WATCH_NATIVE_EVENTS").ok().as_deref())
}

pub(crate) fn parse_watch_settle_ms(raw: Option<&str>) -> u64 {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u64>().ok())
        .map(|ms| ms.min(MAX_WATCH_SETTLE_MS))
        .unwrap_or(DEFAULT_WATCH_SETTLE_MS)
}

pub(crate) fn watch_settle_duration() -> std::time::Duration {
    std::time::Duration::from_millis(parse_watch_settle_ms(
        std::env::var("AIOS_WATCH_SETTLE_MS").ok().as_deref(),
    ))
}

pub(crate) fn parse_header_probe_secs(
    raw: Option<&str>,
    native_failed: bool,
    has_watch_dbnums: bool,
) -> u64 {
    if let Some(secs) = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u64>().ok())
    {
        return secs;
    }
    if native_failed && has_watch_dbnums {
        DEFAULT_WATCH_HEADER_PROBE_FALLBACK_SECS
    } else {
        0
    }
}

pub(crate) fn resolve_header_probe_secs(native_failed: bool, has_watch_dbnums: bool) -> u64 {
    parse_header_probe_secs(
        std::env::var("AIOS_WATCH_HEADER_PROBE_SECS").ok().as_deref(),
        native_failed,
        has_watch_dbnums,
    )
}

pub(crate) fn watched_dir_key_set(dirs: &[PathBuf]) -> HashSet<String> {
    dirs.iter()
        .map(|dir| crate::data_interface::project_paths::path_key(dir))
        .collect()
}

pub(crate) fn is_watched_dir_path(path: &Path, watched_dir_keys: &HashSet<String>) -> bool {
    watched_dir_keys.contains(&crate::data_interface::project_paths::path_key(path))
}

/// 收包正在把这个库 rename 上位。监视先别入队，等窗口结束后的事件或轮询再拾取。
pub(crate) fn landing_window_blocks(path: &Path) -> bool {
    #[cfg(feature = "collab_relay")]
    {
        if crate::relay::landing::is_active(path) {
            log::debug!(
                "[watch] 落盘窗口进行中，跳过本次文件事件: {}",
                path.display()
            );
            return true;
        }
        return false;
    }
    #[cfg(not(feature = "collab_relay"))]
    {
        let _ = path;
        false
    }
}

pub(crate) fn handle_native_watch_event(
    res: notify::Result<notify::Event>,
    notes: &std::sync::Mutex<WatchPendingNotes>,
    signal_tx: &tokio::sync::mpsc::Sender<()>,
    watched_dir_keys: Option<&std::sync::RwLock<HashSet<String>>>,
) {
    let mut pending = notes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let event = match res {
        Ok(event) => event,
        Err(error) => {
            pending.note_error(format!("{error:?}"));
            drop(pending);
            let _ = signal_tx.try_send(());
            return;
        }
    };
    let data_changed = matches!(
        event.kind,
        notify::EventKind::Create(_)
            | notify::EventKind::Modify(_)
            | notify::EventKind::Remove(_)
    );
    if !data_changed {
        return;
    }
    let watched_guard = watched_dir_keys.and_then(|lock| lock.read().ok());
    let mut candidates = event.paths.iter().filter(|path| {
        is_candidate_db_file(path)
            && !watched_guard
                .as_ref()
                .is_some_and(|keys| is_watched_dir_path(path, keys))
            && !landing_window_blocks(path)
    });
    let Some(first) = candidates.next() else {
        return;
    };
    pending.note_paths(std::iter::once(first).chain(candidates));
    drop(pending);
    let _ = signal_tx.try_send(());
}

pub(crate) fn build_native_watcher(
    signal_tx: tokio::sync::mpsc::Sender<()>,
    notes: Arc<std::sync::Mutex<WatchPendingNotes>>,
) -> notify::Result<RecommendedWatcher> {
    build_native_watcher_with_watched_dirs(signal_tx, notes, None)
}

pub(crate) fn build_native_watcher_with_watched_dirs(
    signal_tx: tokio::sync::mpsc::Sender<()>,
    notes: Arc<std::sync::Mutex<WatchPendingNotes>>,
    watched_dir_keys: Option<Arc<std::sync::RwLock<HashSet<String>>>>,
) -> notify::Result<RecommendedWatcher> {
    RecommendedWatcher::new(
        move |res: notify::Result<notify::Event>| {
            handle_native_watch_event(res, &notes, &signal_tx, watched_dir_keys.as_deref());
        },
        Config::default(),
    )
}

/// 先排空 `signal_rx`，再锁 `notes` 取走已到达的路径与报错。
///
/// 生产者永远按「先写 `notes`、再 `try_send(())`」的顺序发布事件：
/// - 在 `notes.lock()` 之前完成的发布一定被本次 `mem::take` 拿走；
/// - 在 `notes.lock()` 之后完成的发布一定会在 `try_recv()` 清空之后再打进 `signal_tx`，
///   从而保证下一次循环必定被唤醒，零事件丢失。
pub(crate) fn drain_watch_signals_and_notes(
    signal_rx: &mut tokio::sync::mpsc::Receiver<()>,
    notes: &std::sync::Mutex<WatchPendingNotes>,
) -> WatchPendingNotes {
    while signal_rx.try_recv().is_ok() {}
    std::mem::take(&mut *notes.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
}

#[derive(Debug, Clone)]
pub(crate) struct CachedProbeCandidate {
    pub(crate) db_type: String,
    pub(crate) db_no: u32,
    pub(crate) in_scope: bool,
    pub(crate) sesno: Option<u32>,
    pub(crate) rev: u64,
}

#[derive(Debug, Default)]
pub(crate) struct ProbeCandidatesRegistry {
    pub(crate) initialized: bool,
    pub(crate) revision: u64,
    pub(crate) entries: BTreeMap<PathBuf, CachedProbeCandidate>,
}

pub(crate) static LAST_PROBE_CANDIDATES: std::sync::Mutex<ProbeCandidatesRegistry> =
    std::sync::Mutex::new(ProbeCandidatesRegistry {
        initialized: false,
        revision: 0,
        entries: BTreeMap::new(),
    });

pub(crate) fn refresh_probe_candidates(
    db_option: &DbOption,
    scope: &UpdateScope,
    dir_facts: &[DirSweepFacts],
    extract_parents: &HashSet<PathBuf>,
    prefetched_sesnos: &PrefetchedSesnos,
    full_surface: bool,
) {
    let mut reg = LAST_PROBE_CANDIDATES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reg.initialized = true;
    reg.revision += 1;
    let rev = reg.revision;
    if full_surface {
        reg.entries.clear();
    } else {
        reg.entries.retain(|path, _| {
            !dir_facts
                .iter()
                .any(|dir| path_starts_with(path, &dir.watch_dir))
        });
    }
    for dir in dir_facts {
        let project = owning_project_of(db_option, &dir.watch_dir);
        for cand in &dir.candidates {
            let Some(info) = &cand.info else {
                continue;
            };
            if extract_parents.contains(&cand.path) {
                continue;
            }
            let in_scope = in_scope_with(db_option, scope, &project, &info.db_type, info.db_no);
            let sesno = prefetched_sesnos
                .get(&cand.path)
                .and_then(|res| res.as_ref().ok().copied());
            reg.entries.insert(
                cand.path.clone(),
                CachedProbeCandidate {
                    db_type: info.db_type.clone(),
                    db_no: info.db_no,
                    in_scope,
                    sesno,
                    rev,
                },
            );
        }
    }
}

pub(crate) fn seed_probe_candidates_from_facts(dir_facts: &[DirSweepFacts]) {
    let mut reg = LAST_PROBE_CANDIDATES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reg.initialized = true;
    reg.revision += 1;
    let rev = reg.revision;
    for dir in dir_facts {
        for cand in &dir.candidates {
            let Some(info) = &cand.info else {
                continue;
            };
            let in_scope = watch_scope_admits(&info.db_type, info.db_no);
            reg.entries
                .entry(cand.path.clone())
                .or_insert_with(|| CachedProbeCandidate {
                    db_type: info.db_type.clone(),
                    db_no: info.db_no,
                    in_scope,
                    sesno: None,
                    rev,
                });
        }
    }
}

pub(crate) fn update_probe_candidate_sesno(path: &Path, sesno: u32) {
    let mut reg = LAST_PROBE_CANDIDATES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reg.revision += 1;
    let rev = reg.revision;
    if let Some(entry) = reg.entries.get_mut(path) {
        entry.sesno = Some(sesno);
        entry.rev = rev;
    }
}

pub(crate) fn select_header_probe_targets(
    candidates: &BTreeMap<PathBuf, CachedProbeCandidate>,
    poll_dirs: &[PathBuf],
    max_paths: usize,
) -> Vec<(PathBuf, Option<u32>, u64)> {
    if poll_dirs.is_empty() || max_paths == 0 {
        return Vec::new();
    }
    let mut ranked: Vec<(u8, &PathBuf, Option<u32>, u64)> = candidates
        .iter()
        .filter(|(path, cand)| {
            poll_dirs.iter().any(|dir| path_starts_with(path, dir))
                && watch_scope_admits(&cand.db_type, cand.db_no)
                && (cand.in_scope || cand.db_type.eq_ignore_ascii_case("CATA"))
        })
        .map(|(path, cand)| {
            let tier = if cand.in_scope
                && (cand.db_type.eq_ignore_ascii_case("DESI")
                    || cand.db_type.eq_ignore_ascii_case("ISOD"))
            {
                0
            } else if cand.in_scope {
                1
            } else {
                2
            };
            (tier, path, cand.sesno, cand.rev)
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    ranked
        .into_iter()
        .take(max_paths)
        .map(|(_, path, sesno, rev)| (path.clone(), sesno, rev))
        .collect()
}

#[derive(Debug, Default)]
pub(crate) struct HeaderProbeState {
    pub(crate) last_sesnos: HashMap<PathBuf, (u32, u64)>,
}

impl HeaderProbeState {
    pub(crate) fn sync_from_cached(&mut self, path: &Path, sesno: u32, rev: u64) {
        match self.last_sesnos.get_mut(path) {
            Some((known_sesno, known_rev)) if rev > *known_rev => {
                *known_sesno = sesno;
                *known_rev = rev;
            }
            Some(_) => {}
            None => {
                self.last_sesnos.insert(path.to_path_buf(), (sesno, rev));
            }
        }
    }

    pub(crate) fn apply_probe_results(
        &mut self,
        results: Vec<(PathBuf, Result<u32, String>)>,
    ) -> Vec<PathBuf> {
        let mut changed = Vec::new();
        for (path, res) in results {
            let Ok(current) = res else {
                continue;
            };
            match self.last_sesnos.get_mut(&path) {
                Some((prev, _)) if *prev != current => {
                    *prev = current;
                    changed.push(path);
                }
                Some(_) => {}
                None => {
                    self.last_sesnos.insert(path, (current, 0));
                }
            }
        }
        changed.sort();
        changed
    }
}

/// 同一个**项目**里出现两次的 dbnum。
///
/// 键必须带归属项目：不同项目各自的 sys 库（amssys / acpsys / zdjsys）天然共用
/// dbnum=8191，只按 dbnum 判重会把三个正常的库一起阻断。防人手副本
/// （`ams1112_0001 copy`）靠的是「同项目内同号」，不受影响。
pub(crate) fn duplicate_dbnums(
    entries: impl IntoIterator<Item = (String, u32, PathBuf)>,
) -> HashSet<(String, u32)> {
    crate::data_interface::extract_family::collapse_extract_families(entries).duplicate_keys
}

/// 监控目录里落在 `project_dir` 下的那些。
///
/// 比较走 [`path_starts_with`] 而不是 `Path::starts_with`：后者逐段区分大小写，
/// 而 Windows 上 `D:/AVEVA/...ZDJ` 与 `d:\aveva\...zdj` 是同一个目录。判错的后果
/// 是手动侧「一个候选都没有」，自动侧却在监听同一个目录——两条路径就此分家。
pub(crate) fn dirs_under(watch_dirs: &[PathBuf], project_dir: &std::path::Path) -> Vec<PathBuf> {
    watch_dirs
        .iter()
        .filter(|dir| path_starts_with(dir, project_dir))
        .cloned()
        .collect()
}

/// 闭包里已经解析出来、监控清单里却还没有的库目录。
///
/// 比较走 `path_identity`，与 `record_discovered_watch_dirs` 判「没见过」同一口径：
/// 这里说缺、那边却登记不进去的话，重挂轮的健康闸就会每拍都放行、每拍都重扫搜索根。
/// `path_identity` 会 `canonicalize`，调用方要放在阻塞线程里。
pub(crate) fn dirs_not_in_watch_list(plan_dirs: &[PathBuf], watch_dirs: &[PathBuf]) -> Vec<PathBuf> {
    use crate::data_interface::project_paths::path_identity;

    let listed: HashSet<String> = watch_dirs.iter().map(|dir| path_identity(dir)).collect();
    plan_dirs
        .iter()
        .filter(|dir| !listed.contains(&path_identity(dir)))
        .cloned()
        .collect()
}

/// `poll_watch_dirs` 的纯函数版：`dirs` 里落在任一 `prefixes` 前缀下的那些。
/// 前缀为空表 = 不收窄，原样返回。口径与 [`path_starts_with`] 一致（字面归一、
/// Windows 大小写不敏感），不碰文件系统。
pub(crate) fn hot_dirs_among(watch_dirs: &[PathBuf], prefixes: &[PathBuf]) -> Vec<PathBuf> {
    if prefixes.is_empty() {
        return watch_dirs.to_vec();
    }
    watch_dirs
        .iter()
        .filter(|dir| {
            prefixes
                .iter()
                .any(|prefix| path_starts_with(dir, prefix))
        })
        .cloned()
        .collect()
}

/// `prefixes` 里一个监控目录都没命中的那些（口径同 [`hot_dirs_among`]）。
///
/// 收窄配置最典型的失效形态是**部分失效**：写对了三条、第四条拼错（盘符大小写、
/// 尾部分隔符、`*000` 写成了 `000`）。那时 `hot` 非空，一切照常工作，只是漏掉的那个
/// 目录一直在全量轮询里陪跑——不报错，只变慢，而慢很难归因到一个前缀的拼写。
/// 这个函数把「哪几条没生效」挑出来，告警才有内容可说。
pub(crate) fn unmatched_prefixes(watch_dirs: &[PathBuf], prefixes: &[PathBuf]) -> Vec<PathBuf> {
    prefixes
        .iter()
        .filter(|prefix| {
            !watch_dirs
                .iter()
                .any(|dir| path_starts_with(dir, prefix))
        })
        .cloned()
        .collect()
}

/// 热目录告警的按前缀去重（GitHub #160）。
///
/// `poll_watch_dirs` 每 `AIOS_WATCH_POLL_SECS`（默认 30s）跑一次，不去重的话一条
/// 写错的前缀一天刷 2880 行，日志里真正的新信息被淹掉。键用
/// [`crate::data_interface::project_paths::path_key`]（字面归一 + Windows 大小写
/// 不敏感），同一个前缀只报一次；进程内不重置——配置是环境变量，改它必然重启。
///
/// 走 `log::warn!` + `eprintln!` 双打：只有 log 的话现场控制台看不见退化已经发生
/// （与 [`crate::data_interface::project_paths::warn_unattributed_once`] 同一条纪律）。
/// 返回这一轮真正新报出来的条数，0 = 全都被去重挡掉（用例据此钉「同一条只报一次」）。
pub(crate) fn warn_hot_dirs_once(headline: &str, subjects: &[PathBuf], prefixes: &[PathBuf]) -> usize {
    static WARNED_HOT_MISS: std::sync::OnceLock<std::sync::Mutex<HashSet<String>>> =
        std::sync::OnceLock::new();
    let warned = WARNED_HOT_MISS.get_or_init(|| std::sync::Mutex::new(HashSet::new()));
    let Ok(mut warned) = warned.lock() else {
        return 0;
    };
    let fresh: Vec<String> = subjects
        .iter()
        .filter(|path| warned.insert(crate::data_interface::project_paths::path_key(path)))
        .map(|path| path.display().to_string())
        .collect();
    if fresh.is_empty() {
        return 0;
    }
    let msg = format!(
        "[watch] {headline}：{}（AIOS_WATCH_HOT_DIRS={:?}；同一条只报一次）",
        fresh.join("、"),
        prefixes
            .iter()
            .map(|prefix| prefix.display().to_string())
            .collect::<Vec<_>>()
    );
    log::warn!("{msg}");
    eprintln!("{msg}");
    fresh.len()
}

/// 头 60 字节读不到、或不是 dabacon 描述符页，都是 `None`（`DbBasicInfo::read` 的口径）。
pub(crate) fn try_parse_db_basic_info(path: &std::path::Path) -> Option<DbBasicInfo> {
    DbBasicInfo::read(path)
}

pub(crate) const MAX_CANDIDATE_BASIC_INFO_CACHE_ENTRIES: usize = 8192;

pub(crate) static CANDIDATE_BASIC_INFO_CACHE: std::sync::LazyLock<
    dashmap::DashMap<String, (u64, std::time::SystemTime, DbBasicInfo)>,
> = std::sync::LazyLock::new(dashmap::DashMap::new);

pub(crate) fn clear_candidate_basic_info_cache() {
    CANDIDATE_BASIC_INFO_CACHE.clear();
}

pub(crate) fn record_candidate_basic_info(
    path: &Path,
    file_size: u64,
    modified: Option<std::time::SystemTime>,
    info: Option<&DbBasicInfo>,
) {
    let key = crate::data_interface::project_paths::path_key(path);
    if file_size > 0
        && let Some(modified) = modified
        && let Some(info) = info
    {
        if CANDIDATE_BASIC_INFO_CACHE.len() >= MAX_CANDIDATE_BASIC_INFO_CACHE_ENTRIES {
            CANDIDATE_BASIC_INFO_CACHE.clear();
        }
        CANDIDATE_BASIC_INFO_CACHE.insert(key, (file_size, modified, info.clone()));
    } else {
        CANDIDATE_BASIC_INFO_CACHE.remove(&key);
    }
}

pub(crate) fn cached_db_basic_info_with<F>(
    path: &Path,
    file_size: u64,
    modified: Option<std::time::SystemTime>,
    parse_header: F,
) -> Option<DbBasicInfo>
where
    F: FnOnce(&Path) -> Option<DbBasicInfo>,
{
    let key = crate::data_interface::project_paths::path_key(path);
    if file_size > 0
        && let Some(modified) = modified
    {
        if let Some(hit) = CANDIDATE_BASIC_INFO_CACHE.get(&key)
            && hit.0 == file_size
            && hit.1 == modified
        {
            return Some(hit.2.clone());
        }
        let parsed = parse_header(path);
        record_candidate_basic_info(path, file_size, Some(modified), parsed.as_ref());
        return parsed;
    }
    CANDIDATE_BASIC_INFO_CACHE.remove(&key);
    parse_header(path)
}

#[derive(Debug)]
pub(crate) struct RefreshedHeaderAndSesno {
    pub(crate) info: Option<DbBasicInfo>,
    pub(crate) file_size: u64,
    pub(crate) modified_ms: Option<u128>,
    pub(crate) sesno: Result<u32, String>,
}

pub(crate) fn resolve_changed_file_header_and_sesno_with<FRead, FBasic>(
    path: &Path,
    fallback_file_size: u64,
    fallback_modified_ms: Option<u128>,
    read_header_and_sesno: FRead,
    parse_basic_info: FBasic,
) -> RefreshedHeaderAndSesno
where
    FRead: FnOnce(&Path) -> Result<(DbBasicInfo, u32), String>,
    FBasic: FnOnce(&Path) -> Option<DbBasicInfo>,
{
    match read_header_and_sesno(path) {
        Ok((fresh_info, sesno)) => {
            let (file_size, modified, modified_ms) = fs::metadata(path)
                .map(|m| {
                    (
                        m.len(),
                        m.modified().ok(),
                        crate::data_interface::cata_closure::metadata_modified_ms(&m),
                    )
                })
                .unwrap_or((fallback_file_size, None, fallback_modified_ms));
            record_candidate_basic_info(path, file_size, modified, Some(&fresh_info));
            RefreshedHeaderAndSesno {
                info: Some(fresh_info),
                file_size,
                modified_ms,
                sesno: Ok(sesno),
            }
        }
        Err(err) => {
            let fresh_info = parse_basic_info(path);
            if fresh_info.is_none() {
                CANDIDATE_BASIC_INFO_CACHE
                    .remove(&crate::data_interface::project_paths::path_key(path));
            }
            RefreshedHeaderAndSesno {
                info: fresh_info,
                file_size: fallback_file_size,
                modified_ms: fallback_modified_ms,
                sesno: Err(err),
            }
        }
    }
}

pub(crate) fn sys_meta_escalation_detail(
    state: Option<&crate::data_interface::dbnum_state::DbnumState>,
    project: &str,
    path: &Path,
    db_type: &str,
    file_size: u64,
    sesno: Option<&Result<u32, String>>,
) -> String {
    match (sesno, state) {
        (Some(Err(err)), _) => format!("sesno_err={err}"),
        (None, _) => "sesno=none".to_string(),
        (Some(Ok(_)), None) => "watermark=missing".to_string(),
        (Some(Ok(file_latest_sesno)), Some(state)) => {
            let mut reasons = Vec::new();
            let stored = PathBuf::from(&state.file_path);
            if crate::data_interface::project_paths::path_key(&stored)
                != crate::data_interface::project_paths::path_key(path)
            {
                reasons.push(format!("path={}->{}", stored.display(), path.display()));
            }
            if !state.owner_project.trim().is_empty()
                && !state.owner_project.trim().eq_ignore_ascii_case(project.trim())
            {
                reasons.push(format!("project={}->{}", state.owner_project, project));
            }
            if !state.db_type.eq_ignore_ascii_case(db_type) {
                reasons.push(format!("type={}->{}", state.db_type, db_type));
            }
            if state.file_size != file_size {
                reasons.push(format!("size={}->{}", state.file_size, file_size));
            }
            if state.file_latest_sesno != *file_latest_sesno as i32
                || state.applied_sesno != *file_latest_sesno as i32
            {
                reasons.push(format!(
                    "sesno=applied:{}/observed:{}->file:{}",
                    state.applied_sesno, state.file_latest_sesno, file_latest_sesno
                ));
            }
            if reasons.is_empty() {
                "state_mismatch".to_string()
            } else {
                reasons.join(", ")
            }
        }
    }
}

/// 快道单文件预取：单次 `fs::metadata` 判定类型并取文件戳，目录条目（例如监控目录
/// `*000` 本体触发的 OS 事件）直接忽略返回 `None`，避免误当成「读不到库文件头」而
/// 升格整面重扫；已删除/不可达文件仍返回 `Some(info: None)` 交给快道升格裁决。
/// 普通文件命中 `(file_size, modified)` 缓存时跳过 `File::open` 60 字节头读。
pub(crate) fn prefetch_changed_file_with<F>(path: PathBuf, parse_header: F) -> Option<FetchedChangedFile>
where
    F: FnOnce(&Path) -> Option<DbBasicInfo>,
{
    let Ok(meta) = fs::metadata(&path) else {
        CANDIDATE_BASIC_INFO_CACHE.remove(&crate::data_interface::project_paths::path_key(&path));
        return Some(FetchedChangedFile {
            path,
            file_size: 0,
            modified_ms: None,
            info: None,
            sesno: None,
        });
    };
    if meta.is_dir() {
        return None;
    }
    if !meta.is_file() {
        return Some(FetchedChangedFile {
            path,
            file_size: 0,
            modified_ms: None,
            info: None,
            sesno: None,
        });
    }
    let file_size = meta.len();
    let modified = meta.modified().ok();
    let modified_ms = crate::data_interface::cata_closure::metadata_modified_ms(&meta);
    let info = cached_db_basic_info_with(&path, file_size, modified, parse_header);
    Some(FetchedChangedFile {
        path,
        file_size,
        modified_ms,
        info,
        sesno: None,
    })
}

/// `IncrementManager::owning_project` 的纯函数版：不挂 `self`，blocking 线程池里
/// 的目录扫描也能用它（远程共享盘上枚举与读头都是 SMB 往返，不能睡在 async
/// worker 上做）。
pub(crate) fn owning_project_of(db_option: &DbOption, path: &std::path::Path) -> String {
    crate::data_interface::project_paths::project_of_path(path).unwrap_or_else(|| {
        let fallback = db_option.project_name.clone();
        crate::data_interface::project_paths::warn_unattributed_once(path, &fallback);
        fallback
    })
}

/// 枚举监控目录、收集候选文件并**并发**读基础头，在纯内存中归并出 DICT/CATA 清单。
/// 仅供 [`AiosDBManager::catalogue_manifest_for_dirs`] 与 `sweep_dirs` 共用同一份 `dir_facts`。
pub(crate) fn catalogue_manifest_from_facts(
    db_option: &DbOption,
    dir_facts: &[DirSweepFacts],
) -> (
    HashSet<PathBuf>,
    Vec<crate::data_interface::initialization_phase::PhaseBlocker>,
    Vec<String>,
    Vec<(String, u32, PathBuf)>,
    Vec<(String, u32, String, PathBuf)>,
) {
    let closure_projects = crate::data_interface::project_paths::project_names(db_option);
    let project_priority = crate::options::catalogue_project_priority();
    catalogue_manifest_from_facts_with(db_option, dir_facts, &closure_projects, &project_priority)
}

pub(crate) fn catalogue_manifest_from_facts_with(
    db_option: &DbOption,
    dir_facts: &[DirSweepFacts],
    closure_projects: &[String],
    project_priority: &[String],
) -> (
    HashSet<PathBuf>,
    Vec<crate::data_interface::initialization_phase::PhaseBlocker>,
    Vec<String>,
    Vec<(String, u32, PathBuf)>,
    Vec<(String, u32, String, PathBuf)>,
) {
    use crate::data_interface::initialization_phase::{
        CatalogueCandidate, DataPhase, PhaseBlocker, select_catalogue_candidates,
    };

    let mut by_type: HashMap<&'static str, Vec<CatalogueCandidate>> = HashMap::new();
    let mut blockers = Vec::new();
    let mut shadowed = Vec::new();
    let mut dependency_identities = Vec::new();
    for dir in dir_facts {
        for error in &dir.walk_errors {
            blockers.push(PhaseBlocker::new(
                DataPhase::Meta,
                format!("目录清单不可读 {}: {error}", dir.watch_dir.display()),
            ));
        }
        let project = owning_project_of(db_option, &dir.watch_dir);
        for cand in &dir.candidates {
            let Some(info) = &cand.info else {
                // 已知必备数据库认得出库号，只挡它自己；未知身份的才退成无库号阻断。
                let blocker = PhaseBlocker::new(
                    DataPhase::Meta,
                    format!("候选数据库头不可读: {}", cand.path.display()),
                );
                let blocker = if let Some(known) =
                    crate::data_interface::essential_data::known_at(&cand.path)
                {
                    blocker.scoped_to(known.dbnum).with_project(project.clone())
                } else {
                    blocker
                };
                blockers.push(blocker);
                continue;
            };
            dependency_identities.push((
                project.clone(),
                info.db_no,
                info.db_type.clone(),
                cand.path.clone(),
            ));
            let db_type = if info.db_type.eq_ignore_ascii_case("DICT") {
                "DICT"
            } else if info.db_type.eq_ignore_ascii_case("CATA") {
                "CATA"
            } else {
                continue;
            };
            by_type
                .entry(db_type)
                .or_default()
                .push(CatalogueCandidate {
                    project: project.clone(),
                    dbnum: info.db_no,
                    path: cand.path.clone(),
                });
        }
    }

    let identity_by_path = dependency_identities
        .into_iter()
        .map(|entry| (entry.3.clone(), entry))
        .collect::<HashMap<_, _>>();
    let identity_families = crate::data_interface::extract_family::collapse_extract_families(
        identity_by_path
            .values()
            .map(|(project, dbnum, _, path)| (project.clone(), *dbnum, path.clone())),
    );
    let dependency_identities = identity_families
        .selected
        .into_iter()
        .filter_map(|selected| identity_by_path.get(&selected.leaf_path).cloned())
        .collect::<Vec<_>>();

    let mut selected = HashSet::new();
    let mut cata_dependencies = Vec::new();
    // 选主的项目集合是 MDB 闭包（ADR-078），不再是人手勾的 `included_projects`。
    for (db_type, phase) in [("DICT", DataPhase::Meta), ("CATA", DataPhase::Catalogue)] {
        let result = select_catalogue_candidates(
            by_type.remove(db_type).unwrap_or_default(),
            closure_projects,
            project_priority,
        );
        if result.blockers.is_empty() {
            selected.extend(
                result
                    .selected
                    .iter()
                    .map(|candidate| candidate.path.clone()),
            );
            if db_type == "CATA" {
                cata_dependencies.extend(result.selected.iter().map(|candidate| {
                    (
                        candidate.project.clone(),
                        candidate.dbnum,
                        candidate.path.clone(),
                    )
                }));
            }
        }
        for candidate in result.shadowed {
            shadowed.push(format!(
                "{db_type}:{}:{}:{}",
                candidate.dbnum,
                candidate.project,
                candidate.path.display()
            ));
            sweep_log::note(format!(
                "[manifest] {db_type} dbnum={} 的 {} 被项目优先级遮蔽: {}",
                candidate.dbnum,
                candidate.project,
                candidate.path.display()
            ));
        }
        blockers.extend(
            result
                .blockers
                .into_iter()
                .map(|blocker| blocker.into_phase(phase)),
        );
    }
    (
        selected,
        blockers,
        shadowed,
        cata_dependencies,
        dependency_identities,
    )
}

/// 纯内存中按已解析的 `dir_facts` 归并抽取家族，不再重走目录枚举与读头。
pub(crate) fn collapse_extract_families_from_facts<'a>(
    db_option: &DbOption,
    dir_facts: impl IntoIterator<Item = &'a DirSweepFacts>,
) -> crate::data_interface::extract_family::CollapseResult {
    crate::data_interface::extract_family::collapse_extract_families(
        dir_facts.into_iter().flat_map(|dir| {
            let project = owning_project_of(db_option, &dir.watch_dir);
            dir.candidates.iter().filter_map(move |cand| {
                let info = cand.info.as_ref()?;
                Some((project.clone(), info.db_no, cand.path.clone()))
            })
        }),
    )
}

/// 文件事件快道的裁决：处理完了，或某份文件落在快道答不了的形状上、升格整面重扫。
pub(crate) enum DirtySweepVerdict {
    /// 变了的文件都过了一遍管线（含跳过/阻断），本轮事件消化完。
    Done,
    /// 快道答不了的形状（SYS meta / 同批同号 / 身份冲突 / 读不到头 / 无家族判决）：
    /// 原因随行，调用方升格为整面重扫——它才是那个看全集的裁决者。
    Escalate(String),
}

/// 一轮 sweep 的候选文件事实：路径 + 主干名 + 文件大小 + 修改时间戳 + 基础头信息。
pub(crate) struct SweepCandidate {
    pub(crate) path: PathBuf,
    pub(crate) file_name: String,
    pub(crate) file_size: u64,
    pub(crate) modified_ms: Option<u128>,
    pub(crate) info: Option<DbBasicInfo>,
}

/// 一个监控目录的事实：候选条目 + 枚举时读不动的条目。
pub(crate) struct DirSweepFacts {
    pub(crate) watch_dir: PathBuf,
    pub(crate) candidates: Vec<SweepCandidate>,
    pub(crate) walk_errors: Vec<String>,
}

/// 远端文件 I/O 并发闸：SMB/WAN 上几百个 spawn_blocking 同时 open 会把服务端
/// 会话或客户端重定向器打满，表现为读全体挂起、blocking 线程与 async worker
/// 一起停摆（/health 整体无应答）。permit 在 async 侧排队——等待不占 worker
/// 也不占 blocking 线程，只有真正跑文件 I/O 的那 N 个任务在 SMB 上。
/// 许可数可用 `AIOS_REMOTE_IO_PERMITS` 调（默认 16）。
pub(crate) fn remote_io_permits() -> Arc<tokio::sync::Semaphore> {
    static PERMITS: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    PERMITS
        .get_or_init(|| {
            let permits = std::env::var("AIOS_REMOTE_IO_PERMITS")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(16)
                .max(1);
            Arc::new(tokio::sync::Semaphore::new(permits))
        })
        .clone()
}

/// 在远端 I/O 闸内跑一段同步文件操作：先占 permit（async 侧排队），再进
/// blocking 池执行，permit 随 guard 离开作用域归还。
pub(crate) async fn remote_io<T, F>(work: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let permits = remote_io_permits();
    // 闸从不关闭，acquire_owned 只会因关闭失败——不会发生。
    let permit = permits.acquire_owned().await.expect("remote io gate closed");
    let join = tokio::task::spawn_blocking(work);
    let result = join.await;
    drop(permit);
    match result {
        Ok(value) => value,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

/// 与 [`remote_io`] 共用同一把远端 I/O 并发闸，但 blocking 线程异常退出时
/// 返回 `Err` 而不是在 async 侧 `resume_unwind`——给「枚举/扫盘失败时整轮返回错误、
/// 不装空清单也不刷新判决缓存」的调用方使用（GitHub #167）。
pub(crate) async fn try_remote_io<T, F>(work: F) -> anyhow::Result<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let permits = remote_io_permits();
    let permit = permits.acquire_owned().await.expect("remote io gate closed");
    let join = tokio::task::spawn_blocking(work);
    let result = join.await;
    drop(permit);
    result.map_err(|error| anyhow::anyhow!("远端 I/O 阻塞线程异常退出: {error}"))
}

#[cfg(test)]
pub(crate) static TEST_FORCE_DIR_SWEEP_PANIC_DIR: std::sync::Mutex<Option<PathBuf>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) static TEST_FORCE_HEADER_READ_PANIC_PATH: std::sync::Mutex<Option<PathBuf>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) static TEST_OVERRIDE_SWEEP_SCOPE: std::sync::Mutex<Option<(String, UpdateScope)>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn take_test_dir_sweep_panic(dirs: &[PathBuf]) -> bool {
    let mut slot = TEST_FORCE_DIR_SWEEP_PANIC_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot
        .as_ref()
        .is_some_and(|target| dirs.iter().any(|dir| dir == target))
    {
        *slot = None;
        true
    } else {
        false
    }
}

#[cfg(test)]
pub(crate) fn take_test_header_read_panic(path: &Path) -> bool {
    let mut slot = TEST_FORCE_HEADER_READ_PANIC_PATH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.as_ref().is_some_and(|target| target == path) {
        *slot = None;
        true
    } else {
        false
    }
}

/// 枚举监控目录、收集候选文件并**并发**读基础头与文件大小——整个收集是同步文件 I/O，
/// 在 blocking 池里做；逐文件读头与一次 `metadata()` 用 join_all 并发（排序在内存中
/// 按文件大小降序，大文件优先，不在 `WalkDir::sort_by` 期间重复调 `metadata()`）。
/// 远程共享盘上这一步是整轮 sweep 最贵的部分，并发度由 `remote_io_permits` 封顶。
///
/// 线程异常退出时**上浮错误**，不再降级成空候选：空候选与「这些目录里确实一个库都
/// 没有」长得一模一样，重扫会据此装一份空清单、宣告 `data_ready`，把整片库的阻断
/// 一起抹掉（GitHub #167 同一族）。调用方各自决定降级方式。
pub(crate) async fn collect_dir_sweep_facts(
    watch_dirs: &[PathBuf],
    origin: &str,
) -> anyhow::Result<Vec<DirSweepFacts>> {
    let dirs = watch_dirs.to_vec();
    let origin_owned = origin.to_string();
    let mut facts = match tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        if take_test_dir_sweep_panic(&dirs) {
            panic!("injected blocking dir enumeration panic for test");
        }
        dirs.into_iter()
            .map(|watch_dir| {
                let mut candidates = Vec::new();
                let mut walk_errors = Vec::new();
                for entry in WalkDir::new(&watch_dir).max_depth(INGEST_MAX_DEPTH) {
                    let dir_entry = match entry {
                        Ok(entry) => entry,
                        Err(error) => {
                            walk_errors.push(format!("{error}"));
                            continue;
                        }
                    };
                    let file_type = dir_entry.file_type();
                    let path = dir_entry.path();
                    if file_type.is_dir() || (file_type.is_symlink() && path.is_dir()) {
                        continue;
                    }
                    if !is_candidate_db_file(path) {
                        continue;
                    }
                    let Some(file_name) = path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .map(str::to_owned)
                    else {
                        println!(
                            "[{origin_owned}] 跳过无法解析文件名的条目: {}",
                            path.display()
                        );
                        continue;
                    };
                    candidates.push(SweepCandidate {
                        path: path.to_path_buf(),
                        file_name,
                        file_size: 0,
                        modified_ms: None,
                        info: None,
                    });
                }
                DirSweepFacts {
                    watch_dir,
                    candidates,
                    walk_errors,
                }
            })
            .collect::<Vec<_>>()
    })
    .await
    {
        Ok(facts) => facts,
        Err(error) => {
            anyhow::bail!("目录枚举线程异常退出（{origin}）: {error}");
        }
    };
    // 并发读头 + 单次 metadata：每个文件一个 try_remote_io future（permit 排队 + blocking 执行），
    // SMB 并发度由闸封顶；任一阻塞读头线程异常退出时整轮返回错误，不降级成空清单。
    let mut handles = Vec::new();
    for dir in &facts {
        for candidate in &dir.candidates {
            let path = candidate.path.clone();
            handles.push(try_remote_io(move || {
                #[cfg(test)]
                if take_test_header_read_panic(&path) {
                    panic!("injected blocking header read panic for test");
                }
                // 权威整扫永远真读磁盘 60 字节基础头，不因 SMB 10s 元数据缓存跳过；
                // 顺便刷新快道缓存，使随后的文件事件快道热启动。
                let info = try_parse_db_basic_info(&path);
                let (file_size, modified, modified_ms) = if info.is_some() {
                    fs::metadata(&path)
                        .map(|m| {
                            (
                                m.len(),
                                m.modified().ok(),
                                crate::data_interface::cata_closure::metadata_modified_ms(&m),
                            )
                        })
                        .unwrap_or((0, None, None))
                } else {
                    (0, None, None)
                };
                record_candidate_basic_info(&path, file_size, modified, info.as_ref());
                (file_size, modified_ms, info)
            }));
        }
    }
    let mut results = futures::future::join_all(handles).await.into_iter();
    for dir in &mut facts {
        for candidate in &mut dir.candidates {
            if let Some(res) = results.next() {
                let (file_size, modified_ms, info) = res.map_err(|error| {
                    anyhow::anyhow!("目录文件头读取线程异常退出（{origin}）: {error:#}")
                })?;
                candidate.file_size = file_size;
                candidate.modified_ms = modified_ms;
                candidate.info = info;
            }
        }
        // 大文件优先，与原遍历序一致，且在内存中排序、零额外 stat。
        dir.candidates.sort_by(|a, b| b.file_size.cmp(&a.file_size));
    }
    Ok(facts)
}

/// 预取的最新会话号表：键是文件路径，值是 `latest_sesno` 结果（错误串化，
/// `anyhow::Error` 不可 Clone）。主循环三个读头点（遮蔽 CATA、选中 CATA、入围
/// 设计库）在循环外一次并发读完，不再逐个串行等 SMB 往返。
pub(crate) type PrefetchedSesnos = HashMap<PathBuf, Result<u32, String>>;

pub(crate) async fn prefetch_latest_sesnos(paths: Vec<PathBuf>) -> PrefetchedSesnos {
    let handles = paths
        .into_iter()
        .map(|path| {
            remote_io(move || {
                (
                    path.clone(),
                    db_file_header::latest_sesno(&path).map_err(|e| format!("{e:#}")),
                )
            })
        })
        .collect::<Vec<_>>();
    futures::future::join_all(handles)
        .await
        .into_iter()
        .collect()
}

/// 取预取的会话号；预取漏了的路径（理论上不该有）回落到现场读，语义与原写法一致。
pub(crate) async fn prefetched_or_live_sesno(path: &Path, prefetched: &PrefetchedSesnos) -> anyhow::Result<u32> {
    if let Some(result) = prefetched.get(path) {
        return match result {
            Ok(sesno) => Ok(*sesno),
            Err(error) => Err(anyhow::anyhow!(error.clone())),
        };
    }
    let p = path.to_path_buf();
    remote_io(move || db_file_header::latest_sesno(&p))
        .await
}

/// 事件快道复用的最近一轮抽取家族判决（整面重扫时刷新）。没有它，单文件事件
/// 分不清「这是被叶子代表的抽取父文件」与「同号多文件」。
#[derive(Debug, Default, Clone)]
pub(crate) struct CachedExtractVerdicts {
    /// 被叶子代表的父文件与被精确副本遮蔽的别名：它们自己的事件不单独登记。
    pub(crate) represented: HashSet<PathBuf>,
    /// 文件名库号与头库号不一致 → (filename_dbnum, header_dbnum)。
    pub(crate) mismatches: HashMap<PathBuf, (u32, u32)>,
    /// 同项目内同号多文件 → (project, dbnum)。
    pub(crate) dupes: HashSet<(String, u32)>,
}

pub(crate) static LAST_EXTRACT_VERDICTS: std::sync::Mutex<Option<CachedExtractVerdicts>> =
    std::sync::Mutex::new(None);

pub(crate) fn cache_extract_verdicts(collapse: &crate::data_interface::extract_family::CollapseResult) {
    let mut represented: HashSet<PathBuf> = collapse.shadowed_parents.iter().cloned().collect();
    represented.extend(collapse.shadowed_aliases.iter().cloned());
    *LAST_EXTRACT_VERDICTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(CachedExtractVerdicts {
        represented,
        mismatches: collapse
            .mismatches
            .iter()
            .map(|m| {
                (
                    m.path.clone(),
                    (m.filename_dbnum, m.header_dbnum),
                )
            })
            .collect(),
        dupes: collapse.duplicate_keys.iter().cloned().collect(),
    });
}

pub(crate) fn cached_extract_verdicts() -> Option<CachedExtractVerdicts> {
    LAST_EXTRACT_VERDICTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// 一次 F6 扫描裁决在自动路径上的处置（ADR-021）。
///
/// 过去 `scan_and_check_file` 返回 `bool`（放行 / 阻断），回退默认整库重建后
/// 处置变成三种：回退既不放行（增量窗口不许接手）也不阻断（不等人），而是
/// 由调用方按首次导入形状入队一条重建批次，清库归 worker 执行体的冻结点复核。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScanGate {
    /// 无异常（或良性路径迁移）：照常走水位比对与增量发现。
    Proceed,
    /// 阻断类异常（类型变更 / 同号多文件 / 缺失 / 归属不符）或读状态失败：
    /// 本轮跳过，水位不动，等人处理。
    Blocked,
    /// 回退：按整库重建入队（applied=0 形状，窗口 1..file_latest），
    /// 扫描路径不删任何数据。
    Reinit,
}

/// [`AiosDBManager::scan_and_check_file`] 的完整回执：处置 + 本次观察登记之前的
/// 上一次扫描观察值。
///
/// 基线必须在这里随裁决一起带出来：`scan_and_check_file` 内部已经
/// `record_observation`，调用方事后再读 `dbnum_watermark` 拿到的只会是刚被
/// 推上去的新观察值——那正是 `merged_sesnos` 恒空的成因（先裁决，后落库）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScanCheck {
    pub gate: ScanGate,
    /// `merged_sesnos` 的基线（`ScanVerdict::previous_file_latest_sesno`）。
    /// 读状态失败的 `Blocked` 分支拿不到真值，按未登记口径填 0——阻断的库
    /// 不入队，这个值不会被消费。
    pub previous_observed_sesno: i32,
}

/// 裁决 → 处置的唯一映射（纯函数，好测）。逐类点名、不留 `_ =>` 兜底：新增
/// 一种异常时这里编译不过，作者必须显式决定它放行、阻断还是重建。
pub(crate) fn scan_gate_for(verdict: &crate::data_interface::dbnum_state::ScanVerdict) -> ScanGate {
    use crate::data_interface::dbnum_state::FileAnomaly;

    match &verdict.anomaly {
        None | Some(FileAnomaly::PathMigrated { .. }) => ScanGate::Proceed,
        Some(FileAnomaly::Rollback { .. }) => ScanGate::Reinit,
        Some(
            FileAnomaly::TypeChanged { .. }
            | FileAnomaly::Duplicate { .. }
            | FileAnomaly::Missing { .. }
            | FileAnomaly::ForeignProject { .. }
            | FileAnomaly::NameChanged { .. },
        ) => ScanGate::Blocked,
    }
}

/// 一轮 `sweep_dirs` 扫的是整个候选面，还是补挂后刚恢复的那几个目录。
///
/// 「MDB 声明了却没解析到文件」这一句只在整面重扫里成立：子集补扫压根没看其余
/// 目录，说那些库「没文件」是事实性错误，与 issue #10 那种嗓音混同同一性质。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SweepSurface {
    /// 全部监控目录（`sweep_watch_dirs`：init / reconcile / scope-refresh）。
    Full,
    /// 共享盘重挂轮补挂成功的那几个目录（`share-remount`）。
    RemountedSubset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChangedFileDisposition {
    DesignInScope,
    CatalogueObserve,
    SkipForeignOrOutOfScope,
    WatchExcluded,
    DebugExcluded,
    OutOfScope,
    InScopeSysMeta,
}

pub(crate) fn classify_changed_file_disposition(
    db_option: &DbOption,
    scope: &UpdateScope,
    project: &str,
    db_type: &str,
    db_no: u32,
) -> ChangedFileDisposition {
    if db_type.eq_ignore_ascii_case("CATA") {
        return ChangedFileDisposition::CatalogueObserve;
    }
    let in_scope = in_scope_with(db_option, scope, project, db_type, db_no);
    if !in_scope {
        if is_foreign_runtime_sys(db_option, project, db_type)
            || is_foreign_design_data(db_option, project, db_type)
        {
            return ChangedFileDisposition::SkipForeignOrOutOfScope;
        }
        if !watch_scope_admits(db_type, db_no) {
            return ChangedFileDisposition::WatchExcluded;
        }
        if !debug_scope_admits(db_type, db_no) {
            return ChangedFileDisposition::DebugExcluded;
        }
        return ChangedFileDisposition::OutOfScope;
    }
    if !db_type.eq_ignore_ascii_case("DESI") && !db_type.eq_ignore_ascii_case("ISOD") {
        return ChangedFileDisposition::InScopeSysMeta;
    }
    ChangedFileDisposition::DesignInScope
}

pub(crate) fn is_unchanged_sys_meta_state(
    state: &crate::data_interface::dbnum_state::DbnumState,
    project: &str,
    path: &Path,
    db_type: &str,
    file_size: u64,
    file_latest_sesno: u32,
) -> bool {
    let stored = PathBuf::from(&state.file_path);
    let same_path = crate::data_interface::project_paths::path_key(&stored)
        == crate::data_interface::project_paths::path_key(path);
    let same_project = state.owner_project.trim().is_empty()
        || state.owner_project.trim().eq_ignore_ascii_case(project.trim());
    same_path
        && same_project
        && state.db_type.eq_ignore_ascii_case(db_type)
        && state.file_size == file_size
        && state.file_latest_sesno == file_latest_sesno as i32
        && state.applied_sesno == file_latest_sesno as i32
}

/// E3D 运行期每次登录/退出都会往 `COMM`（`amscom`）追加 ~60KB 非会话态通信页，
/// 其 `file_latest_sesno` 始终停在已追平的 `applied_sesno`（如 1），且 `COMM`/`MISC`/
/// `GLB`/`GLOB` 既不承载 MDB 声明（`SYST`），也不参与 `DICT/CATA` 选主清单。
/// 路径/归属/类型不变、会话号未前进且文件只增不缩时，只在 Phase 2 刷入 `file_size`
/// 观察值，不触发 5 目录整面重扫。
pub(crate) fn is_runtime_sys_append_without_sesno_change(
    state: &crate::data_interface::dbnum_state::DbnumState,
    project: &str,
    path: &Path,
    db_type: &str,
    file_size: u64,
    file_latest_sesno: u32,
) -> bool {
    if !matches!(
        db_type.to_ascii_uppercase().as_str(),
        "COMM" | "MISC" | "GLB" | "GLOB"
    ) {
        return false;
    }
    let stored = PathBuf::from(&state.file_path);
    let same_path = crate::data_interface::project_paths::path_key(&stored)
        == crate::data_interface::project_paths::path_key(path);
    let same_project = state.owner_project.trim().is_empty()
        || state.owner_project.trim().eq_ignore_ascii_case(project.trim());
    same_path
        && same_project
        && state.db_type.eq_ignore_ascii_case(db_type)
        && file_size >= state.file_size
        && state.applied_sesno > 0
        && state.file_latest_sesno == file_latest_sesno as i32
        && state.applied_sesno == file_latest_sesno as i32
}

pub(crate) fn is_unchanged_caught_up_desi_state(
    state: &crate::data_interface::dbnum_state::DbnumState,
    project: &str,
    path: &Path,
    db_type: &str,
    file_size: u64,
    file_latest_sesno: u32,
) -> bool {
    let same_path = state.file_path == path.display().to_string();
    let same_project = !state.owner_project.trim().is_empty()
        && state.owner_project.trim().eq_ignore_ascii_case(project.trim());
    let same_type = state.db_type.eq_ignore_ascii_case(db_type);
    let same_size = state.file_size == file_size;
    let same_sesno = state.file_latest_sesno == file_latest_sesno as i32;
    let caught_up = state.initialized
        && state.applied_sesno > 0
        && file_latest_sesno as i32 == state.applied_sesno;
    same_path && same_project && same_type && same_size && same_sesno && caught_up
}

pub(crate) struct FetchedChangedFile {
    pub(crate) path: PathBuf,
    pub(crate) file_size: u64,
    pub(crate) modified_ms: Option<u128>,
    pub(crate) info: Option<DbBasicInfo>,
    pub(crate) sesno: Option<Result<u32, String>>,
}

pub(crate) async fn precompute_locator_fingerprints_from_facts(
    dir_facts: &[DirSweepFacts],
    watch_dirs: &[PathBuf],
    surface: SweepSurface,
    cata_dependencies: &[(String, u32, PathBuf)],
    dependency_identities: &[(String, u32, String, PathBuf)],
) -> HashMap<PathBuf, String> {
    let mut known_existing = HashSet::new();
    let mut known_file_fingerprints = HashMap::new();
    let mut all_dirs_walked_cleanly = true;
    for dir in dir_facts {
        if !dir.walk_errors.is_empty() {
            all_dirs_walked_cleanly = false;
        }
        for cand in &dir.candidates {
            known_existing.insert(cand.path.clone());
            if cand.info.is_some() && cand.file_size > 0 && cand.modified_ms.is_some() {
                known_file_fingerprints.insert(
                    cand.path.clone(),
                    crate::data_interface::cata_closure::format_file_fingerprint(
                        cand.file_size,
                        cand.modified_ms,
                    ),
                );
            }
        }
    }

    let mut precomputed = if surface == SweepSurface::RemountedSubset {
        crate::data_interface::cata_closure::dependency_manifest_fingerprints_snapshot()
    } else {
        HashMap::new()
    };

    let mut paths_to_compute = Vec::new();
    let mut seen_paths = HashSet::new();
    for path in cata_dependencies
        .iter()
        .map(|(_, _, path)| path)
        .chain(dependency_identities.iter().map(|(_, _, _, path)| path))
    {
        if !seen_paths.insert(path.clone()) {
            continue;
        }
        let in_scanned_dirs = surface == SweepSurface::Full
            || watch_dirs.iter().any(|dir| path_starts_with(path, dir));
        if in_scanned_dirs || !precomputed.contains_key(path) {
            paths_to_compute.push(path.clone());
        }
    }

    if !paths_to_compute.is_empty() {
        let computed = remote_io(move || {
            let existing_ref = all_dirs_walked_cleanly.then_some(&known_existing);
            crate::data_interface::cata_closure::locator_fingerprints_for_paths(
                &paths_to_compute,
                existing_ref,
                Some(&known_file_fingerprints),
            )
        })
        .await;
        precomputed.extend(computed);
    }

    precomputed
}

pub(crate) async fn probe_existing_dirs(dirs: Vec<PathBuf>) -> HashSet<PathBuf> {
    let mut seen = HashSet::new();
    let mut handles = Vec::new();
    for dir in dirs {
        if !seen.insert(dir.clone()) {
            continue;
        }
        handles.push(remote_io(move || {
            let exists = dir.is_dir();
            (dir, exists)
        }));
    }
    futures::future::join_all(handles)
        .await
        .into_iter()
        .filter_map(|(dir, exists)| exists.then_some(dir))
        .collect()
}

/// 释放进程内各读/生成缓存长期持有的源文件句柄（`DirectTreeProvider` /
/// `ElementAttributeProvider` / `MdbReadProvider` / `GENERATION_INPUT_CACHE` /
/// `HISTORICAL_INPUT_CACHE` / `WINDOW_PLAN_CACHE`）。
///
/// 共享盘断线期间若仍挂着已失效的 `std::fs::File` 句柄，Windows SMB2 + 内核缓存管理器
/// 会继续把断线前缓存的页或 EOF 喂给后续新开的 `File::open`，导致重挂补扫读到旧 sesno
/// 或短读失败。失联时立即释放、补扫前再清一次，才能保证 `share-remount` 看到最新文件头。
pub(crate) async fn release_cached_source_handles() {
    clear_candidate_basic_info_cache();
    let tree_cleared = crate::data_interface::direct_tree::invalidate_all().await;
    let attr_cleared = crate::data_interface::element_attributes::invalidate_all().await;
    let read_views_cleared = crate::data_interface::mdb_read_store::invalidate_all().unwrap_or(0);
    let model_inputs_cleared =
        crate::fast_model::e3d_model_service::forget_all_cached_db_handles();
    if tree_cleared + attr_cleared + read_views_cleared + model_inputs_cleared > 0 {
        println!(
            "[watch] 已释放缓存的源文件句柄（tree={tree_cleared}, attr={attr_cleared}, read_view={read_views_cleared}, model_input={model_inputs_cleared}），避免共享盘重连后读到陈旧文件缓存"
        );
    }
}

