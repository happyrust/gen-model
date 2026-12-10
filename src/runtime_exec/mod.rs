/// 一个 dbnum 初始化的编排（ADR-077）：解析 ∥ 生成 ∥ 两条写入 lane → 核对 → 一笔收尾。
pub mod dbnum_initialize;
pub mod db_manager_host;

pub mod increment_host;

pub mod increment_manager;

pub mod sweep_log;

pub mod increment_pipeline;
#[cfg(test)]
#[path = "tests/issue10_direct_add_node.rs"]
mod issue10_direct_add_node;

pub mod window_repair;

pub mod model_refresh;
/// 强制范围重生成（先删后生成）的未完成留痕（issue #59）：水位不跟着那一删退，进程死在中途时
pub mod model_scope_regen;
pub mod scope_regen_ledger;

/// memory-routed 库的整库即时生成：冻结根快照、任务 single-flight 与 ready-roots 对账。
pub mod model_dbnum_ensure;

/// dbnum 任务收尾的一笔控制面事务：数据 / 模型 / 房间水位 + 写入标记，事实全来自任务内存
/// （ADR-071 D3）。
pub mod task_end;

/// 一个 dbnum 任务这一版攒下的副作用集合（空间刷新 / 删除、房间清边）——内存里的那本，
/// 替掉「文件轮次」那一行的写进去又读回来（ADR-071 D1）。
pub(crate) mod task_effects;

pub mod manual_update;
pub mod model_records;
pub mod model_scope_ops;
pub mod on_demand_model;
pub mod runtime_loops;
pub mod runtime_status;

/// 节点缺数据时、经人确认后带出所属库整库入库（Spec 041，ADR-103）：判定「库里有没有这个节点的数据」
/// 与入队前的只读检查，生成预检与 `POST /api/v1/node/data-ingest` 共用。
pub mod node_generate_ingest;

/// 整库解析保存那一趟的入库进度（Spec 041）：任务上下文里的一组计数 + 每秒抄进任务行的采样器。
pub(crate) mod ingest_progress;

/// 投影删除的入口：根锁 → 库级生成锁 → 结算受影响的根 → 墓碑 → 删除提交，锁序只在这里定。
pub(crate) mod projection_removal;


// `sync_publisher` 2026-11-23 随 feature `mqtt` 退役。

pub mod delete_helper;

/// 清理模型「一并删网格文件」那一格：一片范围引用过的内容寻址几何（`inst_geo` 行 + `.mesh`）
/// 的收集与删除。已是 `pub mod`：`on_demand_model::clear_model_scope` /
/// `fast_delete::wipe_dbnum_model_face` 与外部绑定 `aios-py`（`model.delete_subtree` /
/// `model.delete_dbnum`）都调用它；HTTP 层只传 `ClearGeometry` 开关。
pub mod mesh_purge;

/// ADR-053 direct 模式的取数底座：按 dbnum 池化 e3d-io 引擎、钉在各库
/// `applied_sesno` 上，直接从 db 文件取元素属性，不经 SurrealDB。
pub mod db_tree;

/// Core3D 粒度/去重规则的可执行参考模型。**不在生产路径上**——它是给
#[cfg(test)]
#[path = "tests/core3d_reference.rs"]
mod core3d_reference;

/// 启动期模型覆盖复核：模型水位 ↔ 数据水位对齐，落后的库排 `model_sesno → 文件最新` 的
pub mod startup_reconcile;

/// 生成器身份核对（GitHub #73）：水位行的库级落款 `model_generator` 与本进程指纹不一致就整库排
/// `ModelOnly` 起点 0（启动复核与 `update/execute` 两个入口）。
pub mod generator_reconcile;
pub mod model_rebuild;

pub mod batch_types;
pub mod task_context;
pub mod batch_worker;

pub mod batch_failure_log;
/// 持久层逐表对拍与「mem:// 实例 + 生产 schema」的中性载体（与暂存无关，P3 不删）。
#[cfg(test)]
#[path = "tests/table_parity.rs"]
pub(crate) mod table_parity;

/// 生产 schema 的安装口（启动序列同一套 DEFINE）：探针与上面那个测试载体共用。
pub mod schema_install;

/// 直写版崩溃重放对拍（ADR-056 实施约束 3 / spec 035 T171）：窗口语句批中途中止 →
#[cfg(test)]
#[path = "tests/direct_window_replay_parity.rs"]
mod direct_window_replay_parity;

/// 删除投影的现行契约：统一删除入口接手前后都要成立。
#[cfg(test)]
#[path = "tests/projection_removal_contract.rs"]
mod projection_removal_contract;

/// 写语句的校验和估行。原来是 `staging/replay_safe.rs`，暂存窗口退役后搬出来。
pub(crate) mod candidate_probe;

/// old-pdms-io 退出护栏（`docs/plans/2026-09-03-old-pdms-io-retirement-inventory.md` §0；
/// 1. 根 `Cargo.toml` 与 `python/Cargo.toml` 不得声明 `pdms_io` 依赖、`[patch]` 或任何
/// 2. `src/`、`tests/`、`python/src/` 的**代码行**不得出现 `pdms_io::` / `use pdms_io`，
/// 依赖图那一条（`cargo tree --workspace -i pdms_io` 必须匹配不到任何包）由
#[cfg(test)]
mod legacy_pdms_io_guard {
    use std::path::{Path, PathBuf};

    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read source dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }

    /// 只认代码：注释行、以及字符串字面量里的 `"pdms_io::"`（本护栏自己的禁词表）不算。
    fn code_mentions(line: &str, needle: &str) -> bool {
        let code = line.trim_start();
        !code.starts_with("//")
            && code
                .match_indices(needle)
                .any(|(at, _)| !code[..at].ends_with('"'))
    }

    fn manifest_lines_mentioning(manifest: &str, needles: &[&str]) -> Vec<String> {
        manifest
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .filter(|line| needles.iter().any(|needle| line.contains(needle)))
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn no_manifest_declares_old_pdms_io_or_its_feature_gates() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        for manifest in ["Cargo.toml", "python/Cargo.toml"] {
            let text = std::fs::read_to_string(root.join(manifest)).expect(manifest);
            let hits = manifest_lines_mentioning(
                &text,
                &["pdms_io", "old-pdms-io", "legacy_pdms_io", "legacy_session_replay", "debug_parse",],
            );
            assert!(hits.is_empty(), "{manifest} 仍声明 old-pdms-io 或它的 feature 门（2026-09-04 起一处都不许有）：{hits:#?}");
        }
    }

    #[test]
    fn no_source_mentions_old_pdms_io_even_behind_a_feature_gate() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        for dir in ["src", "tests", "python/src"] {
            rust_files(&root.join(dir), &mut files);
        }
        assert!(files.len() > 50, "源码枚举失败，只找到 {} 个 .rs", files.len());
        let needles = [
            "pdms_io::",
            "use pdms_io",
            "feature = \"legacy_pdms_io\"",
            "feature = \"legacy_session_replay\"",
        ];
        let mut leaks = Vec::new();
        for file in files {
            let source = std::fs::read_to_string(&file).expect("read source");
            let hit = source
                .lines()
                .enumerate()
                .find(|(_, line)| needles.iter().any(|needle| code_mentions(line, needle)));
            if let Some((index, line)) = hit {
                let relative = file
                    .strip_prefix(root)
                    .unwrap_or(&file)
                    .display()
                    .to_string()
                    .replace('\\', "/");
                leaks.push(format!("{relative}:{}: {}", index + 1, line.trim()));
            }
        }
        assert!(leaks.is_empty(), "这些文件仍引用 old-pdms-io 或它的 feature 门（数据面只许走 e3d-io / ele_ops；对拍以 E3D TTY 为准）：{leaks:#?}");
    }
}

/// old-parse-pdms-db 退出护栏（`docs/plans/2026-09-04-parse-pdms-db-retirement-inventory.md` B9；
/// 1. 根 `Cargo.toml` 与 `python/Cargo.toml` 不得声明 `parse_pdms_db` 依赖、`[patch]` 或
/// 2. `src/`、`tests/`、`python/src/` 的**代码行**不得出现 `parse_pdms_db::` / `use parse_pdms_db`，
/// `scripts/Check-LegacyParsePdmsDb.ps1` 判。基线全量解析已收敛成 e3d-io 退化窗口
/// （`e3d_collector::stream_baseline` + `versioned_db::baseline`），`member_prune` 整个文件删除；
#[cfg(test)]
mod legacy_parse_pdms_db_guard {
    use std::path::{Path, PathBuf};

    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read source dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }

    fn code_mentions_any(line: &str, needles: &[&str]) -> bool {
        let code = line.trim_start();
        !code.starts_with("//")
            && needles.iter().any(|needle| {
                code.match_indices(needle)
                    .any(|(at, _)| !code[..at].ends_with('"'))
            })
    }

    fn relative(root: &Path, file: &Path) -> String {
        file.strip_prefix(root)
            .unwrap_or(file)
            .display()
            .to_string()
            .replace('\\', "/")
    }

    fn manifest_lines_mentioning(manifest: &str, needles: &[&str]) -> Vec<String> {
        manifest
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .filter(|line| needles.iter().any(|needle| line.contains(needle)))
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn no_manifest_declares_old_parse_pdms_db_or_its_feature_gate() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        for manifest in ["Cargo.toml", "python/Cargo.toml"] {
            let text = std::fs::read_to_string(root.join(manifest)).expect(manifest);
            let hits = manifest_lines_mentioning(&text, &["parse_pdms_db", "old-parse-pdms-db", "legacy_parse_pdms_db"]);
            assert!(hits.is_empty(), "{manifest} 仍声明 old-parse-pdms-db 或它的 feature 门（2026-09-04 起一处都不许有）：{hits:#?}");
        }
    }

    #[test]
    fn no_source_mentions_old_parse_pdms_db_even_behind_a_feature_gate() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        for dir in ["src", "tests", "python/src"] {
            rust_files(&root.join(dir), &mut files);
        }
        assert!(files.len() > 50, "源码枚举失败，只找到 {} 个 .rs", files.len());
        const NEEDLES: [&str; 3] = [
            "parse_pdms_db::",
            "use parse_pdms_db",
            "feature = \"legacy_parse_pdms_db\"",
        ];
        let mut leaks = Vec::new();
        for file in files {
            let source = std::fs::read_to_string(&file).expect("read source");
            let hit = source
                .lines()
                .enumerate()
                .find(|(_, line)| code_mentions_any(line, &NEEDLES));
            if let Some((index, line)) = hit {
                leaks.push(format!("{}:{}: {}", relative(root, &file), index + 1, line.trim()));
            }
        }
        assert!(
            leaks.is_empty(),
            "这些文件仍引用 old-parse-pdms-db 或它的 feature 门（文件头走 db_file_header::DbBasicInfo、\
             元素记录走 runtime_exec::ele_data::EleData、noun 字典走 noun_dict、索引 / 属性走 e3d-io；\
             对拍以 E3D TTY 为准）：{leaks:#?}"
        );
    }

    /// `DbBasicData` 是 `parse_db_basic_data` 的产物，`member_prune` 是补链轮的事后裁决——
    /// 两样都只有旧基线有。e3d-io 退化窗口一个都不经过（收集走 `e3d_collector::stream_baseline`，
    /// `versioned_db/baseline_ingest.rs`（`sync_total_async_threaded` 壳退役），`database.rs`
    #[test]
    fn the_baseline_orchestration_has_no_legacy_parser_intermediates() {
        const INTERMEDIATES: [&str; 2] = ["DbBasicData", "member_prune"];
        const FILES: [&str; 2] = ["src/versioned_db/baseline_ingest.rs", "src/versioned_db/database.rs",];
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut leaks = Vec::new();
        for file in FILES {
            let source = std::fs::read_to_string(root.join(file)).expect("read baseline source");
            leaks.extend(
                source
                    .lines()
                    .enumerate()
                    .filter(|(_, line)| code_mentions_any(line, &INTERMEDIATES))
                    .map(|(index, line)| format!("{file}:{}: {}", index + 1, line.trim())),
            );
        }
        assert!(leaks.is_empty(), "基线编排退回了 legacy 解析器的中间态：{leaks:#?}");
    }

    /// SYS 元数据不许再长出第二条专用引导（2026-09-07 `bin/sync_sys_only` 退役）。
    /// 首轮重扫当普通库入队首载（`needs_initial_load` 对 SYS meta 同样成立）、watcher 按会话增量追；
    /// 不起服务的规格工具走 `AiosDBManager::initialize_project_sys_metadata`——与首载**同一个**
    /// `initialize_dbnum_baseline`。再开一条只灌 SYS 的路，就会有两套「什么时候算已初始化」的判据，
    /// 而那正是 `bootstrap_sys_metadata` 当年的形状：它谁的水位都不看、调用即整库重灌。
    /// （`ssc.rs` / `mdb.rs` / `metadata.rs` / `pcf/*` / `plug_in/*` / `api/*` …，`lib.rs` 里
    #[test]
    fn no_manifest_declares_sqlx_or_the_sql_feature() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        for manifest in ["Cargo.toml", "python/Cargo.toml"] {
            let path = root.join(manifest);
            if !path.exists() {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect(manifest);
            let hits = manifest_lines_mentioning(&text, &["sqlx", "sql = ["]);
            assert!(hits.is_empty(), "{manifest} 仍声明 sqlx / `sql` feature（2026-09-07 退役，持久层只有 SurrealDB）：{hits:#?}");
        }
    }

    /// 钉两件事：那个 bin 的文件不许回来，`initialize_project_sys_metadata` 的库前提（只补没有水位的）
    #[test]
    fn sys_metadata_has_no_bootstrap_of_its_own() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(
            !root.join("src/bin/sync_sys_only.rs").exists(),
            "bin/sync_sys_only 已退役（ADR-058 D8 实施注记四）：SYS 元数据由初始化与增量两条常规路负责，\
             不许再开一条只灌 SYS 的引导"
        );
        let manual_update =
            std::fs::read_to_string(root.join("src/runtime_exec/manual_update.rs")).expect("read manual_update");
        let body = manual_update
            .split_once("pub async fn initialize_project_sys_metadata(")
            .expect("SYS 元数据入口不在了：它是规格工具唯一的那条路")
            .1
            .split_once("\n    pub(crate) async fn initialize_dbnum_baseline(")
            .expect("baseline entry follows").0;
        assert!(
            body.contains("dbnum_state::applied_sesno") && body.contains("applied > 0"),
            "SYS 元数据入口必须只补**还没有水位**的库——已有水位的后续会话归 watcher 增量，\
             在这里重灌就是第二套初始化判据"
        );
    }

    #[test]
    fn all_attr_info_is_retired() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(
            !root.join(concat!("all_attr_info", ".json")).exists(),
            "静态属性表已退役，根目录不应再保留该文件"
        );
        assert!(
            !root.join("resource/dict").join(concat!("attr_types", ".json")).exists(),
            "静态语义表已退役，resource/dict 下不应再保留该文件"
        );
        let mut files = Vec::new();
        for dir in ["src", "crates", "tests", "python/src"] {
            let path = root.join(dir);
            if path.is_dir() {
                rust_files(&path, &mut files);
            }
        }
        assert!(files.len() > 50, "源码枚举失败，只找到 {} 个 .rs", files.len());
        let needles = [
            concat!("get_default_", "pdms_db_info"),
            concat!("all_attr_info", ".json"),
            concat!("attr_types", ".json"),
        ];
        let mut leaks = Vec::new();
        for file in files {
            let source = std::fs::read_to_string(&file).expect("read source");
            for (index, line) in source.lines().enumerate() {
                let code = line.trim_start();
                if !code.starts_with("//") && needles.iter().any(|needle| code.contains(needle)) {
                    leaks.push(format!("{}:{}: {}", relative(root, &file), index + 1, code));
                }
            }
        }
        assert!(
            leaks.is_empty(),
            "这些代码行仍引用退役的静态表或旧全局表接口（语义类型统一走 aios_e3d_record::attr_types）：{leaks:#?}"
        );
    }
}
pub mod fast_delete;
pub mod storage_upgrade;
/// 节点模型状态与生成预检（ADR-099）：生成过没有、是不是最新、要生成多少——按需算，不落库。
pub mod node_model_status;
pub mod dbnum_consistency;
pub mod window_landing;
pub mod room_rebuild;
