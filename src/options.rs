use aios_core::options::DbOption;
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// 扩展DbOption，添加异地部署相关的配置
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DbOptionExt {
    #[serde(flatten)]
    pub inner: DbOption,

    /// 手动选择 e3d210 / e3d31 模板包；设置后跳过数据库版本识别。
    #[serde(default)]
    pub e3d_version: Option<String>,

    /// MQTT服务器地址，用于异地部署
    #[serde(default)]
    pub mqtt_server: Option<String>,

    /// MQTT服务器端口，用于异地部署
    #[serde(default)]
    pub mqtt_port: Option<u16>,

    /// HTTP数据服务器地址，用于异地部署
    #[serde(default)]
    pub http_server: Option<String>,

    /// HTTP数据服务器端口，用于异地部署
    #[serde(default)]
    pub http_port: Option<u16>,

    /// 自定义最小交付单元类型数组：非空时**完全取代**默认集合
    /// [`crate::data_interface::generation_root::DEFAULT_DELIVERY_UNIT_TYPES`]。
    ///
    /// 层级容器（WORL/WORLD/SITE/ZONE）始终被拒绝，配置里写了也会被忽略——否则
    /// 一次改动就会退化成整区重算。
    #[serde(default)]
    pub delivery_unit_types: Option<Vec<String>>,

    /// 在默认最小交付单元类型之外**追加**的类型。
    ///
    /// 只在 `delivery_unit_types` 未配置时生效；两者的归一规则见
    /// [`crate::data_interface::generation_root::resolve_delivery_unit_types_from_config`]。
    #[serde(default)]
    pub append_delivery_unit_types: Option<Vec<String>>,

    /// 名称口径（ADR-098）的自动命名前缀：名称以其中之一开头的不算真实名字。`{n}` 匹配一个或多个数字，
    /// 其余逐字、区分大小写。未配置或为空时用缺省
    /// [`crate::fast_model::name_diff::DEFAULT_AUTO_NAME_PREFIXES`]（`/Copy-of-`、`/Copy-({n})-of-`）。
    #[serde(default)]
    pub name_keyed_auto_name_prefixes: Option<Vec<String>>,

    /// Web 服务（REST + WebSocket）监听地址，如 `0.0.0.0:8020`。
    /// 未配置或留空时兼容使用 [`DbOption::server_release_ip`]；后者也为空时只监听
    /// `127.0.0.1:9099`，服务不会因缺少新键而静默退出。
    #[serde(default)]
    pub http_api_addr: Option<String>,

    /// 浏览器与日志对外展示的 HTTP 地址，如 `192.168.1.9:9099`。
    /// 只用于生成链接；未配置时从最终生效的监听地址派生。
    #[serde(default)]
    pub http_public_addr: Option<String>,

    /// Web 服务允许的 CORS origin 列表；`["*"]` 表示放开（开发期）。
    /// 未配置时默认放开。
    #[serde(default)]
    pub http_api_cors: Option<Vec<String>>,

    /// 数据批次并发在飞数（ADR-011 2026-08-09 修订）。
    ///
    /// 默认 1 = 现行串行行为。大于 1 时最多同时执行 N 个**稳态 DESI 暂存窗口**
    /// （同 dbnum 恒串行）；非 DESI、基线/冷启动与应急直写批次始终独占。
    /// 上限 8：暂存内存与写回压力随在飞数线性放大。
    #[serde(default)]
    pub data_batch_workers: Option<usize>,

    /// 启动即自动干活（默认 `true`，见 [`startup_autorun`]）。
    ///
    /// 显式关掉时：启动重扫照常发现并入队，但排出来的行挂起（`DataBatch::held`）、
    /// 空闲轮那侧的持久积压也不消化，启动全量房间重建同样不跑；某个 dbnum 真的
    /// 来了增量（watch 事件 / 人工执行）才放行它那一条。它与队列暂停是两道独立
    /// 的门：暂停是跨重启保留的运维意图，这个开关只描述本次启动。
    #[serde(default)]
    pub startup_autorun: Option<bool>,

    /// Automatically initialize newly discovered dbnums. Default false;
    /// existing databases and explicit manual initialization remain eligible.
    #[serde(default)]
    pub auto_initialize_new_dbnums: Option<bool>,

    /// 节点缺数据时，生成预检报出「要不要先解析保存」，人确认后经 `POST /api/v1/node/data-ingest`
    /// 带出所属库整库入库（Spec 041、ADR-103）。代码缺省关，部署包生成的配置显式写开；只在落盘（摄入）形态下起作用。
    #[serde(default)]
    pub node_generate_data_ingest: Option<bool>,

    /// 数据增量批次消费（默认 `true`）。关闭时仍扫描、入队，但 worker 不领取批次。
    #[serde(default)]
    pub data_incremental: Option<bool>,

    /// 模型增量消费（默认 `true`）。关闭时数据与水位照常提交，模型工作 durable 留存。
    #[serde(default)]
    pub model_incremental: Option<bool>,

    /// **调试用**：模型增量只消费这些类型的生成根（默认空 = 不限类型）。
    ///
    /// 例如 `["BRAN", "EQUI"]`：数据增量照常摄入、水位照常推进、模型工作照常入队，
    /// 但本进程只领取 `noun` 在名单内的 `regen_root` / `delete_cleanup` 行，其余类型
    /// 的行留在 `model_update_pending` 里不消费。环境变量
    /// [`MODEL_INCREMENTAL_TYPES_ENV`] 压过它。口径与全部护栏见
    /// [`crate::data_interface::model_type_scope`]。
    #[serde(default)]
    pub model_incremental_types: Option<Vec<String>>,

    // `room_incremental`（房间增量阶段的开关）与 `room_resident_model`（常驻房间模型的开关）
    // 两个键随房间流程退役（ADR-073 D7；ADR-067 D9 作废）：房间归属随每个生成根算出、与模型行
    // 同事务落库，没有独立的房间阶段可开关；常驻房间模型是那一步的算法输入，只随编译期
    // `project_hd` / `project_hh` 特性一道门走。配置里再写这两个键会进「未知键」告警名单。
    /// **已退役（2026-10-23）**：房间归属计算不再是开关，算得了房间的进程恒开（见 [`room_membership`]）。
    /// 键还留在结构里只为了老配置读得进、不进「未知键」告警；写了不生效，启动横幅点名
    /// （[`room_membership_notices`]）。与 `in_memory_db` 同一条先例。
    #[serde(default)]
    pub room_membership: Option<bool>,

    /// 空间查询「所属专业」的派生规则（plant3d-web ADR 0067 / 计划 2026-09-20 §4.1）：
    /// 候选属主链上 SITE 的 `NAME` 含哪组关键字（大小写不敏感）就落哪个专业值，首个命中的规则生效，
    /// 都不中为 0「其他」。缺省即 legacy 后端 `spec_info.rs::site_name_to_spec_value` 那张表
    /// （见 [`default_spec_value_rules`]），两种数据源对同一构件报同一个专业。
    #[serde(default)]
    pub spec_value_rules: Option<Vec<SpecValueRuleConfig>>,

    /// 跨项目 DICT/CATA 裸 dbnum 冲突的显式选主顺序（ADR-025）。
    #[serde(default)]
    pub catalogue_project_priority: Option<Vec<String>>,

    /// `project_path` 之外的搜索根（本地路径或 UNC，顺序即优先级；ADR-078 D2）。
    ///
    /// MDB 声明的外部项目按项目码在 `[project_path] ++ project_search_paths` 里找 `<code>000`
    /// 库目录；远程项目（`\\server\share\Projects`）填这里。默认空 = 只看 `project_path`。
    /// 取代退役的 `included_projects` 名单（见 [`project_search_paths`]）。
    #[serde(default)]
    pub project_search_paths: Option<Vec<String>>,

    /// **调试用**：把增量摄入的数据批次圈到这些 dbnum（默认空 = 全范围）。
    ///
    /// 命令行 `serve --watch-dbnum` 压过它；SYS meta 不受限。它与
    /// `manual_db_nums` / `exclude_db_nums` 无关（那两个已被剥夺增量否决权），
    /// 也不是 `--debug-dbnum`（那个额外带链路追踪且进不了配置文件）。
    /// 口径与全部护栏见 [`crate::data_interface::watch_scope`]。
    #[serde(default)]
    pub watch_dbnums: Option<Vec<u32>>,

    /// 文件身份冲突是否阻断初始化；默认 `false` = 记录并跳过冲突库。
    #[serde(default)]
    pub block_file_identity_conflicts: Option<bool>,

    /// 模型生成调度档位：`legacy` / `bounded` / `adaptive`。
    #[serde(default)]
    pub model_concurrency_mode: Option<String>,
    #[serde(default)]
    pub model_regen_claim_page: Option<usize>,
    #[serde(default)]
    pub model_post_regen_aabb_page: Option<usize>,
    #[serde(default)]
    pub model_regen_execution_group: Option<usize>,
    /// 一片内存批最多携带多少个已生成元素。详见 [`model_memory_slice_elements`]。
    #[serde(default)]
    pub model_memory_slice_elements: Option<usize>,
    /// 进程内模型投影 overlay 最多常驻多少个根（没写 = 50,000；0 = 不限）。详见 [`model_overlay_max_roots`]。
    #[serde(default)]
    pub model_overlay_max_roots: Option<usize>,
    /// 生成用 `DbSet` 池级元素缓存最多装多少个元素（没写 = 200,000；0 = 不限）。详见 [`model_element_cache_max_entries`]。
    #[serde(default)]
    pub model_element_cache_max_entries: Option<usize>,
    /// 生成输入缓存最多同时留多少个库的 `GenerationInput`（没写 = 0 = 不限）。详见 [`model_generation_input_max_dbnums`]。
    #[serde(default)]
    pub model_generation_input_max_dbnums: Option<usize>,
    /// 历史快照（`POST /model/history/generate` 造的 `Historical(*)` 作用域）最多同时留几格（没写 = 16；0 = 不限）。详见 [`model_historical_snapshots_max`]。
    #[serde(default)]
    pub model_historical_snapshots_max: Option<usize>,
    /// 整库模型重排最多连着失败几次就停下等人（没写 = 3；0 = 不限）。详见 [`model_whole_library_retry_limit`]。
    #[serde(default)]
    pub model_whole_library_retry_limit: Option<usize>,
    /// 实时历史查询同时计算几个（1–64，没写 = 4）。详见 [`model_history_realtime_concurrency`]。
    #[serde(default)]
    pub model_history_realtime_concurrency: Option<i64>,
    /// 实时历史结果缓存条数（0–1024，0 = 停用，没写 = 32）。详见 [`model_history_realtime_cache`]。
    #[serde(default)]
    pub model_history_realtime_cache: Option<i64>,
    /// 实时历史查询超时秒数（1–600，没写 = 60）。详见 [`model_history_query_timeout_secs`]。
    #[serde(default)]
    pub model_history_query_timeout_secs: Option<i64>,
    /// 历史输入缓存留几份（0–64，0 = 每次现建，没写 = 4）。详见 [`model_history_input_max`]。
    #[serde(default)]
    pub model_history_input_max: Option<i64>,

    #[serde(default)]
    pub model_root_inflight_max: Option<usize>,
    #[serde(default)]
    pub model_full_rebuild_enabled: Option<bool>,

    /// 数据面事务切块上限三件（`data_interface::tx_limits`）：一笔事务的 SQL 字节 / 写行 /
    /// 一块的元素数。不写 = 2 MiB / 5000 / 1000（plan 2026-09-06 §3 D3）。
    #[serde(default)]
    pub data_tx_max_bytes: Option<u64>,
    #[serde(default)]
    pub data_tx_max_write_rows: Option<u64>,
    #[serde(default)]
    pub data_tx_elements: Option<u64>,

    /// **已退出配置文件（ADR-083，2026-09-18）**：介质由环境变量 [`STORE_MODE_ENV`] 与
    /// `store_mode` 分层决定，这一键**不再参与裁决**。字段留着只为了旧配置照常解析、
    /// 并在启动时由 [`store_mode_notices`] 点名「这一行已不生效」。
    #[serde(default)]
    pub in_memory_db: Option<bool>,

    /// **向导持久化的介质选择（ADR-083 修订，2026-10）**：环境变量 [`STORE_MODE_ENV`]
    /// 没设（或认不出）时按这一行跑；环境变量说了就以环境变量为准，两边不同档时由
    /// [`store_mode_notices`] 并排念出来。不写 = 落到默认 `rocksdb`。详见 [`store_mode`]。
    #[serde(default)]
    pub store_mode: Option<String>,

    /// Durable model projection policy. `incremental-overlay` keeps only
    /// generated deltas in kv-mem and never hydrates them from RocksDB.
    #[serde(default)]
    pub model_cache_mode: Option<String>,

    /// 旧数据面配置，保留用于冲突提示；实际备份范围由 `store_mode` 决定。
    #[serde(default)]
    pub data_face: Option<String>,

    /// XGEOMETRY 子树整体排除的入口门（T2.2 / 核对表 R2，**默认 false = 关**）。
    ///
    /// 开着时，计划层把「元素自身或任一祖先是 XGEOM」的变更整个挡在模型工作之外
    /// （不排 RegenRoot / Transform / DeleteCleanup）——core 对显式几何走另一条路，
    /// 我们今天把它卷进增量属于错做。数据侧不受影响（ATT 回填照走）。
    /// 详见 [`model_xgeometry_gate`]。
    #[serde(default)]
    pub model_xgeometry_gate: Option<bool>,

    /// significant 位压过 point 容器跳过（T2b / 核对表 R9，**默认 false = 关**）。
    ///
    /// 开着时，core 位表判显著的 noun 即使字典 `point = true` 也能当生成根。
    /// 按 E3D 3.1 快照这只影响一个 noun（`AIDTEX`），关掉的是「AIDTEX 直接挂
    /// SITE/ZONE/WORL 下时一个工作项都不产生」这条已确认的漏。
    /// 详见 [`model_significant_over_point`]。
    #[serde(default)]
    pub model_significant_over_point: Option<bool>,

    /// 丢弃 core 判为既非 significant 也非 primitive、且字典看不出几何能力的 noun
    /// 所产生的模型工作项（T2c 第一批，默认关闭）。数据明细不受影响。
    #[serde(default)]
    pub model_entry_drop_no_geometry: Option<bool>,

    /// 生成器变了就整库重排（**默认开**，GitHub #73，2026-10-27）：启动 / `update/execute` 把水位行的库级生成器落款
    /// 与本进程指纹比，不一致的库各排一条 `ModelOnly` 起点 0。关着只点名。见 [`model_rebuild_on_generator_change`]。
    #[serde(default)]
    pub model_rebuild_on_generator_change: Option<bool>,

    /// direct 窗口规划器的元数据门（**默认开**，2026-09-08）：一个元素这一窗只改了元数据属性
    /// （现行判据是两票：字典 DCHC=0 **且** 生成器不读，见 [`model_skip_metadata_only_changes`]；
    /// 2026-09 之前是效果表 DataOnly ∧ DCHC=0 的 `NAME / DESC / PURP / FUNC / LCHKDA` 五个）
    /// 且成员 / 属主 / 类型都没动，
    /// 不上卷成单元、不让它的根重算；账本与闭包种子照收。`false` = 回到「任何属性变了就整根算」。
    /// 详见 [`model_skip_metadata_only_changes`]。
    #[serde(default)]
    pub model_skip_metadata_only_changes: Option<bool>,

    /// 刚体前移便宜路径（ADR-066，**默认开**，2026-10-14 翻）：一窗里只动了 `POS / ORI` 的锚点名下、
    /// 已安定的生成根不整根重算，改为对投影记录左乘刚体增量并按 regen 同款发布一次。
    /// `false` 才关；关着时窗口规划器的产物与今天逐位相同。详见 [`model_transform_cheap_path`]。
    #[serde(default)]
    pub model_transform_cheap_path: Option<bool>,

    /// 单元级发布（ADR-080 D9，**默认开**，2026-10-14 翻）：一窗里被判要重算的生成根不整根重算，改为
    /// 只重建 `plan_update(S→T)` 点名的那几件，以 `Partial` 提交叠在根回执之下发布。
    /// `false` 才关；关着时计划与执行体的产物与今天逐位相同。详见 [`model_unit_level_publish`]。
    #[serde(default)]
    pub model_unit_level_publish: Option<bool>,

    /// 结构连接正向级联（联动对齐计划 C2，默认关闭）：窗口里改了 `SJOI` / `FIXING` / `SCTN` …
    /// 时，把 `CREF` / `JOIS` / `JOIE` / `CFRA` 回指成立的对端的生成根一起重算。
    /// 详见 [`model_structural_connection_cascade`]。
    #[serde(default)]
    pub model_structural_connection_cascade: Option<bool>,

    /// 电缆端点 / 路由反向级联（联动对齐计划 C8 同库版，**默认开**，2026-10-17 翻）：窗口里改了 `EQUI` / `ELCONN` /
    /// `CWBRAN` 时，到本库 `STAREF` / `ENDREF` 反向表点查引用它的电缆，把电缆的生成根一起重算。
    /// 详见 [`model_cable_endpoint_cascade`]。
    #[serde(default)]
    pub model_cable_endpoint_cascade: Option<bool>,

    /// 设计侧通用一跳反查（级联查询换源计划 P4，**默认开**，2026-09-30 起，GitHub #32）：窗口里的变更元素到 MDB 每个设计库
    /// 的每张 kind-16 反向引用表点查引用者，`POSREF` 的引用者上卷成根并进 `touched`。
    /// 详见 [`model_design_reference_cascade`]。
    #[serde(default)]
    pub model_design_reference_cascade: Option<bool>,

    /// GPSET 规则组 `SCOSEL` 求值（分组节点 G3，**默认开**）。
    ///
    /// E3D 没有这道开关。配置缺省、未写或写 `true` 时，`/tree/children?resolved=1`、
    /// `/model/generate`、`/model/records` 对非空 `SCOSEL` 求值并追加规则命中的成员
    /// （`ResolvedMember::Rule`，`via` 是 `null`）。显式 `false` 或环境变量
    /// `AIOS_GROUP_SCOSEL=0` / `false` 才关闭；关闭时不读 `SCOSEL`、不建求值域，响应与旧口径逐字相同。
    /// 详见 [`group_scosel`]。
    #[serde(default)]
    pub group_scosel: Option<bool>,

    /// `[review_auth]`：三维校审接口的 JWT 鉴权。详见 [`ReviewAuthSection`]。
    #[serde(default)]
    pub review_auth: Option<ReviewAuthSection>,

    /// `[platform_auth]`：PMS 平台入站（S2S）。详见 [`PlatformAuthSection`]。
    #[serde(default)]
    pub platform_auth: Option<PlatformAuthSection>,

    /// `[review_attachments]`：校审附件落盘位置。详见 [`ReviewAttachmentsSection`]。
    #[serde(default)]
    pub review_attachments: Option<ReviewAttachmentsSection>,
}

/// `[review_auth]` —— 三维校审接口的 JWT 鉴权（移植自 plant-model-gen
/// `src/web_api/jwt_auth.rs::ReviewAuthConfig`，旧配置在它的
/// `db_options/DbOption.toml:239-245`）。
///
/// 四个键都可以不写；缺省值与旧端 `ReviewAuthConfig::default()` **逐字相同**，这样
/// 「把后端地址从 :3100 换到 :8022」不需要同时搬配置（移植计划 G4）。
///
/// ```toml
/// [review_auth]
/// enabled = false              # 本地联调可临时关；上线前改回 true
/// debug_project_id = "debug-project"
/// debug_user_id = "designer_001"
/// debug_role = "sj"            # sj / jd / sh / pz
/// ```
///
/// 注意 JWT 密钥**不在这里**：它仍是 `JWT_SECRET` 环境变量与 `[model_center].token_secret`
/// 那一路（旧端 `JwtConfig::from_config_file`），本次移植不改它的取值口径。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReviewAuthSection {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub debug_project_id: Option<String>,
    #[serde(default)]
    pub debug_user_id: Option<String>,
    #[serde(default)]
    pub debug_role: Option<String>,
}

/// `[platform_auth]` —— PMS 平台入站（S2S）鉴权，与 [`ReviewAuthSection`] 分离。
///
/// 影响面就是 PMS 入站那六条（`embed-url` / `workflow/sync` / `workflow/verify` /
/// `annotations/check` / `cache/preload` / `delete`），旧端那段配置的注释写的也是这句话。
///
/// ```toml
/// [platform_auth]
/// enabled = true
/// debug_token = ""                                  # enabled = false 时允许的调试 token
/// review_web_base_url = "http://123.57.182.243"     # 见下
/// ```
///
/// `review_web_base_url` 是本次移植新增的一格（计划 Q5）：旧端 `embed_url.rs:464` 靠
/// `web_server::managed_project_sites::get_site(site_id)` 去站点注册表里取 viewer 地址，
/// 而 gen-model 没有那张表。它落在本段而不是另开一节，是因为它正是 `embed-url` 回给 PMS
/// 的那个地址——与本段其余键同一个影响面。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PlatformAuthSection {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub debug_token: Option<String>,
    #[serde(default)]
    pub review_web_base_url: Option<String>,
}

/// `[review_attachments]` —— 校审附件落哪儿。
///
/// ```toml
/// [review_attachments]
/// dir = "review_attachments"   # asset_root 下的子目录名；写绝对路径则原样使用
/// ```
///
/// **URL 前缀 `/files/review_attachments/` 与 50MB 单文件上限不是配置项**，也不打算变成
/// 配置项：前者是 plant3d-web 写死的契约（`reviewApi.ts`，落库的 `download_url` 里也带着
/// 它），后者连错误文案「文件超过 50MB 上限」一起被判据 A4/A5 钉住。能配的只有「文件放在
/// 磁盘哪个目录」这一件与契约无关的事。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReviewAttachmentsSection {
    #[serde(default)]
    pub dir: Option<String>,
}

/// `[rvm_check]` —— RVM 比对测试页用的本机工具路径。
///
/// 不放账号、密码、项目码或 MDB：那些由页面每次提交。路径留空时按
/// `aios-database.exe` 同目录、`tools\` 和开发期常见的 Cargo 输出目录查找。
///
/// ```toml
/// [rvm_check]
/// e3d_launcher = "D:/apps/gen-model/scripts/e3d/run_ams_c_entrymacro.bat"
/// work_dir = "D:/apps/gen-model/output/rvm-check"
/// alive_timeout_secs = 300
/// timeout_secs = 1200
/// ```
pub use aios_rvm_check::RvmCheckSection;

/// `[review_auth]` 缺省值，逐字取自旧端 `jwt_auth.rs::ReviewAuthConfig::default()`。
/// 注意 `debug_user_id` 是 `designer_001` 而不是旧配置文件里那个 `debug-user`：
/// 代码里的缺省才是「没配置时实际生效」的那一个，移植要对齐的也是它。
pub const DEFAULT_REVIEW_DEBUG_PROJECT_ID: &str = "debug-project";
pub const DEFAULT_REVIEW_DEBUG_USER_ID: &str = "designer_001";
pub const DEFAULT_REVIEW_DEBUG_ROLE: &str = "sj";
/// `[review_attachments].dir` 缺省值；与旧端 `assets/review_attachments` 的末段同名，
/// 于是默认部署（`PLANT_ASSET_ROOT` 未设、工作目录是仓根）下落盘位置与旧端逐字相同。
pub const DEFAULT_REVIEW_ATTACHMENTS_DIR: &str = "review_attachments";

/// 空白串按「没配」处理：TOML 里留一对空引号是「我还没填」，不是「我要一个空值」。
fn non_blank(value: Option<&String>) -> Option<&str> {
    value
        .map(String::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

impl ReviewAuthSection {
    /// 缺省开启。关掉鉴权是联调用的**显式**动作，不能靠漏写一行达成。
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    pub fn debug_project_id(&self) -> &str {
        non_blank(self.debug_project_id.as_ref()).unwrap_or(DEFAULT_REVIEW_DEBUG_PROJECT_ID)
    }

    pub fn debug_user_id(&self) -> &str {
        non_blank(self.debug_user_id.as_ref()).unwrap_or(DEFAULT_REVIEW_DEBUG_USER_ID)
    }

    pub fn debug_role(&self) -> &str {
        non_blank(self.debug_role.as_ref()).unwrap_or(DEFAULT_REVIEW_DEBUG_ROLE)
    }
}

impl PlatformAuthSection {
    /// 缺省开启（同旧端 `PlatformAuthConfig::default()`）。
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    /// 缺省空串；空串的语义是「即使 `enabled = false` 也仍旧拒绝」，与旧端一致。
    pub fn debug_token(&self) -> &str {
        self.debug_token.as_deref().unwrap_or_default()
    }

    /// 校审 Web 基址（计划 Q5）。不做尾斜杠归一——归一规则在 `embed_url` 那边，
    /// 与旧端 `normalize_frontend_base_url` 同一份，这里只负责「配没配」。
    pub fn review_web_base_url(&self) -> Option<&str> {
        non_blank(self.review_web_base_url.as_ref())
    }
}

impl ReviewAttachmentsSection {
    /// 相对名（默认 `review_attachments`）或绝对路径，原样交给 [`review_attachments_dir`] 解析。
    pub fn dir(&self) -> &str {
        non_blank(self.dir.as_ref()).unwrap_or(DEFAULT_REVIEW_ATTACHMENTS_DIR)
    }
}

/// `[review_auth]` 的取值（没写就是一整段缺省）。
pub fn review_auth() -> ReviewAuthSection {
    load_ext_fields().review_auth.clone().unwrap_or_default()
}

/// `[platform_auth]` 的取值（没写就是一整段缺省）。
pub fn platform_auth() -> PlatformAuthSection {
    load_ext_fields().platform_auth.clone().unwrap_or_default()
}

/// `[review_attachments]` 的取值（没写就是一整段缺省）。
pub fn review_attachments() -> ReviewAttachmentsSection {
    load_ext_fields()
        .review_attachments
        .clone()
        .unwrap_or_default()
}

/// 环境变量名：明知校审数据活不过重启也要启用校审域。
///
/// 逃生门只给演示与联调。它是**环境变量**而不是配置键，正是因为这不该是一个能躺在
/// `DbOption.toml` 里过一个月的决定——环境变量进程一停就没了。开着时启动横幅每次都会
/// 点名它（`web_service::review::db::ReviewPersistence::startup_line`）。
pub const REVIEW_ALLOW_EPHEMERAL_STORE_ENV: &str = "PLANT_REVIEW_ALLOW_EPHEMERAL_STORE";

/// 是否显式放行「校审数据落在活不过重启的介质上」。取值规则同 [`STARTUP_AUTORUN_ENV`]
/// （认 `1/true/yes/on` 与 `0/false/no/off`，认不出的值当没设）。
pub fn review_allow_ephemeral_store() -> bool {
    std::env::var(REVIEW_ALLOW_EPHEMERAL_STORE_ENV)
        .ok()
        .as_deref()
        .and_then(parse_bool_flag)
        .unwrap_or(false)
}

/// 运行期模型资源根：`/assets` 与 `/files/review_attachments` 公开的都是它底下的东西。
///
/// 顺序：`PLANT_ASSET_ROOT` → exe 同级 `assets` → exe 上一级 `backend/assets`（发布包形态）
/// → 相对工作目录的 `assets`。`web_service::serve` 与 [`review_attachments_dir`] 都从这里取，
/// 两处必须是同一个答案——否则附件传得上去、下不来。
pub fn asset_root() -> PathBuf {
    if let Some(configured) = std::env::var_os("PLANT_ASSET_ROOT")
        .filter(|path| !path.to_string_lossy().trim().is_empty())
    {
        return configured.into();
    }
    if let Ok(executable) = std::env::current_exe()
        && let Some(executable_dir) = executable.parent()
    {
        let packaged = executable_dir
            .parent()
            .map(|root| root.join("backend/assets"));
        for candidate in [Some(executable_dir.join("assets")), packaged]
            .into_iter()
            .flatten()
        {
            if candidate.is_dir() {
                return candidate;
            }
        }
    }
    "assets".into()
}

/// 校审附件的落盘目录 —— **上传落盘与 `/files/review_attachments` 静态服务的唯一出处**。
///
/// 上传 handler（`web_service::review::attachments`）与 ServeDir 挂载点必须都走这一个
/// 函数。此前上传那侧写死的是相对路径 `assets/review_attachments`：`PLANT_ASSET_ROOT`
/// 一设，两边就指向不同目录，症状是「传得上去、下不来」，而且两条路径各自都「成功」了
/// ——正是宪法 III 说的那种静默失效。
pub fn review_attachments_dir() -> PathBuf {
    review_attachments_dir_under(&asset_root(), review_attachments().dir())
}

fn review_attachments_dir_under(asset_root: &Path, dir: &str) -> PathBuf {
    let dir = Path::new(dir.trim());
    if dir.is_absolute() {
        return dir.to_path_buf();
    }
    asset_root.join(dir)
}

impl Deref for DbOptionExt {
    type Target = DbOption;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for DbOptionExt {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl From<DbOption> for DbOptionExt {
    fn from(option: DbOption) -> Self {
        Self {
            inner: option,
            e3d_version: None,
            mqtt_server: None,
            mqtt_port: None,
            http_server: None,
            http_port: None,
            delivery_unit_types: None,
            append_delivery_unit_types: None,
            name_keyed_auto_name_prefixes: None,
            http_api_addr: None,
            http_public_addr: None,
            http_api_cors: None,
            data_batch_workers: None,
            startup_autorun: None,
            auto_initialize_new_dbnums: None,
            node_generate_data_ingest: None,
            data_incremental: None,
            model_incremental: None,
            model_incremental_types: None,
            room_membership: None,
            spec_value_rules: None,
            catalogue_project_priority: None,
            project_search_paths: None,
            watch_dbnums: None,
            block_file_identity_conflicts: None,
            model_concurrency_mode: None,
            model_regen_claim_page: None,
            model_post_regen_aabb_page: None,
            model_regen_execution_group: None,
            model_memory_slice_elements: None,
            model_overlay_max_roots: None,
            model_element_cache_max_entries: None,
            model_generation_input_max_dbnums: None,
            model_historical_snapshots_max: None,
            model_whole_library_retry_limit: None,
            model_history_realtime_concurrency: None,
            model_history_realtime_cache: None,
            model_history_query_timeout_secs: None,
            model_history_input_max: None,

            model_root_inflight_max: None,
            model_full_rebuild_enabled: None,
            data_tx_max_bytes: None,
            data_tx_max_write_rows: None,
            data_tx_elements: None,
            in_memory_db: None,
            store_mode: None,
            model_cache_mode: None,
            data_face: None,
            model_xgeometry_gate: None,
            model_significant_over_point: None,
            model_entry_drop_no_geometry: None,
            model_rebuild_on_generator_change: None,
            model_skip_metadata_only_changes: None,
            model_transform_cheap_path: None,
            model_unit_level_publish: None,
            model_structural_connection_cascade: None,
            model_cable_endpoint_cascade: None,
            model_design_reference_cascade: None,
            group_scosel: None,
            review_auth: None,
            platform_auth: None,
            review_attachments: None,
        }
    }
}

/// `DbOption.toml` 中不属于 `aios_core::DbOption` 的扩展字段。
///
/// `aios_core::get_db_option()` 只反序列化 `DbOption` 本身，扩展字段会被丢弃，
/// 因此这里对同一个配置文件再读一次，只取扩展部分。
/// `Serialize` 不是给谁写配置用的，是 [`ext_field_names`] 用来枚举自己有哪些字段的
/// 唯一途径——加字段时那句告警要自动跟上，靠的就是它。
#[derive(Debug, Default, Deserialize, Serialize)]
struct DbOptionExtFields {
    #[serde(default)]
    e3d_version: Option<String>,
    #[serde(default)]
    mqtt_server: Option<String>,
    #[serde(default)]
    mqtt_port: Option<u16>,
    #[serde(default)]
    http_server: Option<String>,
    #[serde(default)]
    http_port: Option<u16>,
    #[serde(default)]
    delivery_unit_types: Option<Vec<String>>,
    #[serde(default)]
    append_delivery_unit_types: Option<Vec<String>>,
    #[serde(default)]
    name_keyed_auto_name_prefixes: Option<Vec<String>>,
    #[serde(default)]
    http_api_addr: Option<String>,
    #[serde(default)]
    http_public_addr: Option<String>,
    #[serde(default)]
    http_api_cors: Option<Vec<String>>,
    #[serde(default)]
    data_batch_workers: Option<usize>,
    #[serde(default)]
    startup_autorun: Option<bool>,
    #[serde(default)]
    auto_initialize_new_dbnums: Option<bool>,
    #[serde(default)]
    node_generate_data_ingest: Option<bool>,
    #[serde(default)]
    data_incremental: Option<bool>,
    #[serde(default)]
    model_incremental: Option<bool>,
    #[serde(default)]
    model_incremental_types: Option<Vec<String>>,
    #[serde(default)]
    room_membership: Option<bool>,
    #[serde(default)]
    room_enabled: Option<bool>,
    #[serde(default)]
    room_noun: Option<String>,
    #[serde(default)]
    room_panel_depth: Option<usize>,
    #[serde(default)]
    room_name_rule: Option<String>,
    #[serde(default)]
    room_extract_rule: Option<String>,
    #[serde(default)]
    spec_value_rules: Option<Vec<SpecValueRuleConfig>>,
    #[serde(default)]
    mbd_type_rules: Option<MbdTypeRulesConfig>,
    #[serde(default)]
    catalogue_project_priority: Option<Vec<String>>,
    #[serde(default)]
    project_search_paths: Option<Vec<String>>,
    #[serde(default)]
    watch_dbnums: Option<Vec<u32>>,
    #[serde(default)]
    extra_element_dbnums: Option<Vec<u32>>,
    #[serde(default)]
    block_file_identity_conflicts: Option<bool>,
    #[serde(default)]
    model_concurrency_mode: Option<String>,
    #[serde(default)]
    model_regen_claim_page: Option<usize>,
    #[serde(default)]
    model_post_regen_aabb_page: Option<usize>,
    #[serde(default)]
    model_regen_execution_group: Option<usize>,
    #[serde(default)]
    model_memory_slice_elements: Option<usize>,
    #[serde(default)]
    model_overlay_max_roots: Option<usize>,
    #[serde(default)]
    model_element_cache_max_entries: Option<usize>,
    #[serde(default)]
    model_generation_input_max_dbnums: Option<usize>,
    #[serde(default)]
    model_historical_snapshots_max: Option<usize>,
    #[serde(default)]
    model_whole_library_retry_limit: Option<usize>,
    #[serde(default)]
    model_history_realtime_concurrency: Option<i64>,
    #[serde(default)]
    model_history_realtime_cache: Option<i64>,
    #[serde(default)]
    model_history_query_timeout_secs: Option<i64>,
    #[serde(default)]
    model_history_input_max: Option<i64>,

    #[serde(default)]
    model_root_inflight_max: Option<usize>,
    #[serde(default)]
    model_full_rebuild_enabled: Option<bool>,
    #[serde(default)]
    data_tx_max_bytes: Option<u64>,
    #[serde(default)]
    data_tx_max_write_rows: Option<u64>,
    #[serde(default)]
    data_tx_elements: Option<u64>,
    #[serde(default)]
    in_memory_db: Option<bool>,
    #[serde(default)]
    store_mode: Option<String>,
    #[serde(default)]
    model_cache_mode: Option<String>,
    #[serde(default)]
    data_face: Option<String>,
    #[serde(default)]
    model_xgeometry_gate: Option<bool>,
    #[serde(default)]
    model_significant_over_point: Option<bool>,
    #[serde(default)]
    model_entry_drop_no_geometry: Option<bool>,
    #[serde(default)]
    model_rebuild_on_generator_change: Option<bool>,
    #[serde(default)]
    model_skip_metadata_only_changes: Option<bool>,
    #[serde(default)]
    model_transform_cheap_path: Option<bool>,
    #[serde(default)]
    model_unit_level_publish: Option<bool>,
    #[serde(default)]
    model_structural_connection_cascade: Option<bool>,
    #[serde(default)]
    model_cable_endpoint_cascade: Option<bool>,
    #[serde(default)]
    model_design_reference_cascade: Option<bool>,
    #[serde(default)]
    group_scosel: Option<bool>,
    #[serde(default)]
    review_auth: Option<ReviewAuthSection>,
    #[serde(default)]
    platform_auth: Option<PlatformAuthSection>,
    #[serde(default)]
    review_attachments: Option<ReviewAttachmentsSection>,
    #[serde(default)]
    rvm_check: Option<RvmCheckSection>,
    #[serde(default)]
    mbd_civil: Option<MbdCivilConfig>,
}

/// 读一次 `DbOption` 的扩展字段，把三种结局分开——它们要求的处置完全不同。
///
/// * **配置文件不存在** → `Ok(默认值)`。这里沉默**不是**因为「没配置也能好好跑」：
///   真跑起来的进程还会调 `aios_core::get_db_option()`，那边 `File::with_name` 是
///   `required` 且 `build().unwrap()`，缺文件当场 panic，轮不到这句话说什么。沉默是
///   因为单测与探针根本不带 `DbOption.toml`，在这儿嚷一句只会让每次 `cargo test` 都
///   挂一条假告警，真告警反而没人看。
/// * **文件在但读不动**（TOML 语法错，或任一字段类型写错）→ `Err(说明)`。
/// * **文件在且合法** → `Ok(取到的值)`。
///
/// 三格里真正「能活下来、又没人吭声」的只有一格：核心配置解析得动，只是某个**扩展**
/// 字段类型写错。TOML 整个语法坏掉那格 `aios_core` 会先 panic 掉二进制路径，本函数
/// 的 Err 只在 python 与单测那两条路上还有意义。本轮修的就是能活下来那一格。
///
/// 这个 `Result` 就是本函数存在的理由。它此前写成
/// `.ok().and_then(|s| s.try_deserialize().ok()).unwrap_or_default()`，把上面第二种
/// 结局折叠进了第一种：配置里任何一个字段类型写错，**整张扩展表一起回落默认值**，
/// 而且一声不响。`startup_autorun`、`watch_dbnums`、`data_batch_workers`、
/// `http_api_addr` 会同时失效，服务看上去一切正常，只是没在按配置跑。
///
/// **未知字段仍然照收不误**，这是现状也是有意的：`DbOptionExtFields` 没有
/// `deny_unknown_fields`，配置里多出来的键会被忽略。整张表本来就只取
/// `aios_core::DbOption` 之外的那一部分，同一个文件里属于 `DbOption` 的键在这里
/// 全是「未知」的——拒收未知字段会让每一个正常配置都读不动。代价是拼错一个键名
/// 不会有人告诉你，退役键 `net_window_collection` 正是为此才由
/// [`probe_retired_net_window_config`] 单独探测。
fn read_ext_fields(configured: Option<OsString>) -> Result<DbOptionExtFields, String> {
    let config_name = ext_config_name(configured.clone());
    // `required` 不能写死 `false`。`required(false)` 时 `config` 会把**定位文件**那一
    // 阶段的每一种失败都折叠成「没有这个文件」——不只是真的没有，还包括「扩展名不
    // 是它认得的格式」和读文件本身失败（权限、被独占、这个路径其实是个目录）。于是
    // `DB_OPTION_FILE` 指到一个没有扩展名、或者叫 `.cfg` 的文件时，文件明明在那儿、
    // 内容明明写坏了，却会静默回落默认值——正是本函数要消灭的那种沉默。
    //
    // 所以先自己看一眼那儿有没有东西：有就 `required(true)`，读不动一律变成 Err；
    // 真没有才允许「缺文件 = Ok(默认值)」。候选路径沿用
    // [`config_path_candidates`]（字面路径，外加补 `.toml`），与退役开关探针同一口径；
    // 换句话说 `DbOption.json` 这类非 TOML 落在口径之外，仍旧走 `required(false)`。
    let present = config_path_candidates(configured)
        .iter()
        .any(|candidate| candidate.exists());
    config::Config::builder()
        .add_source(config::File::with_name(&config_name).required(present))
        .build()
        .map_err(|error| format!("读取扩展配置 {config_name} 失败：{error}"))?
        .try_deserialize::<DbOptionExtFields>()
        .map_err(|error| format!("解析扩展配置 {config_name} 失败：{error}"))
}

/// 扩展表里全部字段的名字，从 [`DbOptionExtFields`] 自身导出。
///
/// 读坏配置时整张表一起回落，那句告警得说清「一起」是哪些人。手抄一份名单迟早会
/// 与结构体脱节——加了字段而告警没跟上，那个字段就成了失效了却没人告诉你的设置，
/// 正是本轮要修的毛病换个地方重演。所以名单从结构体自己身上取。
///
/// 走 `serde_json` 是因为 `Option` 字段没有 `skip_serializing_if`，默认值序列化出来
/// 每个键都在（值为 `null`），键集恰好就是字段全集。取不到就退成空表：一句话少几个
/// 名字，好过为了凑名字让启动崩掉。
///
/// 拿到的是 **serde 名**而不是 Rust 标识符。若哪天某个字段带上
/// `#[serde(rename = "…")]`，这里给出的就是 rename 后那个——那正是运维在
/// `DbOption.toml` 里亲手写的键名，也就是他该去改的那一行。
fn ext_field_names() -> Vec<String> {
    match serde_json::to_value(DbOptionExtFields::default()) {
        Ok(serde_json::Value::Object(map)) => map.into_iter().map(|(name, _)| name).collect(),
        _ => Vec::new(),
    }
}

/// 把一次读取的结局落成最终取值：读坏时回落默认值，并留下那句必须被人看见的话。
///
/// 读坏了仍旧回落默认值、而不是让启动失败——配置写错的部署此前是能起来的，只是
/// 没在按配置跑。本轮要改掉的是「一声不响」，不是「还能起来」。
///
/// 单独拆出来是为了能测：[`load_ext_fields`] 的 `OnceLock` 一个进程只跑一次，
/// 两种结局没法在同一次测试里各走一遍。
fn loaded_from(read: Result<DbOptionExtFields, String>) -> (DbOptionExtFields, Option<String>) {
    match read {
        Ok(fields) => (fields, None),
        Err(error) => (
            DbOptionExtFields::default(),
            // 出错的那一项之外还有谁一起失效，必须逐个写在话里：运维看见「配置没生效」
            // 只会去看自己刚改的那一行，不会想到 startup_autorun 也一并回默认了。
            // 名单摆在最后一句，终端里最容易扫。
            //
            // 措辞只说「配置里写的值没生效」而不说「现在全是默认值」：环境变量与
            // 命令行覆盖走的是 `env_override.or(configured)`（见
            // [`effective_startup_autorun`]、[`effective_incremental_stage`]）和
            // `watch_scope::resolved`，配置回落压根碰不着它们。说成「全是默认值」
            // 会把排障的人指向一个错误的现场。
            Some(format!(
                "⚠ 扩展配置未生效：{error}。修好配置后重启，本进程内取值不会再变。\
                 整张扩展表一起回落——出错的那一项之外，下面这些键在配置里写的值\
                 同样没有生效（`AIOS_*` 环境变量与 `serve --watch-dbnum` 这类命令行\
                 覆盖不在此列，它们照常压过默认值）：{}",
                ext_field_names().join("、")
            )),
        ),
    }
}

fn load_ext_fields() -> &'static DbOptionExtFields {
    static INSTANCE: OnceLock<DbOptionExtFields> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        let (fields, notice) = loaded_from(read_ext_fields(std::env::var_os("DB_OPTION_FILE")));
        if let Some(notice) = notice {
            // 直接进 stderr 而不是 `log::error!`：`serve` 路径没有装 log 后端，
            // `log` 宏一个字也落不下来（同 `fast_model::prim_model` 里那条注释）。
            //
            // 打在装载处而不是 `run_cli` 的启动横幅里，而且不留一个「告警文本」入口
            // 给调用方去取：横幅只在二进制路径上跑，python 模块走 `exec_api` 直接调
            // [`get_db_option_ext`] / [`watch_dbnums`]，压根不经过 `run_cli`。这一句
            // 是「启动日志里一声不响」的正面修复，它必须挂在取值本身上——谁用到这张
            // 表，谁就一定听得见，不依赖任何人记得去打印它。
            eprintln!("{notice}");
        }
        if let Some(notice) = extra_element_dbnums_notice(fields.extra_element_dbnums.as_deref()) {
            // 补充成员把 MDB 之外的库拉进范围，是非常规状态：和读坏配置同一处、同一条路出声。
            eprintln!("{notice}");
        }
        fields
    })
}

fn ext_config_name(configured: Option<OsString>) -> String {
    configured
        .filter(|name| !name.to_string_lossy().trim().is_empty())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "DbOption".to_string())
}

fn meshes_dir_from_asset_root(asset_root: Option<OsString>) -> Option<PathBuf> {
    asset_root
        .filter(|root| !root.to_string_lossy().trim().is_empty())
        .map(PathBuf::from)
        .map(|root| root.join("meshes"))
}

/// 网格目录的**唯一解析口**（ADR-068 追记 D7，2026-09-19）。
///
/// 顺序：`PLANT_ASSET_ROOT`（非空白）→ `<root>\meshes`；否则配置里的 `meshes_path`；否则
/// [`asset_root`] 兜底出来的那个 `assets` 下的 `meshes`。与 `/assets` ServeDir 认同一枚环境变量、
/// 同一条优先级——浏览器端取 `.mesh` 走 `/assets/meshes/<hash>.mesh`，挂的是 `asset_root()`；
/// 生成侧落盘、`/api/v1/meshes/{hash}` 直读、常驻房间模型预热面板网格，都得是同一个目录。
///
/// 此前只有 `DbOptionExt.inner`（[`get_db_option_ext`] 经 [`apply_asset_root`]）带这一层覆盖，而
/// 生成侧与十几处读侧直接拿 `aios_core::get_db_option().get_meshes_path()`（只认配置 `meshes_path`）。
/// 配了 `meshes_path` 又设了 `PLANT_ASSET_ROOT` 的部署（2026-09-19 f13 实测）：初始化把网格写到
/// `<ws>\meshes`，房间常驻模型到 `<ws>\assets\meshes` 找面板网格 → 230 块面板 `stage=mesh-warm`
/// 全缺、房间 degraded，而两库初始化照样 in_sync——两条路径各自都「成功」，正是 ADR-075 D6 记过的
/// 那种静默失效。所以它是一个函数而不是两处各算各的。
///
/// 只解析、不碰磁盘；要顺手建目录用 [`meshes_dir`] / [`meshes_dir_for`]。
pub fn meshes_dir_of(option: &DbOption) -> PathBuf {
    resolve_meshes_dir(
        std::env::var_os("PLANT_ASSET_ROOT"),
        option.meshes_path.as_deref(),
        || asset_root(),
    )
}

fn resolve_meshes_dir(
    asset_root_env: Option<OsString>,
    configured: Option<&str>,
    fallback_asset_root: impl FnOnce() -> PathBuf,
) -> PathBuf {
    if let Some(dir) = meshes_dir_from_asset_root(asset_root_env) {
        return dir;
    }
    match configured.map(str::trim).filter(|value| !value.is_empty()) {
        Some(configured) => PathBuf::from(configured),
        None => fallback_asset_root().join("meshes"),
    }
}

/// 全局配置下的网格目录，**并保证目录存在**——沿用 `DbOption::get_meshes_path` 的建目录语义，
/// 生成侧与读侧此前都靠它。全仓只许经这里（或 [`meshes_dir_for`]）拿网格目录，不许再直接调
/// `get_meshes_path()`：`clippy.toml` 的 `disallowed-methods` 与 `meshes_dir_is_the_only_resolver`
/// 两道钉守着。
pub fn meshes_dir() -> PathBuf {
    meshes_dir_for(aios_core::get_db_option())
}

/// 同 [`meshes_dir`]，按给定的那份配置解析（历史模型服务、用例夹具带着自己的 `DbOption` 时）。
pub fn meshes_dir_for(option: &DbOption) -> PathBuf {
    let dir = meshes_dir_of(option);
    if let Err(error) = fs::create_dir_all(&dir) {
        // 不像 `get_meshes_path` 那样 unwrap：目录建不出来的现场，随后第一笔落盘会用它自己的
        // 错误说清是哪个文件；解析口本身不该成为 panic 源，但也不能一声不响。
        eprintln!("⚠ 网格目录 {} 建不出来：{error}", dir.display());
    }
    dir
}

/// `PLANT_ASSET_ROOT` 把配置里的 `meshes_path` 压掉时给人看的那一句；两边同一个目录或没配
/// `meshes_path` 时不出声。与 [`store_mode_notices`] 同一条纪律：设了却没生效的配置必须当场点名。
pub fn meshes_dir_notice() -> Option<String> {
    meshes_dir_notice_for(
        std::env::var_os("PLANT_ASSET_ROOT"),
        aios_core::get_db_option().meshes_path.as_deref(),
    )
}

fn meshes_dir_notice_for(
    asset_root_env: Option<OsString>,
    configured: Option<&str>,
) -> Option<String> {
    let effective = meshes_dir_from_asset_root(asset_root_env)?;
    let configured = configured
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    if same_dir(Path::new(configured), &effective) {
        return None;
    }
    Some(format!(
        "⚠ DbOption.toml 里的 meshes_path = {configured:?} 被环境变量 PLANT_ASSET_ROOT 压过：网格目录按 {} 生效\
         （生成落盘、/assets/meshes、房间面板预热同一个目录，ADR-068 D7）。要用配置里那个目录，就别设 PLANT_ASSET_ROOT，\
         或把它指到那个目录的上一级。",
        effective.display()
    ))
}

/// 两个目录是不是同一个：都在盘上就按规范化路径比（junction / 大小写 / 斜杠方向都吸掉），
/// 有一个还不存在就退回字面比较。
fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        // 夹具和配置里的 Windows 路径在 Linux 上不存在，按两种斜杠归一后的字面比较。
        _ => {
            crate::data_interface::project_paths::path_key(a)
                == crate::data_interface::project_paths::path_key(b)
        }
    }
}

/// `DbOptionExt.inner` 那一格 `meshes_path` 写成解析后的**生效值**：`run_app` 往下传的
/// `db_option`、设置向导的回显，读到的与 [`meshes_dir`] 是同一个答案，而不是各自再算一遍。
pub(crate) fn apply_asset_root(mut option: DbOption) -> DbOption {
    option.meshes_path = Some(meshes_dir_of(&option).to_string_lossy().into_owned());
    option
}

/// 严格读取模板版本，配置解析失败时禁止静默回落自动识别。
///
/// `Some` 就是手动选择：调用方不得再跑数据库探针或做“冲突阻断”。
/// `None` 交给共享加载器（`DirectSchema::open_from_env`）决定后续路径。
pub(crate) fn configured_e3d_version() -> Result<Option<String>, String> {
    Ok(read_ext_fields(std::env::var_os("DB_OPTION_FILE"))?.e3d_version)
}

/// 获取扩展的数据库选项
pub fn get_db_option_ext() -> DbOptionExt {
    let ext = load_ext_fields();
    DbOptionExt {
        inner: apply_asset_root(aios_core::get_db_option().clone()),
        e3d_version: ext.e3d_version.clone(),
        mqtt_server: ext.mqtt_server.clone(),
        mqtt_port: ext.mqtt_port,
        http_server: ext.http_server.clone(),
        http_port: ext.http_port,
        delivery_unit_types: ext.delivery_unit_types.clone(),
        append_delivery_unit_types: ext.append_delivery_unit_types.clone(),
        name_keyed_auto_name_prefixes: ext.name_keyed_auto_name_prefixes.clone(),
        http_api_addr: ext.http_api_addr.clone(),
        http_public_addr: ext.http_public_addr.clone(),
        http_api_cors: ext.http_api_cors.clone(),
        data_batch_workers: ext.data_batch_workers,
        startup_autorun: ext.startup_autorun,
        auto_initialize_new_dbnums: ext.auto_initialize_new_dbnums,
        node_generate_data_ingest: ext.node_generate_data_ingest,
        data_incremental: ext.data_incremental,
        model_incremental: ext.model_incremental,
        model_incremental_types: ext.model_incremental_types.clone(),
        room_membership: ext.room_membership,
        spec_value_rules: ext.spec_value_rules.clone(),
        catalogue_project_priority: ext.catalogue_project_priority.clone(),
        project_search_paths: ext.project_search_paths.clone(),
        watch_dbnums: ext.watch_dbnums.clone(),
        block_file_identity_conflicts: ext.block_file_identity_conflicts,
        model_concurrency_mode: ext.model_concurrency_mode.clone(),
        model_regen_claim_page: ext.model_regen_claim_page,
        model_post_regen_aabb_page: ext.model_post_regen_aabb_page,
        model_regen_execution_group: ext.model_regen_execution_group,
        model_memory_slice_elements: ext.model_memory_slice_elements,
        model_overlay_max_roots: ext.model_overlay_max_roots,
        model_element_cache_max_entries: ext.model_element_cache_max_entries,
        model_generation_input_max_dbnums: ext.model_generation_input_max_dbnums,
        model_historical_snapshots_max: ext.model_historical_snapshots_max,
        model_whole_library_retry_limit: ext.model_whole_library_retry_limit,
        model_history_realtime_concurrency: ext.model_history_realtime_concurrency,
        model_history_realtime_cache: ext.model_history_realtime_cache,
        model_history_query_timeout_secs: ext.model_history_query_timeout_secs,
        model_history_input_max: ext.model_history_input_max,

        model_root_inflight_max: ext.model_root_inflight_max,
        model_full_rebuild_enabled: ext.model_full_rebuild_enabled,
        data_tx_max_bytes: ext.data_tx_max_bytes,
        data_tx_max_write_rows: ext.data_tx_max_write_rows,
        data_tx_elements: ext.data_tx_elements,
        in_memory_db: ext.in_memory_db,
        store_mode: ext.store_mode.clone(),
        model_cache_mode: ext.model_cache_mode.clone(),
        data_face: ext.data_face.clone(),
        model_xgeometry_gate: ext.model_xgeometry_gate,
        model_significant_over_point: ext.model_significant_over_point,
        model_entry_drop_no_geometry: ext.model_entry_drop_no_geometry,
        model_rebuild_on_generator_change: ext.model_rebuild_on_generator_change,
        model_skip_metadata_only_changes: ext.model_skip_metadata_only_changes,
        model_transform_cheap_path: ext.model_transform_cheap_path,
        model_unit_level_publish: ext.model_unit_level_publish,
        model_structural_connection_cascade: ext.model_structural_connection_cascade,
        model_cable_endpoint_cascade: ext.model_cable_endpoint_cascade,
        model_design_reference_cascade: ext.model_design_reference_cascade,
        group_scosel: ext.group_scosel,
        review_auth: ext.review_auth.clone(),
        platform_auth: ext.platform_auth.clone(),
        review_attachments: ext.review_attachments.clone(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelConcurrencyMode {
    Legacy,
    Bounded,
    Adaptive,
}

fn effective_model_concurrency_mode(configured: Option<&str>) -> ModelConcurrencyMode {
    match configured
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("legacy") => ModelConcurrencyMode::Legacy,
        Some("bounded") => ModelConcurrencyMode::Bounded,
        Some("adaptive") | None => ModelConcurrencyMode::Adaptive,
        Some(value) => {
            log::warn!("model_concurrency_mode={value:?} 未识别，按 adaptive 运行");
            ModelConcurrencyMode::Adaptive
        }
    }
}

pub fn model_concurrency_mode() -> ModelConcurrencyMode {
    effective_model_concurrency_mode(load_ext_fields().model_concurrency_mode.as_deref())
}

pub fn model_regen_claim_page() -> usize {
    load_ext_fields()
        .model_regen_claim_page
        .unwrap_or(100)
        .clamp(1, 100)
}

pub fn model_post_regen_aabb_page() -> usize {
    load_ext_fields()
        .model_post_regen_aabb_page
        .unwrap_or(256)
        .clamp(1, 256)
}

pub fn model_regen_execution_group() -> usize {
    let configured = load_ext_fields().model_regen_execution_group.unwrap_or(16);
    match model_concurrency_mode() {
        ModelConcurrencyMode::Legacy => model_regen_claim_page(),
        ModelConcurrencyMode::Bounded | ModelConcurrencyMode::Adaptive => {
            configured.clamp(1, model_regen_claim_page())
        }
    }
}

/// 一片内存批最多携带多少个已生成元素（默认 8000，下限 1）。
///
/// 模型生成先把根产进内存、再串行发布。切片预算不能只按根数算：一个 BRAN 和一个
/// EQUI 的元素数差两个数量级，「只有 16 根」的一页照样可以是进程里最肥的东西，而
/// 内存里躺的是 `GeneratedElement`（世界系 f64 CSG 实体），不是几十字节的元数据。
///
/// 它是**上限**，不是常规切分点：常规切分点仍是 [`model_regen_execution_group`]
/// 那一档根数（发布 cohort 宽度），本预算只在一页异常肥时提前封片。单根永远不拆
/// （根是发布的原子单位），所以真实峰值是「一份预算 + 一根」。
pub fn model_memory_slice_elements() -> usize {
    load_ext_fields()
        .model_memory_slice_elements
        .unwrap_or(8000)
        .max(1)
}

/// 环境变量名：一次性覆盖 [`model_overlay_max_roots`]，不必改配置文件。
pub const MODEL_OVERLAY_MAX_ROOTS_ENV: &str = "AIOS_MODEL_OVERLAY_MAX_ROOTS";
/// 环境变量名：一次性覆盖 [`model_element_cache_max_entries`]，不必改配置文件。
pub const MODEL_ELEMENT_CACHE_MAX_ENTRIES_ENV: &str = "AIOS_MODEL_ELEMENT_CACHE_MAX_ENTRIES";
/// 环境变量名：一次性覆盖 [`model_generation_input_max_dbnums`]，不必改配置文件。
pub const MODEL_GENERATION_INPUT_MAX_DBNUMS_ENV: &str = "AIOS_MODEL_GENERATION_INPUT_MAX_DBNUMS";
/// 环境变量名：一次性覆盖 [`model_historical_snapshots_max`]，不必改配置文件。
pub const MODEL_HISTORICAL_SNAPSHOTS_MAX_ENV: &str = "AIOS_MODEL_HISTORICAL_SNAPSHOTS_MAX";

/// [`model_overlay_max_roots`] 没写时的默认值（ADR-082 D5，2026-09-20 mem 档实测定的）：
/// 4 库 7,743 根 / 59,929 条记录量 106.5 MB ≈ **13.8 KB / 根**（7997 单库 6,772 根 94.2 MB），
/// 50,000 根 ≈ 0.7 GB——整套 AMS 样例 MDB 装得下六遍、生产「AMS 全量 12 万根」量级下把常驻压到四成。
pub const MODEL_OVERLAY_MAX_ROOTS_DEFAULT: usize = 50_000;
/// [`model_element_cache_max_entries`] 没写时的默认值（ADR-082 D5，同一次实测）：
/// 每份 `DbSet` **3.6–4.7 KB / 元素**（7997 176,982 条 643.8 MB、1112 30,967 条 121.8 MB、8000 11,674 条 54.9 MB），
/// 200,000 条 ≈ 0.7–0.95 GB / 库；样例里最大的 7997 整库一遍只装到 177k，默认值下一遍生成不会清一次，
/// 清的只是长驻之后越过一整遍的累积。
pub const MODEL_ELEMENT_CACHE_MAX_ENTRIES_DEFAULT: usize = 200_000;
/// [`model_generation_input_max_dbnums`] 没写时的默认值：**0 = 不限**（ADR-084 D3，2026-09-22）。
/// 与 ADR-082 D5 同一条路——先只加能力、行为一个字不变，真机量过「每窗重开一份 `GenerationInput` 的代价」
/// （两库交替窗 × 上限 1）再定数字；候选 2–4（一个长驻实例通常同时活跃的 DESI 库数）。
pub const MODEL_GENERATION_INPUT_MAX_DBNUMS_DEFAULT: usize = 0;
/// [`model_historical_snapshots_max`] 没写时的默认值（内存控制计划 P4 / D4，2026-09-22）：一次分析开几个时点对照，
/// 十几格够用；每格是一个单元子树的完整投影（一根到一库不等），此前无界、`/health` 也看不见。
pub const MODEL_HISTORICAL_SNAPSHOTS_MAX_DEFAULT: usize = 16;

/// 进程内模型投影 overlay（`ModelMemoryStore` 的 `Current` 作用域）最多常驻多少个**根**
/// （`DbOption.toml` 的 `model_overlay_max_roots`，环境变量 [`MODEL_OVERLAY_MAX_ROOTS_ENV`] 压过；
/// 没写 = [`MODEL_OVERLAY_MAX_ROOTS_DEFAULT`]，**写 0 = 不限**。2026-09-20 用户拍板 d-149 时先按
/// 「默认 0、现场先量再配」落地，同日 mem 档实测之后按用户要求定了默认值，见 ADR-082 D5）。
///
/// overlay 此前无界——一个根进来就一直在，直到显式失效或整库清空；长驻进程碰过的根越多它越大。
/// 设了上限之后，每次发布与每次 durable ACK 之后按**最近一次提交**的先后（LRU）逐出**已 durable
/// ACK 且与回执逐字相符**的根（`ack.medium.is_durable() && ack.matches(receipt)`——「不在 write-behind 待刷」
/// 就是这句话的另一种说法：待刷的根要么还没 ACK、要么 ACK 已被新一版提交作废；2026-09-22 起 ACK 是房间边
/// 唯一证据的根也排除，见 `ScopeState::ack_is_stray_room_evidence` / `ack_owes_room_edges`），
/// 整根记录 + 回执 + ACK 一起掉；没有可逐出的就不逐（未落盘的一条不丢）。只在 durable 介质（`store_mode().is_durable()`）下生效：
/// 嵌入 kv-mem 时 overlay 就是唯一一份，没有可回退的冷读。逐出之后读路对该根直读 RocksDB
/// （本来就支持），单元级发布 / 刚体前移拿不到 S 端基线回退 regen，`RoomOnly` 整库房间重算对
/// 冷根从库里读行再算（ADR-073 D13 2026-09-20 改口）。
///
/// 按根数不按字节：一根从 1 条到上千条记录不等，但逐出单位就是整根，按字节记账要逐条估算，
/// 数量零成本且直观；现场先量（`/health.model_cache.resident_roots`）再配。
pub fn model_overlay_max_roots() -> usize {
    effective_count_limit(
        std::env::var(MODEL_OVERLAY_MAX_ROOTS_ENV).ok().as_deref(),
        load_ext_fields().model_overlay_max_roots,
        MODEL_OVERLAY_MAX_ROOTS_DEFAULT,
    )
}

/// 生成用 `DbSet` 的池级元素缓存（[`model_element_cache`]）最多装多少个**元素**
/// （`DbOption.toml` 的 `model_element_cache_max_entries`，环境变量
/// [`MODEL_ELEMENT_CACHE_MAX_ENTRIES_ENV`] 压过；没写 = [`MODEL_ELEMENT_CACHE_MAX_ENTRIES_DEFAULT`]，
/// **写 0 = 不限**，d-149 / ADR-082 D5）。
///
/// 缓存体在 vendor `e3d-io` 的 `DbSet::with_element_cache_limit`：满了**整张清**（与四张版本表
/// 缓存同一个做法，零簿记），下一次读再从文件装。每份 `DbSet` 各算——生成输入缓存
/// （`GENERATION_INPUT_CACHE`）每库留一份，所以进程里的上限是「库数 × 这个数」。
/// 关掉缓存（[`MODEL_ELEMENT_CACHE_ENV`]`=false`）时这个数没有意义。
pub fn model_element_cache_max_entries() -> usize {
    effective_count_limit(
        std::env::var(MODEL_ELEMENT_CACHE_MAX_ENTRIES_ENV)
            .ok()
            .as_deref(),
        load_ext_fields().model_element_cache_max_entries,
        MODEL_ELEMENT_CACHE_MAX_ENTRIES_DEFAULT,
    )
}

/// 生成输入缓存（`e3d_model_service::GENERATION_INPUT_CACHE`）最多同时留多少个**库**的 `GenerationInput`
/// （`DbOption.toml` 的 `model_generation_input_max_dbnums`，环境变量 [`MODEL_GENERATION_INPUT_MAX_DBNUMS_ENV`]
/// 压过；没写 = [`MODEL_GENERATION_INPUT_MAX_DBNUMS_DEFAULT`] = **0 = 不限**，ADR-084）。
///
/// 每份 `GenerationInput` = 一份 `DbSet`（MDB 全部 DESI 文件都开着 + 池级元素缓存，≤ `model_element_cache_max_entries`
/// × 3.6–4.7 KB ≈ 0.7–0.95 GB）+ 一份 `SourceIndex`；此前只在同库换 sesno 时替换、初始化收尾时释放，长驻进程碰过
/// N 个 DESI 库就留 N 份——ADR-082 D4 管住了单份的元素数，管不住这一维。设了上限之后按**最近一次生成用到**的先后
/// 逐库整份出（命中也刷新——保护的正是「最近在生成的库」这份热度），上限 ≥ 活跃库数时与不设逐位相同；被逐的库
/// 下一窗从文件重开（元素缓存重新变冷，产物逐字不变）。按库数不按字节：与 d-149 同一口径，零簿记。
pub fn model_generation_input_max_dbnums() -> usize {
    effective_count_limit(
        std::env::var(MODEL_GENERATION_INPUT_MAX_DBNUMS_ENV)
            .ok()
            .as_deref(),
        load_ext_fields().model_generation_input_max_dbnums,
        MODEL_GENERATION_INPUT_MAX_DBNUMS_DEFAULT,
    )
}

/// 历史快照最多同时留几格（`DbOption.toml` 的 `model_historical_snapshots_max`，环境变量
/// [`MODEL_HISTORICAL_SNAPSHOTS_MAX_ENV`] 压过；没写 = [`MODEL_HISTORICAL_SNAPSHOTS_MAX_DEFAULT`] = 16，**写 0 = 不限**）。
///
/// `POST /model/history/generate` 每个不同的 `snapshot_key` 在投影存储里造一格完整的 `Historical(<key>)` 作用域，
/// 此前只有显式 `DELETE` 或同 key 重生成才丢——没 TTL、没条数上限，`/health` 也看不见。设了上限之后，
/// 发布第 N+1 格时按**最近一次 generate** 的先后把最旧的那格连回执一起丢（与 `DELETE` 同一条路，
/// 之后再查它是既有的 `SNAPSHOT_NOT_FOUND`）；同 key 重生成不算新格。按条数不按字节、不做 TTL（d-149 口径）。
/// 现值 `/health.model_cache.historical`。
pub fn model_historical_snapshots_max() -> usize {
    effective_count_limit(
        std::env::var(MODEL_HISTORICAL_SNAPSHOTS_MAX_ENV)
            .ok()
            .as_deref(),
        load_ext_fields().model_historical_snapshots_max,
        MODEL_HISTORICAL_SNAPSHOTS_MAX_DEFAULT,
    )
}

/// 环境变量名：一次性覆盖 [`model_whole_library_retry_limit`]，不必改配置文件。
pub const MODEL_WHOLE_LIBRARY_RETRY_LIMIT_ENV: &str = "AIOS_MODEL_WHOLE_LIBRARY_RETRY_LIMIT";
/// [`model_whole_library_retry_limit`] 没写时的默认值：**3**（2026-11-11，用户定「连续几次失败后停下等人」，数字的理由见函数文档）。
pub const MODEL_WHOLE_LIBRARY_RETRY_LIMIT_DEFAULT: usize = 3;

/// 整库模型重排（起点 0 的 `ModelOnly`）最多**连着**失败几次就停下等人
/// （`DbOption.toml` 的 `model_whole_library_retry_limit`，环境变量 [`MODEL_WHOLE_LIBRARY_RETRY_LIMIT_ENV`] 压过；
/// 没写 = [`MODEL_WHOLE_LIBRARY_RETRY_LIMIT_DEFAULT`] = 3，**写 0 = 不限**）。
///
/// 模型水位从没盖过的库（`model_sesno <= 0`），稳态补偿每次重排都是**整库**——不是只重算上次没成的根。
/// 这种任务败在还会重试的根上时不停跑（ADR-090 D1：按根退避重试），于是每等完一段退避就把整个库再算一遍：
/// 7997 一遍约 8 分钟、6,772 根全部重写。没有这道上限时，同一错误要到那根被判死（连败 5 次）才停，约 40 分钟；
/// 错误每次不一样的话永远停不下来，退避封顶后每 10 分钟整库重算一遍。
///
/// 为什么是 3：第 1 次失败可能只是一时的（库抖动、写冲突）；隔 30 s 再来的第 2 次盖得住「慢一点才恢复」；
/// 第 3 次还败，就不是再等等能好的了，接着整库重算只是白烧——7997 上封顶约 24 分钟。它故意比「同错连败 5 次判死」
/// 小：那条线管的是只重算欠账根的便宜重试，这一条管的是每次都重算全库的贵重试。
///
/// 到上限怎么停、怎么解除见 `batch_worker::ParkCause::WholeLibraryRetryLimit`；停法与数据批次失败、
/// 失败根全部判死是同一套（同一本失败账），只是原因另记。
pub fn model_whole_library_retry_limit() -> usize {
    effective_count_limit(
        std::env::var(MODEL_WHOLE_LIBRARY_RETRY_LIMIT_ENV)
            .ok()
            .as_deref(),
        load_ext_fields().model_whole_library_retry_limit,
        MODEL_WHOLE_LIBRARY_RETRY_LIMIT_DEFAULT,
    )
}

/// 数量上限的裁决：环境变量是合法非负整数就用它，拼错了当没设（回配置），配置没写 = `default`；
/// 无论哪一层给的 **0 都是「不限」**——要关掉上限就显式写 0。
fn effective_count_limit(
    env_override: Option<&str>,
    configured: Option<usize>,
    default: usize,
) -> usize {
    env_override
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .or(configured)
        .unwrap_or(default)
}

/// 环境变量名：覆盖 [`model_history_realtime_concurrency`]。
pub const MODEL_HISTORY_REALTIME_CONCURRENCY_ENV: &str = "AIOS_MODEL_HISTORY_REALTIME_CONCURRENCY";
/// 环境变量名：覆盖 [`model_history_realtime_cache`]。
pub const MODEL_HISTORY_REALTIME_CACHE_ENV: &str = "AIOS_MODEL_HISTORY_REALTIME_CACHE";
/// 环境变量名：覆盖 [`model_history_query_timeout_secs`]。
pub const MODEL_HISTORY_QUERY_TIMEOUT_SECS_ENV: &str = "AIOS_MODEL_HISTORY_QUERY_TIMEOUT_SECS";
/// 环境变量名：覆盖 [`model_history_input_max`]。
pub const MODEL_HISTORY_INPUT_MAX_ENV: &str = "AIOS_MODEL_HISTORY_INPUT_MAX";

/// [`model_history_realtime_concurrency`] 的范围与缺省（Requirement 7.1）。
pub const MODEL_HISTORY_REALTIME_CONCURRENCY_RANGE: (usize, usize, usize) = (1, 64, 4);
/// [`model_history_realtime_cache`] 的范围与缺省（Requirement 7.2，0 = 停用）。
pub const MODEL_HISTORY_REALTIME_CACHE_RANGE: (usize, usize, usize) = (0, 1024, 32);
/// [`model_history_query_timeout_secs`] 的范围与缺省（Requirement 6.9）。
pub const MODEL_HISTORY_QUERY_TIMEOUT_SECS_RANGE: (usize, usize, usize) = (1, 600, 60);
/// [`model_history_input_max`] 的范围与缺省（0 = 每次现建）。
pub const MODEL_HISTORY_INPUT_MAX_RANGE: (usize, usize, usize) = (0, 64, 4);

/// [`bounded_setting`] 的结果：取用的值，以及被拒的原始值（越界时为 `Some`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoundedSetting {
    pub value: usize,
    pub rejected: Option<i64>,
}

/// 有界配置的裁决：没写 = `default`；落在 `[min, max]` 内就用它；越界回落 `default` 并在
/// `rejected` 里留下原值，由调用方告警。与 [`effective_count_limit`] 不同，这里 0 没有「不限」的意思，
/// 只是区间里的一个普通值（`min` 为 0 时合法）。
pub fn bounded_setting(raw: Option<i64>, min: usize, max: usize, default: usize) -> BoundedSetting {
    match raw {
        None => BoundedSetting {
            value: default,
            rejected: None,
        },
        Some(v) if v >= min as i64 && v <= max as i64 => BoundedSetting {
            value: v as usize,
            rejected: None,
        },
        Some(v) => BoundedSetting {
            value: default,
            rejected: Some(v),
        },
    }
}

/// 一项有界配置从环境变量 / `DbOption.toml` 到最终取值：环境变量非空就压过配置；环境变量不是整数、
/// 或取到的值越界，都回落缺省并给出一句告警（第二项）。纯函数，供 [`model_history_settings`] 与测试共用。
fn resolve_bounded_setting(
    key: &str,
    env_name: &str,
    env_override: Option<&str>,
    configured: Option<i64>,
    (min, max, default): (usize, usize, usize),
) -> (usize, Option<String>) {
    let env_override = env_override.map(str::trim).filter(|raw| !raw.is_empty());
    let (raw, source) = match env_override {
        Some(text) => match text.parse::<i64>() {
            Ok(v) => (Some(v), env_name),
            Err(_) => {
                return (
                    default,
                    Some(format!(
                        "{env_name}={text:?} 不是整数（范围 {min}–{max}），{key} 按缺省 {default}"
                    )),
                );
            }
        },
        None => (configured, key),
    };
    let setting = bounded_setting(raw, min, max, default);
    let notice = setting
        .rejected
        .map(|v| format!("{source}={v} 超出范围 {min}–{max}，{key} 按缺省 {default}"));
    (setting.value, notice)
}

/// 实时历史查询的四项有界配置，进程内解析一次（越界告警因此只打一遍）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelHistorySettings {
    pub realtime_concurrency: usize,
    pub realtime_cache: usize,
    pub query_timeout_secs: usize,
    pub input_max: usize,
}

/// 解析并缓存 [`ModelHistorySettings`]；第一次调用时对每个越界项 `log::warn!` 一行。
/// 启动横幅（`lib.rs::print_store_mode_notices_once`）会先调一次，让告警出现在启动日志里。
pub fn model_history_settings() -> ModelHistorySettings {
    static INSTANCE: OnceLock<ModelHistorySettings> = OnceLock::new();
    *INSTANCE.get_or_init(|| {
        let ext = load_ext_fields();
        let resolve =
            |key: &str, env_name: &str, configured: Option<i64>, range: (usize, usize, usize)| {
                let env = std::env::var(env_name).ok();
                let (value, notice) =
                    resolve_bounded_setting(key, env_name, env.as_deref(), configured, range);
                if let Some(notice) = notice {
                    log::warn!("{notice}");
                }
                value
            };
        ModelHistorySettings {
            realtime_concurrency: resolve(
                "model_history_realtime_concurrency",
                MODEL_HISTORY_REALTIME_CONCURRENCY_ENV,
                ext.model_history_realtime_concurrency,
                MODEL_HISTORY_REALTIME_CONCURRENCY_RANGE,
            ),
            realtime_cache: resolve(
                "model_history_realtime_cache",
                MODEL_HISTORY_REALTIME_CACHE_ENV,
                ext.model_history_realtime_cache,
                MODEL_HISTORY_REALTIME_CACHE_RANGE,
            ),
            query_timeout_secs: resolve(
                "model_history_query_timeout_secs",
                MODEL_HISTORY_QUERY_TIMEOUT_SECS_ENV,
                ext.model_history_query_timeout_secs,
                MODEL_HISTORY_QUERY_TIMEOUT_SECS_RANGE,
            ),
            input_max: resolve(
                "model_history_input_max",
                MODEL_HISTORY_INPUT_MAX_ENV,
                ext.model_history_input_max,
                MODEL_HISTORY_INPUT_MAX_RANGE,
            ),
        }
    })
}

/// 实时历史查询同时计算几个（`DbOption.toml` 的 `model_history_realtime_concurrency`，
/// 环境变量 [`MODEL_HISTORY_REALTIME_CONCURRENCY_ENV`] 压过；1–64，缺省 4）。
pub fn model_history_realtime_concurrency() -> usize {
    model_history_settings().realtime_concurrency
}

/// 实时历史结果缓存条数（`model_history_realtime_cache` / [`MODEL_HISTORY_REALTIME_CACHE_ENV`]；
/// 0–1024，0 = 停用，缺省 32）。
pub fn model_history_realtime_cache() -> usize {
    model_history_settings().realtime_cache
}

/// 实时历史查询超时秒数（`model_history_query_timeout_secs` / [`MODEL_HISTORY_QUERY_TIMEOUT_SECS_ENV`]；
/// 1–600，缺省 60）。
pub fn model_history_query_timeout_secs() -> usize {
    model_history_settings().query_timeout_secs
}

/// 历史输入缓存最多留几份 `GenerationInput`（`model_history_input_max` / [`MODEL_HISTORY_INPUT_MAX_ENV`]；
/// 0–64，0 = 每次现建，缺省 4）。
pub fn model_history_input_max() -> usize {
    model_history_settings().input_max
}

pub fn model_root_inflight_max() -> usize {
    match model_concurrency_mode() {
        ModelConcurrencyMode::Legacy => 1,
        ModelConcurrencyMode::Bounded | ModelConcurrencyMode::Adaptive => load_ext_fields()
            .model_root_inflight_max
            .unwrap_or(2)
            .clamp(1, 8),
    }
}

pub fn model_full_rebuild_enabled() -> bool {
    load_ext_fields().model_full_rebuild_enabled.unwrap_or(true)
}

/// 旧环境变量名（`AIOS_IN_MEMORY_DB`）。**已不再决定介质**（ADR-083）：还设着的话只会在
/// 启动时被 [`store_mode_notices`] 点名，提醒改用 [`STORE_MODE_ENV`]。
pub const IN_MEMORY_DB_ENV: &str = "AIOS_IN_MEMORY_DB";

/// 环境变量名：**介质唯一的决定者**（ADR-083，2026-09-18）。`mem` / `rocksdb`，不设 = `rocksdb`。
/// 详见 [`store_mode`]。
pub const STORE_MODE_ENV: &str = "AIOS_STORE_MODE";

/// Environment override for [`model_cache_mode`].
pub const MODEL_CACHE_MODE_ENV: &str = "AIOS_MODEL_CACHE_MODE";

/// Policy for the process-local incremental model overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModelCacheMode {
    /// Memory contains generated root overlays; RocksDB serves cold roots.
    IncrementalOverlay,
}

impl ModelCacheMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IncrementalOverlay => "incremental-overlay",
        }
    }
}

fn parse_model_cache_mode(raw: Option<&str>) -> Option<ModelCacheMode> {
    match raw?.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "incremental-overlay" | "write-behind" | "memory-first" => {
            Some(ModelCacheMode::IncrementalOverlay)
        }
        _ => None,
    }
}

pub fn model_cache_mode() -> ModelCacheMode {
    parse_model_cache_mode(std::env::var(MODEL_CACHE_MODE_ENV).ok().as_deref())
        .or_else(|| parse_model_cache_mode(load_ext_fields().model_cache_mode.as_deref()))
        .unwrap_or(ModelCacheMode::IncrementalOverlay)
}

/// 持久层的介质。**只有两档**（2026-09-13 用户拍板）。
///
/// 此前有四档，多出来的那两档（`spawned-mem` / `spawned-rocksdb`）不是第三第四种介质，
/// 而是同样那两种介质外加「**本进程负责把那台 surreal 拉起来并收尸**」。为此背着
/// `store_process.rs` 一整套端口探针、署名、心跳与孤儿回收——1800 行全在管一个子进程
/// 的命，与「数据放哪儿」一个字的关系都没有。两档退役之后那个文件整个删掉。
///
/// 现在的分工干净了：**内存就在进程里，落盘就在配置指的那台服务器上。**
/// 本进程不再拉起任何数据库。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreMode {
    /// 进程内嵌 `mem://`：没有端口、活不过重启，只有本进程读得到。
    ///
    /// 「读不到」是真的读不到：`/sql` 探针、`rvm_verify`、`Capture-*Evidence.ps1`
    /// 与 plant-ui 的「库供数」读面在这一档全都够不着。plant-ui 的主启动序列不受影响
    /// ——它早就不直连库了，能力缺失那一路它自己会降级。
    Mem,
    /// 连配置里 `v_ip:v_port` 上那台 SurrealDB（rocksdb 后端）。
    ///
    /// **本进程只连，不拉起。** 端口上没东西就是连不上，报错退出——而不是自己起一台
    /// 空库然后在上面作业，那种失败一声不响。
    RocksDb,
}

impl StoreMode {
    /// 配置与 `/health` 上的字面值。解析侧认的别名比这一份多，回话只用这两个。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mem => "mem",
            Self::RocksDb => "rocksdb",
        }
    }

    /// 这一档的行能不能活过进程重启。
    ///
    /// 两档退役之后，它与「别的进程连不连得上」合并成了同一个问题：进程内嵌那一档
    /// 既不持久也没有端口，配置指的那台既持久又连得上。原来的 `has_endpoint()`
    /// 因此删掉——留着两个恒等的谓词，只会让下一个人以为它们还能分开。
    pub fn is_durable(self) -> bool {
        matches!(self, Self::RocksDb)
    }
}

/// 本进程生效的存储形态。**环境变量 [`STORE_MODE_ENV`] > 配置文件 `store_mode` > 默认 `rocksdb`**
/// （ADR-083 分层修订，2026-10）。
///
/// - `AIOS_STORE_MODE=mem` / `AIOS_STORE_MODE=rocksdb`：启动命令那一层的显式覆盖，
///   说了就以它为准——开发隔离与运维 pin 都走这层。
/// - `DbOption.toml` 的 `store_mode`：配置向导第②步落盘的用户选择。环境变量没说时按它跑；
///   两边都在且不同档，[`store_mode_notices`] 启动时并排念出来——2026-09-18 现场踩过
///   「配置 rocksdb、环境残留 mem、服务按 mem 起来、属性行一直不进库」的静默覆盖，不许再无声。
/// - 都没说 = **`rocksdb`**（ADR-083 D6）：漏设要落在「地址上没库就当场连不上」那一侧，
///   不能落在「起来了、属性行不进库、日志没人喊」那一侧。
///
/// `in_memory_db` 与旧环境变量 `AIOS_IN_MEMORY_DB` 仍然不参与裁决，写了由
/// [`store_mode_notices`] 逐条点名。这个值同时决定 [`data_face`]（`rocksdb` → `ingest`，
/// `mem` → `read-through`），所以漏设换掉的不只是介质，还有整个数据面。
///
/// 「解压即跑」不靠默认兜：发布包的 `Start-AMS.ps1` 在不给 `-StoreMode`、环境也没有时回填
/// `AIOS_STORE_MODE`——文件里写了 `store_mode` 就按文件，文件没写才回填 `mem`。
/// 认不出的值当没设，并出声。
pub fn store_mode() -> StoreMode {
    effective_store_mode(
        std::env::var(STORE_MODE_ENV).ok().as_deref(),
        load_ext_fields().store_mode.as_deref(),
    )
}

/// 三层裁决：**环境变量 > 配置文件 `store_mode` > 默认 `rocksdb`**。
///
/// 兜底那一档是 `rocksdb`（ADR-083 D6，2026-09-18 当日翻过来的）：漏设的代价要落在
/// 「起不来、当场报连不上」这一侧，不能落在「起来了、但属性行不进库、日志没人喊」那一侧。
/// 配置那一层 2026-10 起是向导持久化的介质选择（ADR-083 修订），不再是只读不回的退役键。
fn effective_store_mode(env_value: Option<&str>, file_value: Option<&str>) -> StoreMode {
    parse_store_mode(env_value)
        .or_else(|| parse_store_mode(file_value))
        .unwrap_or(StoreMode::RocksDb)
}

/// `Some(mode)` = 认出来了；`None` = 没设、设成空白，或设成认不出的值
/// （后者要出声，见 [`store_mode_notices`]）。
///
/// 退役的两档仍然解析得出来，但**落到的介质变了**：`spawned-mem` 从「有端口的内存库」
/// 变成进程内嵌的 `mem`，`spawned-rocksdb` 从「自己拉一台」变成「连配置指的那台」。
/// 让它们静默改道是不行的——现场脚本照抄了好几年，[`store_mode_notices`]
/// 负责在启动时把这件事说出来。
pub fn parse_store_mode(raw: Option<&str>) -> Option<StoreMode> {
    match normalized_store_mode(raw)?.as_str() {
        "mem" | "embedded-mem" | "kv-mem" | "spawned-mem" | "memory" => Some(StoreMode::Mem),
        "rocksdb" | "external" | "spawned-rocksdb" => Some(StoreMode::RocksDb),
        _ => None,
    }
}

fn normalized_store_mode(raw: Option<&str>) -> Option<String> {
    Some(raw?.trim().to_ascii_lowercase().replace('_', "-"))
}

/// 退役的四个旧字面值各自换了什么含义。`None` = 不是旧字面值。
fn retired_store_mode_meaning(raw: &str) -> Option<&'static str> {
    match raw {
        "spawned-mem" | "kv-mem" => Some(
            "本进程不再拉起 memory SurrealDB 子进程，改用进程内嵌 mem://：\
             库还在、但**没有端口了**，/sql 探针、rvm_verify、Capture-*Evidence \
             与 plant-ui 的「库供数」读面在这一档都够不着",
        ),
        "spawned-rocksdb" => Some(
            "本进程不再拉起 rocksdb 后端的 surreal 子进程，改为**连** v_ip:v_port 上那台：\
             请确认那台服务已经在跑，否则启动就会连不上",
        ),
        "external" => Some("已更名为 rocksdb，行为不变（连 v_ip:v_port 上那台）"),
        "embedded-mem" => Some("已更名为 mem，行为不变（进程内嵌 mem://）"),
        _ => None,
    }
}

/// 介质这一件事上所有该出声的地方（[`data_read_mode_notice`] 同款纪律：静默吃掉一个设了的
/// 开关是最高级别缺陷之一）。返回非空时调用方必须**逐条**打出来。
///
/// 五种情形：环境变量认不出 / 是退役写法；配置文件 `store_mode` 是退役写法（向导只写规范值，
/// 这一形态只可能来自手改）；环境变量与配置文件 `store_mode` 不同档（环境变量压了向导持久化
/// 的选择，ADR-083 修订后这是唯一会被盖的正常来源）；配置文件 `store_mode` 认不出；
/// `in_memory_db` / 旧环境变量 `AIOS_IN_MEMORY_DB` 还设着（ADR-083 起它们不再生效）。
/// 「文件里那句」与「实际跑的那档」不一样时要并排念出来——人第一反应是去翻配置。
pub fn store_mode_notices() -> Vec<String> {
    let ext = load_ext_fields();
    store_mode_notices_for(
        std::env::var(STORE_MODE_ENV).ok().as_deref(),
        ext.store_mode.as_deref(),
        ext.in_memory_db,
        std::env::var(IN_MEMORY_DB_ENV).ok().as_deref(),
    )
}

fn store_mode_notices_for(
    env_value: Option<&str>,
    configured_store_mode: Option<&str>,
    configured_in_memory_db: Option<bool>,
    in_memory_db_env: Option<&str>,
) -> Vec<String> {
    let effective = effective_store_mode(env_value, configured_store_mode);
    let mut notices = Vec::new();

    // 1. 环境变量本身：认不出 → 按默认；退役写法 → 仍认，但落到的介质变了，必须当场说清。
    if let Some(raw) = env_value.filter(|raw| !raw.trim().is_empty()) {
        match parse_store_mode(Some(raw)) {
            None => notices.push(format!(
                "⚠ {STORE_MODE_ENV} = {raw:?} 认不出来（只认 mem / rocksdb），按未设置处理：本进程按 {} 跑",
                effective.as_str()
            )),
            Some(declared) => {
                let normalized = normalized_store_mode(Some(raw)).unwrap_or_default();
                if let Some(meaning) = retired_store_mode_meaning(&normalized) {
                    notices.push(format!(
                        "⚠ {STORE_MODE_ENV} = {normalized:?} 是退役写法，已按 {:?} 生效：{meaning}。\
                         请改成 {STORE_MODE_ENV}={}",
                        declared.as_str(),
                        declared.as_str()
                    ));
                }
            }
        }
    }

    // 2. 配置文件里的 store_mode：2026-10 起它是向导持久化的那一层（ADR-083 修订）——环境变量
    //    没说时按它跑，不吵；环境变量说了且与文件不同档，就是当年那个静默覆盖的形状，
    //    要把两边并排念出来。文件里那句认不出的、或是退役写法的（向导只写规范值，这两种
    //    形态只可能来自手改），也当没设 / 按新含义跑，但同样要出声。
    if let Some(raw) = configured_store_mode.filter(|raw| !raw.trim().is_empty()) {
        match parse_store_mode(Some(raw)) {
            Some(file_mode) => {
                // 文件里的退役别名与环境变量同一条纪律（`spawned-rocksdb` 从「自己拉一台」
                // 变成「只连」）：静默按新含义跑正是要消灭的那类沉默。
                if let Some(meaning) =
                    retired_store_mode_meaning(&normalized_store_mode(Some(raw)).unwrap_or_default())
                {
                    notices.push(format!(
                        "⚠ DbOption.toml 里的 store_mode = {raw:?} 是退役写法，已按 {} 生效：{meaning}。\
                         改成 store_mode = {:?}，或在向导第②步重选让它重写。",
                        file_mode.as_str(),
                        file_mode.as_str()
                    ));
                }
                if parse_store_mode(env_value).is_some() && file_mode != effective {
                    notices.push(format!(
                        "⚠ 环境变量 {STORE_MODE_ENV} 压过了配置文件里的 store_mode = {raw:?}：\
                         本进程按 {} 跑（两边不是同一档）。要按文件那一档跑，去掉 {STORE_MODE_ENV} 再启动。",
                        effective.as_str()
                    ));
                }
            }
            None => notices.push(format!(
                "⚠ DbOption.toml 里的 store_mode = {raw:?} 认不出来（只认 mem / rocksdb），按 {} 跑（{}）。\
                 改成 mem / rocksdb，或在向导第②步重选让它重写。",
                effective.as_str(),
                store_mode_source_for(env_value, configured_store_mode)
            )),
        }
    }

    // 3. 更老的那个开关同理：配置键与旧环境变量都只剩「点名」这一个用途。
    if let Some(flag) = configured_in_memory_db {
        notices.push(format!(
            "⚠ DbOption.toml 里的 in_memory_db = {flag} 已不再生效（旧开关，ADR-083 起不参与裁决）；\
             本进程按 {} 跑（{}）。请删掉这一行；要选介质：向导第②步写 store_mode，\
             或启动前设 {STORE_MODE_ENV}=mem / rocksdb",
            effective.as_str(),
            store_mode_source_for(env_value, configured_store_mode)
        ));
    }
    if let Some(raw) = in_memory_db_env.filter(|raw| !raw.trim().is_empty()) {
        notices.push(format!(
            "⚠ 环境变量 {IN_MEMORY_DB_ENV} = {raw:?} 已不再决定介质（ADR-083），本进程按 {} 跑；\
             请改用 {STORE_MODE_ENV}=mem / rocksdb，或在向导第②步重选让它写进 store_mode",
            effective.as_str()
        ));
    }
    notices
}

/// 生效的 [`store_mode`] 是**谁定的**：环境变量、配置文件 `store_mode`，还是都没说时的默认。
///
/// 启动横幅只说「现在是哪一档」，说不清「这一档是谁定的」——环境变量压了向导选的档时，
/// 人第一反应是去翻配置，翻到的是文件里那句被压的值。横幅带上这一句，一眼就知道下一步
/// 该动的是启动命令还是向导里的选择。
pub fn store_mode_source() -> &'static str {
    store_mode_source_for(
        std::env::var(STORE_MODE_ENV).ok().as_deref(),
        load_ext_fields().store_mode.as_deref(),
    )
}

fn store_mode_source_for(env_value: Option<&str>, file_value: Option<&str>) -> &'static str {
    if parse_store_mode(env_value).is_some() {
        "环境变量 AIOS_STORE_MODE"
    } else if parse_store_mode(file_value).is_some() {
        "配置文件 DbOption.toml 的 store_mode（向导持久化的选择）"
    } else {
        "默认 rocksdb（环境变量与配置文件都没设）"
    }
}

/// 环境变量名：声明这一跑要哪个数据面。**它压不过 [`data_face`]**——生效值由
/// [`store_mode`] 派生，这个变量只喂 [`data_face_notice`]，说的不是同一件事时报一行警。
pub const DATA_FACE_ENV: &str = "AIOS_DATA_FACE";

/// 数据面的形态（`docs/plans/2026-09-05-kv-mem-zero-ingest-read-through-plan.md` §3.1）。
///
/// 由 [`StoreMode`] 决定：内存库只发布模型，属性从文件读取；RocksDB 通过基线和
/// 增量窗口备份完整数据面。旧 `data_face` 配置只用于检测不兼容配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataFace {
    /// 整库基线 + 稳态增量窗口，推进 `applied_sesno`——2026-09-05 之前唯一的形态。
    Ingest,
    /// 读透缓存：不做基线、不开数据窗口、水位不动；`pe` / `ATT_*` / `pe_owner` 行是
    /// 模型生成的副产品（写透）与 `POST /api/v1/element/ensure` 的结果。缺行 = 还没读到，
    /// 不 = 不存在。
    ReadThrough,
}

impl DataFace {
    /// 配置与 `/health` 上的字面值。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ingest => "ingest",
            Self::ReadThrough => "read-through",
        }
    }

    pub fn is_read_through(self) -> bool {
        matches!(self, Self::ReadThrough)
    }
}

/// 本进程生效的数据面形态。**由 [`store_mode`] 派生，不由配置直接说了算**：`DbOption.toml`
/// 的 `data_face` 与环境变量 [`DATA_FACE_ENV`] 都只是「这份配置想要哪一档」的声明，与介质
/// 给出的那一档不符时由 [`data_face_notice`] 报一行警，而不是压过这里。
///
/// 启动介质决定备份范围，旧配置和环境变量不能让内存库摄入属性或让持久库漏掉备份。
pub fn data_face() -> DataFace {
    data_face_for_store(store_mode())
}

fn data_face_for_store(mode: StoreMode) -> DataFace {
    if mode.is_durable() {
        DataFace::Ingest
    } else {
        DataFace::ReadThrough
    }
}

/// `Some(face)` = 认出来了；`None` = 没设、设成空白，或设成认不出的值（后者要出声）。
fn parse_data_face(raw: Option<&str>) -> Option<DataFace> {
    match raw?.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "ingest" => Some(DataFace::Ingest),
        "read-through" | "readthrough" => Some(DataFace::ReadThrough),
        _ => None,
    }
}

/// `data_face` 设了却认不出时的一句告警（[`store_mode_notices`] 同款纪律）。
/// 返回 `Some` 时调用方必须把它打出来。
pub fn data_face_notice() -> Option<String> {
    let ext = load_ext_fields();
    let env = std::env::var(DATA_FACE_ENV).ok();
    if let Some(notice) = data_face_notice_for(ext.data_face.as_deref(), env.as_deref()) {
        return Some(notice);
    }
    let requested =
        parse_data_face(env.as_deref()).or_else(|| parse_data_face(ext.data_face.as_deref()))?;
    let mode = store_mode();
    let effective = data_face_for_store(mode);
    (requested != effective).then(|| format!(
        "⚠ data_face={} 与介质 {}（由 AIOS_STORE_MODE 决定）的备份范围不符，采用 {}：内存库仅存模型，RocksDB 备份属性与模型",
        requested.as_str(), mode.as_str(), effective.as_str()
    ))
}

fn data_face_notice_for(configured: Option<&str>, env_override: Option<&str>) -> Option<String> {
    for (source, raw) in [(DATA_FACE_ENV, env_override), ("data_face", configured)] {
        let Some(raw) = raw else { continue };
        if raw.trim().is_empty() || parse_data_face(Some(raw)).is_some() {
            continue;
        }
        return Some(format!(
            "⚠ {source} = {raw:?} 认不出来（只认 read-through / ingest），按未设置处理"
        ));
    }
    None
}

/// 配置里的增量监听限定域（`DbOption.toml` 的 `watch_dbnums`，**默认空 = 全范围**）。
///
/// 只读扩展字段、不触发 `aios_core::get_db_option()` 的完整配置装载，因此在没有
/// 完整配置的单测环境里也能安全调用（缺文件时回空表 = 不限定）。
///
/// 命令行 `serve --watch-dbnum` 压过它；生效取值、来源与全部护栏统一由
/// [`crate::data_interface::watch_scope`] 裁决，别的地方不要直接读这个函数来做
/// 入范围判定——那样会绕开「跳过了要有声」的三道护栏。
pub fn watch_dbnums() -> Vec<u32> {
    normalise_watch_dbnums(load_ext_fields().watch_dbnums.as_deref())
}

/// 补充成员（`DbOption.toml` 的 `extra_element_dbnums`，**默认空**）：MDB 的 CURD 里没有、
/// 但要和 MDB 声明的库一样追增量、建模型的设计库，以及它们引用、MDB 也没声明的目录库（CATA
/// 只进模型面的目录定位，见 ADR-095 D7）。
///
/// 只增不减（ADR-095）：它只能往 [`crate::data_interface::update_scope::UpdateScope`] 的
/// 放行集合里加库，不能把 MDB 声明的库挡掉——那是 issue #10 `manual_db_nums` 的老路。
/// 去重保序口径与 [`watch_dbnums`] 相同。
pub fn extra_element_dbnums() -> Vec<u32> {
    normalise_watch_dbnums(load_ext_fields().extra_element_dbnums.as_deref())
}

/// `[rvm_check]`。没写这一段时每个路径都是 `None`，由调用方按可执行文件位置补。
pub fn rvm_check_section() -> RvmCheckSection {
    load_ext_fields().rvm_check.clone().unwrap_or_default()
}

/// 去重且保序。配置里写重了不是错误（`[7998, 7998]` 的意图毫无歧义），但重复项会
/// 让回执里的名单看着像两个库。
fn normalise_watch_dbnums(configured: Option<&[u32]>) -> Vec<u32> {
    let mut normalised: Vec<u32> = Vec::new();
    for dbnum in configured.unwrap_or_default() {
        if !normalised.contains(dbnum) {
            normalised.push(*dbnum);
        }
    }
    normalised
}

/// `extra_element_dbnums` 非空时启动要说的那句话；空表或缺省不出声。
fn extra_element_dbnums_notice(configured: Option<&[u32]>) -> Option<String> {
    let dbnums = normalise_watch_dbnums(configured);
    if dbnums.is_empty() {
        return None;
    }
    let listed = dbnums
        .iter()
        .map(|dbnum| dbnum.to_string())
        .collect::<Vec<_>>()
        .join(",");
    Some(format!(
        "⚠ 补充成员生效：DbOption.toml 的 extra_element_dbnums 把 {} 个 MDB 之外的库加进执行范围：{listed}",
        dbnums.len()
    ))
}

/// 跨项目 DICT/CATA 同 dbnum 的选主顺序。空列表不猜优先级：只有实际发生冲突时
/// 才由 manifest 裁决为 blocker。
pub fn catalogue_project_priority() -> Vec<String> {
    load_ext_fields()
        .catalogue_project_priority
        .clone()
        .unwrap_or_default()
}

/// `project_path` 之外的搜索根（ADR-078 D2），配置里写什么就给什么；归一与去重在
/// [`crate::data_interface::mdb_closure::search_roots`]。默认空。
pub fn project_search_paths() -> Vec<String> {
    load_ext_fields()
        .project_search_paths
        .clone()
        .unwrap_or_default()
}

/// 文件名/文件头库号不一致、同项目同 dbnum 多文件等身份冲突是否阻断初始化。
///
/// 默认 `false`：冲突文件仍然不摄入、不写观察值，只把问题记入日志/人工回执，
/// 其余库继续初始化。需要恢复严格 fail-closed 行为的部署可在 `DbOption.toml` 写
/// `block_file_identity_conflicts = true`。
pub fn block_file_identity_conflicts() -> bool {
    effective_block_file_identity_conflicts(load_ext_fields().block_file_identity_conflicts)
}

fn effective_block_file_identity_conflicts(configured: Option<bool>) -> bool {
    configured.unwrap_or(false)
}

/// 数据批次并发在飞数（`DbOption.toml` 的 `data_batch_workers`，默认 1 = 串行）。
///
/// 只读扩展字段、不触发 `aios_core::get_db_option()` 的完整配置装载，
/// 因此在没有完整配置的单测环境里也能安全调用（缺文件时回默认值）。
/// 夹到 `1..=8`：0 无意义，超过 8 时暂存内存与写回压力得不到额外吞吐。
pub fn data_batch_workers() -> usize {
    effective_data_batch_workers(load_ext_fields().data_batch_workers)
}

fn effective_data_batch_workers(configured: Option<usize>) -> usize {
    configured.unwrap_or(1).clamp(1, 8)
}

/// 几何并发闸额度的配置探测（`DbOption.toml` 的 `geometry_workers`，specs/023）。
///
/// 返回三态，调用方（`fast_model::concurrency`）据此裁决：
///
/// * `Ok(None)`——没配（缺文件或缺键），回落默认 = 物理核数；
/// * `Ok(Some(n))`——配了 ≥1 的整数，照用；
/// * `Err(说明)`——配了但**不是 ≥1 的整数**，必须**启动失败**。
///
/// 为什么不走 [`DbOptionExtFields`]：扩展表任一字段类型写错时整表回落默认值、
/// 只留一句告警（那是刻意保留的「还能起来」语义）。而这个键的默认值随机器变
/// （物理核数），静默回退会让「我明明配了 1」的回滚操作无声失效——specs/023
/// 兼容性条款因此要求未知值启动失败。所以它与退役键探针同款，独立读原始 TOML，
/// 不与扩展字段反序列化共命运。额度权威只有这一处，`fast_model` 不得自己再读
/// 一遍配置。
pub fn configured_geometry_workers() -> Result<Option<usize>, String> {
    probe_geometry_workers_config(std::env::var_os("DB_OPTION_FILE"))
}

fn probe_geometry_workers_config(configured: Option<OsString>) -> Result<Option<usize>, String> {
    let candidates = config_path_candidates(configured);
    // 缺文件不是错误：单测与探针环境根本不带 DbOption.toml，真跑服务的进程
    // 会在 aios_core::get_db_option() 那边因缺文件当场 panic，轮不到这里说话。
    let Some(path) = candidates.iter().find(|candidate| candidate.is_file()) else {
        return Ok(None);
    };
    let text = fs::read_to_string(path)
        .map_err(|error| format!("读取 {} 失败：{error}", path.display()))?;
    let document = toml::from_str::<toml::Value>(&text)
        .map_err(|error| format!("解析 {} 失败：{error}", path.display()))?;
    let table = document
        .as_table()
        .ok_or_else(|| format!("解析 {} 失败：TOML 顶层不是 table", path.display()))?;
    match table.get("geometry_workers") {
        None => Ok(None),
        Some(toml::Value::Integer(quota)) if *quota >= 1 => Ok(Some(*quota as usize)),
        Some(other) => Err(format!(
            "{} 的 geometry_workers = {other} 非法：额度必须是 ≥1 的整数\
             （1 = 串行回滚档，未配置 = 物理核数）。未知值必须启动失败而非\
             静默回退（specs/023）。",
            path.display()
        )),
    }
}

/// 环境变量名：一次性覆盖 [`startup_autorun`]，不必改配置文件。
pub const STARTUP_AUTORUN_ENV: &str = "AIOS_STARTUP_AUTORUN";

/// 环境变量名：启动时要不要重算设备派生量（`cal_equi` 的 world transform 与
/// `nearest_relate` 最近楼板）。
///
/// 默认**开**：这两张表此前因为调用被误删（`a8c0f9cb7`）一直是空的，先让它在
/// 每次启动时自愈一轮。取值规则同 [`STARTUP_AUTORUN_ENV`]（认
/// `1/true/yes/on` 与 `0/false/no/off`，认不出的值当没设）。
///
/// 关掉的理由：全量跑一轮实测 56 秒（`nearest_relate` 18 秒 + `cal_equi` 0.3 秒，
/// 余下是逐台读子件 aabb 的查询开销），而它是可事后重建的派生量，不该挡住启动。
/// 关掉后仍可用 [`crate::fast_model::cal_model::update_cal_equip`] 手动回补。
///
/// 增量更新那一侧见 [`INCREMENTAL_CAL_EQUIP_ENV`]。启动这一轮的 `nearest_relate` 只给还没有边的
/// 设备补，已有的边靠增量那一侧保持新鲜。
pub const STARTUP_CAL_EQUIP_ENV: &str = "AIOS_STARTUP_CAL_EQUIP";

/// 启动时是否重算设备派生量。缺省开，见 [`STARTUP_CAL_EQUIP_ENV`]。
pub fn startup_cal_equip_enabled() -> bool {
    std::env::var(STARTUP_CAL_EQUIP_ENV)
        .ok()
        .as_deref()
        .and_then(parse_bool_flag)
        .unwrap_or(true)
}

/// 增量更新后是否重算受影响设备的派生量（`cal_equi` 的 world transform 与
/// `nearest_relate` 的最近楼板）。
///
/// 缺省**开**：不重算就是正确性缺口——模型改了这两张表还是旧值，而启动段只给没有边的设备补边。
/// 开关只为极端情形留退路（例如目录级联一次重排整库，派生量开销盖过生成本身）。
///
/// 时机：durable 刷盘之后、任务收尾之前（`batch_worker::execute_frozen_batch`），只算本任务
/// `Generated` 的根下的设备 / 阀门，以及根下楼板牵连的设备 / 阀门，不是全量。空间树未就绪时只重写
/// `cal_equi`，楼板边原样保留。
/// 代价实测：ZONE 24381_100676 下 4 台设备 1.07 秒（含楼板射线）。根下有楼板时另加空间反查：
/// 真库 p90 楼板约 200 个牵连、12～25 秒，最大的一块约 1,550 个、1.5～3 分钟（同步跑，不设上限）。
pub const INCREMENTAL_CAL_EQUIP_ENV: &str = "AIOS_INCREMENTAL_CAL_EQUIP";

/// 增量更新后是否重算设备派生量。缺省开，见 [`INCREMENTAL_CAL_EQUIP_ENV`]。
pub fn incremental_cal_equip_enabled() -> bool {
    std::env::var(INCREMENTAL_CAL_EQUIP_ENV)
        .ok()
        .as_deref()
        .and_then(parse_bool_flag)
        .unwrap_or(true)
}

pub const AUTO_INITIALIZE_NEW_DBNUMS_ENV: &str = "AIOS_AUTO_INITIALIZE_NEW_DBNUMS";

static AUTO_INITIALIZE_NEW_DBNUMS_CLI: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

pub fn enable_auto_initialize_new_dbnums() {
    let _ = AUTO_INITIALIZE_NEW_DBNUMS_CLI.set(true);
}

/// 单测里摁住 [`auto_initialize_new_dbnums`] 的进程内覆盖（0 = 按配置来）。
/// 形状与理由同 [`XgeometryGateOverride`]：live 用例要在同一进程里先钉「缺省
/// 不初始化新库」、再钉「开关打开走基线」，而 `set_var` 在 2024 edition 是数据
/// 竞争；CLI 那个 OnceLock 又是一次性的，翻不回来。
#[cfg(test)]
static AUTO_INITIALIZE_NEW_DBNUMS_OVERRIDE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
static AUTO_INITIALIZE_NEW_DBNUMS_OVERRIDE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 覆盖的作用域守卫：离开作用域即恢复「按配置来」，用例之间不会互相串。
#[cfg(test)]
pub(crate) struct AutoInitializeNewDbnumsOverride {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl AutoInitializeNewDbnumsOverride {
    pub(crate) fn set(on: bool) -> Self {
        let lock = AUTO_INITIALIZE_NEW_DBNUMS_OVERRIDE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        AUTO_INITIALIZE_NEW_DBNUMS_OVERRIDE
            .store(if on { 1 } else { 2 }, std::sync::atomic::Ordering::SeqCst);
        Self { _lock: lock }
    }
}

#[cfg(test)]
impl Drop for AutoInitializeNewDbnumsOverride {
    fn drop(&mut self) {
        AUTO_INITIALIZE_NEW_DBNUMS_OVERRIDE.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Watch scope selects databases; it never enables cold initialization.
pub fn auto_initialize_new_dbnums() -> bool {
    #[cfg(test)]
    match AUTO_INITIALIZE_NEW_DBNUMS_OVERRIDE.load(std::sync::atomic::Ordering::SeqCst) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    AUTO_INITIALIZE_NEW_DBNUMS_CLI
        .get()
        .copied()
        .unwrap_or_else(|| {
            effective_auto_initialize_new_dbnums(
                load_ext_fields().auto_initialize_new_dbnums,
                std::env::var(AUTO_INITIALIZE_NEW_DBNUMS_ENV)
                    .ok()
                    .as_deref(),
            )
        })
}

/// 缺省 **true**（2026-09-10 翻面）：范围之内、盘上有文件、从未初始化的库自动入队走基线，
/// 不再等 plant-ui 手动点一次。翻面之前现场是 18 个库在准入门后面积着，谁也没去点。
///
/// 关掉的路只剩配置键与环境变量（`auto_initialize_new_dbnums = false` /
/// `AIOS_AUTO_INITIALIZE_NEW_DBNUMS=false`）——CLI 那个 `--auto-initialize-new-dbnums`
/// 是只写 `true` 的 `OnceLock`，翻面后它既开不出新东西，还会在设了的时候把环境变量的
/// `false` 顶掉（见 [`auto_initialize_new_dbnums`] 的短路顺序）。要关就别带那个 flag。
fn effective_auto_initialize_new_dbnums(
    configured: Option<bool>,
    env_override: Option<&str>,
) -> bool {
    env_override
        .and_then(parse_bool_flag)
        .or(configured)
        .unwrap_or(true)
}

pub const NODE_GENERATE_DATA_INGEST_ENV: &str = "AIOS_NODE_GENERATE_DATA_INGEST";

/// 单测里摁住 [`node_generate_data_ingest`] 的进程内覆盖（0 = 按配置来），形状与理由同
/// [`AutoInitializeNewDbnumsOverride`]。
#[cfg(test)]
static NODE_GENERATE_DATA_INGEST_OVERRIDE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
static NODE_GENERATE_DATA_INGEST_OVERRIDE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) struct NodeGenerateDataIngestOverride {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl NodeGenerateDataIngestOverride {
    pub(crate) fn set(on: bool) -> Self {
        let lock = NODE_GENERATE_DATA_INGEST_OVERRIDE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        NODE_GENERATE_DATA_INGEST_OVERRIDE
            .store(if on { 1 } else { 2 }, std::sync::atomic::Ordering::SeqCst);
        Self { _lock: lock }
    }
}

#[cfg(test)]
impl Drop for NodeGenerateDataIngestOverride {
    fn drop(&mut self) {
        NODE_GENERATE_DATA_INGEST_OVERRIDE.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

/// 节点缺数据时能不能经人确认带出整库入库（Spec 041、ADR-103）。**环境变量 > 配置键 > 缺省关**。
pub fn node_generate_data_ingest() -> bool {
    #[cfg(test)]
    match NODE_GENERATE_DATA_INGEST_OVERRIDE.load(std::sync::atomic::Ordering::SeqCst) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    effective_node_generate_data_ingest(
        load_ext_fields().node_generate_data_ingest,
        std::env::var(NODE_GENERATE_DATA_INGEST_ENV).ok().as_deref(),
    )
}

/// 缺省**关**：现有测试、回放脚本、开发配置都不受影响；部署包生成的配置显式写开。环境变量两个方向
/// 都压得过配置，认不出的值按没设处理。
fn effective_node_generate_data_ingest(
    configured: Option<bool>,
    env_override: Option<&str>,
) -> bool {
    env_override
        .and_then(parse_bool_flag)
        .or(configured)
        .unwrap_or(false)
}

/// 环境变量名：数据面读哪儿（ADR-053 direct 生成读 / ADR-058 D8）。
///
/// 数据面**只有一条读路由**：`direct`（e3d-io 直接读库文件）。`db` 那一档——读 SurrealDB 的
/// `pe` / `ATT_*` 行、模型计划走 `pe` 打头的旧规划器——2026-09-04 起只是退路，
/// **2026-09-08 随 refactor plan S4 退役**（ADR-058 D8 / 09-04 审核 S5-4；退役前最后一版
/// 打了 git tag `legacy-db-read-route-pe-planner-last`）。这个环境变量从此只剩「认得出 /
/// 认不出」两种状态：`direct`（与不设同义）不出声，其余值——**包括 `db`**——按认不出的值处理：
/// 出声、按未设置。没有任何代码再问「是不是 direct」。
pub const DATA_READ_MODE_ENV: &str = "AIOS_DATA_READ_MODE";

/// `Some(())` = 认出来了（只认 `direct`）；`None` = 没设，或设成认不出的值（含退役的 `db`）。
/// 两者行为相同——数据面本来就只有 direct 一条路——差别只在后者要出声，
/// 见 [`data_read_mode_notice`]。
fn parse_data_read_mode(env_value: Option<&str>) -> Option<()> {
    match env_value?.trim().to_ascii_lowercase().as_str() {
        "direct" => Some(()),
        _ => None,
    }
}

/// `AIOS_DATA_READ_MODE` 设了却认不出来时的一句告警（[`retired_net_window_notice`] 同款：
/// 静默吃掉一个设了的开关是最高级别缺陷之一）。返回 `Some` 时调用方必须把它打出来；
/// 没设、设 `direct`、设成空白都回 `None`。`db` 从 2026-09-08 起也走这里——它不再是一档形态，
/// 而是一个认不出的值：写了它的部署要知道自己**没有**回到 legacy，而是照常跑 direct。
pub fn data_read_mode_notice() -> Option<String> {
    data_read_mode_notice_for(std::env::var(DATA_READ_MODE_ENV).ok().as_deref())
}

fn data_read_mode_notice_for(env_value: Option<&str>) -> Option<String> {
    let raw = env_value?;
    if raw.trim().is_empty() || parse_data_read_mode(Some(raw)).is_some() {
        return None;
    }
    let retired = raw.trim().eq_ignore_ascii_case("db");
    Some(if retired {
        format!(
            "⚠ 环境变量 {DATA_READ_MODE_ENV} = {raw:?}：legacy db 读路由已于 2026-09-08 退役\
             （ADR-058 D8；最后一版在 git tag legacy-db-read-route-pe-planner-last），按未设置处理：\
             数据面照常走 direct 读路由。去掉这个环境变量即可"
        )
    } else {
        format!(
            "⚠ 环境变量 {DATA_READ_MODE_ENV} = {raw:?} 认不出来（只认 direct），按未设置处理：\
             数据面走 direct 读路由（唯一形态）"
        )
    })
}

/// 启动是否自动干活（`DbOption.toml` 的 `startup_autorun`，**默认 true**）。
///
/// 关着时启动只做「让库能用」的那些幂等自愈，不消费队列、不做全量房间重建：
/// 发现照常（重扫入队，队列是准的），执行等人点头。开着时是历史行为。
///
/// 默认取真，继续维护已初始化库。新库是否自动入队由
/// [`auto_initialize_new_dbnums`] 单独控制，默认等待前端手动初始化。
/// 需要连旧库也暂停启动消费的部署可显式配置 `false`。
///
/// 环境变量 [`STARTUP_AUTORUN_ENV`] 压过配置，认 `1/true/yes/on` 与
/// `0/false/no/off`（大小写不敏感）；认不出的值一律当没设，退回配置值——
/// 拼错一个单词就静默改变启动行为是更坏的结果。
pub fn startup_autorun() -> bool {
    effective_startup_autorun(
        load_ext_fields().startup_autorun,
        std::env::var(STARTUP_AUTORUN_ENV).ok().as_deref(),
    )
}

fn effective_startup_autorun(configured: Option<bool>, env_override: Option<&str>) -> bool {
    env_override
        .and_then(parse_bool_flag)
        .or(configured)
        .unwrap_or(true)
}

/// 环境变量名：一次性覆盖 [`data_incremental`]。
pub const DATA_INCREMENTAL_ENV: &str = "AIOS_DATA_INCREMENTAL";

/// 数据增量阶段是否领取共享批次队列（默认 `true`）。
///
/// 关闭只冻结消费，不冻结发现：watcher 与手动入口仍走同一权威入队路径，队列行
/// 原样保留，重新开启后继续执行。
pub fn data_incremental() -> bool {
    effective_incremental_stage(
        load_ext_fields().data_incremental,
        std::env::var(DATA_INCREMENTAL_ENV).ok().as_deref(),
    )
}

/// 环境变量名：一次性覆盖 [`model_incremental`]。
pub const MODEL_INCREMENTAL_ENV: &str = "AIOS_MODEL_INCREMENTAL";

/// 模型增量阶段是否消费模型计划（默认 `true`）。
///
/// 关闭时数据批次复用初始化的延后模型提交纪律：数据、水位与 durable 模型计划
/// 一起落定，模型生成和模型副作用留给重新开启后的空闲轮。
pub fn model_incremental() -> bool {
    effective_incremental_stage(
        load_ext_fields().model_incremental,
        std::env::var(MODEL_INCREMENTAL_ENV).ok().as_deref(),
    )
}

fn effective_incremental_stage(configured: Option<bool>, env_override: Option<&str>) -> bool {
    env_override
        .and_then(parse_bool_flag)
        .or(configured)
        .unwrap_or(true)
}

/// 环境变量名：一次性覆盖 [`model_incremental_types`]（逗号分隔，如 `BRAN,EQUI`）。
pub const MODEL_INCREMENTAL_TYPES_ENV: &str = "AIOS_MODEL_INCREMENTAL_TYPES";

/// 模型增量类型限定（`DbOption.toml` 的 `model_incremental_types`，**默认空 = 不限类型**）。
///
/// 只读扩展字段、不触发 `aios_core::get_db_option()` 的完整配置装载，因此在没有完整
/// 配置的单测环境里也能安全调用（缺文件时回空表 = 不限定）。
///
/// 环境变量 [`MODEL_INCREMENTAL_TYPES_ENV`] 非空时压过配置；两者都没给就是全类型，
/// 判定与引入前逐位相同。生效取值、来源与全部护栏统一由
/// [`crate::data_interface::model_type_scope`] 裁决，别的地方不要直接读这个函数来做
/// 放行判定——那样会绕开「暂扣了要有声」的护栏。
pub fn model_incremental_types() -> Vec<String> {
    model_incremental_types_resolved().0
}

/// 同 [`model_incremental_types`]，并说出名单是从哪儿来的：`true` = 环境变量
/// [`MODEL_INCREMENTAL_TYPES_ENV`]，`false` = 配置文件（含「两边都没给」的空表）。
/// 回执与横幅要点名来源——配置里的名单可能是一个月前写的，环境变量是这一次跑的意图。
pub fn model_incremental_types_resolved() -> (Vec<String>, bool) {
    effective_model_incremental_types(
        load_ext_fields().model_incremental_types.as_deref(),
        std::env::var(MODEL_INCREMENTAL_TYPES_ENV).ok().as_deref(),
    )
}

/// 环境变量里给了非空名单就用它，否则用配置。空白的环境变量当没设——`AIOS_MODEL_INCREMENTAL_TYPES=`
/// 不该把配置里的名单静默清空，也不该被当成「什么都不放行」。第二个返回值 = 是否取自环境变量。
fn effective_model_incremental_types(
    configured: Option<&[String]>,
    env_override: Option<&str>,
) -> (Vec<String>, bool) {
    let from_env = env_override
        .map(|raw| raw.split(',').map(str::to_string).collect::<Vec<_>>())
        .map(|raw| normalise_model_incremental_types(Some(&raw)))
        .filter(|types| !types.is_empty());
    match from_env {
        Some(types) => (types, true),
        None => (normalise_model_incremental_types(configured), false),
    }
}

/// trim + 大写 + 去空 + 去重（保序）。E3D noun 全是大写，配置里写 `bran` 的意图毫无歧义；
/// 写重了不是错误，但回执与 `/health` 里的名单不该看着像两个类型。
fn normalise_model_incremental_types(configured: Option<&[String]>) -> Vec<String> {
    let mut normalised: Vec<String> = Vec::new();
    for raw in configured.unwrap_or_default() {
        let noun = raw.trim().to_ascii_uppercase();
        if noun.is_empty() || normalised.contains(&noun) {
            continue;
        }
        normalised.push(noun);
    }
    normalised
}

/// 旧环境变量名（`AIOS_SPATIAL_COMPUTE`）。**已退役**：空间树装载、同步、常驻房间模型与后置
/// AABB 计算现已恒开，不再支持通过环境变量关闭；若外部环境仍设着它，只会在启动提示与横幅中被点名
/// （[`retired_spatial_compute_notice`] / [`room_membership_notices`]），行为仍按开启执行。
pub const SPATIAL_COMPUTE_ENV: &str = "AIOS_SPATIAL_COMPUTE";

/// 是否执行空间树装载、同步和后置 AABB 阶段（恒开）。
///
/// `AIOS_SPATIAL_COMPUTE` 已退役：即便外部启动脚本仍传入 `AIOS_SPATIAL_COMPUTE=0` / `false` / `off`，
/// 本函数仍恒返回 `true`。
pub fn spatial_compute() -> bool {
    true
}

/// 环境变量 [`SPATIAL_COMPUTE_ENV`] 还设着时的一句启动点名；没设回 `None`。
///
/// 空间树与常驻房间计算现已恒开，设 `AIOS_SPATIAL_COMPUTE=0` 不再能关停它们；静默吃掉会让部署者
/// 误以为自己关了空间计算与房间归属，因此必须在启动提示与横幅里点名「已退役、恒开运行」。
pub fn retired_spatial_compute_notice() -> Option<String> {
    retired_spatial_compute_notice_for(
        std::env::var_os(SPATIAL_COMPUTE_ENV).as_deref(),
        ROOM_HIERARCHY_COMPILED,
    )
}

fn retired_spatial_compute_notice_for(
    env_value: Option<&OsStr>,
    hierarchy: bool,
) -> Option<String> {
    let value = env_value?;
    let running = if hierarchy {
        "按开启运行（空间树与常驻房间计算恒开）"
    } else {
        "空间树按开启运行（编译时没有 project_hd / project_hh 特性，常驻房间模型不建）"
    };
    Some(format!(
        "⚠ 环境变量 {SPATIAL_COMPUTE_ENV} = {value:?} 已退役（空间树与常驻房间模型现已恒开、\
         不再是开关，设了不生效）；{running}。请从环境中移除它"
    ))
}

// `room_incremental()` 与 `room_resident_model()` 两个开关（各带一个 `AIOS_ROOM_*` 环境变量、
// 前者还带单测覆盖守卫）曾在这里——ADR-033 三阶段的房间那一档、ADR-067 D9 的常驻模型开关。
// 随房间流程退役（ADR-073 D7、源码钉 6）：房间归属随每个生成根算出、与模型行同事务落库，
// 「房间阶段」没了，开关只剩一个永远不被问的布尔；常驻房间模型是逐根计算的算法输入，
// 只随编译期 `project_hd` / `project_hh` 特性一道门走。

/// `DbOption.toml` 里 `spec_value_rules` 的一条：`{ value = 1, keywords = ["PIPE"] }`。
///
/// `value` 是专业值（前端 `SiteSpecValue`：1 管道 / 2 电气 / 3 仪表 / 4 暖通 / 5 土建 / 6 结构，0 = 其他），
/// `keywords` 是 SITE 名里要含的片段（大小写不敏感；中文原样比较）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecValueRuleConfig {
    pub value: i64,
    #[serde(default)]
    pub keywords: Vec<String>,
}

/// 缺省的专业派生规则 = legacy 后端 `plant-model-gen/src/fast_model/export_model/spec_info.rs::site_name_to_spec_value`
/// 那张表，逐字搬过来、顺序也一样（首个命中生效；`INST` 排在 `HVAC` 前，`CIVI` 之后才是 `STRU`）。
pub fn default_spec_value_rules() -> Vec<SpecValueRuleConfig> {
    let rule = |value: i64, keywords: &[&str]| SpecValueRuleConfig {
        value,
        keywords: keywords.iter().map(|word| word.to_string()).collect(),
    };
    vec![
        rule(1, &["PIPE"]),
        rule(2, &["ELEC", "DIANQI", "电气"]),
        rule(3, &["INST", "INSTR"]),
        rule(4, &["HVAC"]),
        rule(5, &["CIVI", "CIVIL", "ARCH"]),
        rule(6, &["STRU", "STRUCT"]),
    ]
}

/// 生效的专业派生规则：配置里写了（且非空）用配置的，否则缺省表。
/// 关键字为空的规则不算（永远匹配不上，也不该把后面的规则挡住）。
pub fn spec_value_rules() -> Vec<SpecValueRuleConfig> {
    effective_spec_value_rules(load_ext_fields().spec_value_rules.as_deref())
}

fn effective_spec_value_rules(
    configured: Option<&[SpecValueRuleConfig]>,
) -> Vec<SpecValueRuleConfig> {
    let rules: Vec<SpecValueRuleConfig> = configured
        .filter(|rules| !rules.is_empty())
        .map(|rules| rules.to_vec())
        .unwrap_or_else(default_spec_value_rules)
        .into_iter()
        .map(|rule| SpecValueRuleConfig {
            value: rule.value,
            keywords: rule
                .keywords
                .into_iter()
                .map(|word| word.trim().to_string())
                .filter(|word| !word.is_empty())
                .collect(),
        })
        .filter(|rule| !rule.keywords.is_empty())
        .collect();
    if rules.is_empty() {
        default_spec_value_rules()
    } else {
        rules
    }
}

/// `DbOption.toml` 的 `[mbd_type_rules]`：MBD 统一端点 `GET /api/mbd/v2/object/{refno}` 判标注类型的规则
/// （plant3d-web#103 M7，判型逻辑在 `crate::mbd::object`）。缺省见 [`default_mbd_type_rules`]。
///
/// 判定分两步。先按模型结构认出对象族（`subject`）与归属对象，这一步不看配置以外的名字：BRAN 及其成员 →
/// `pipe`；SUPPO、UDET 支架 `:SUPP`（判规则的 ZONE 名取它属主的名字）、或「支架区」里 ZONE 一级的 STRU / REST
/// 及其下属 → `support`；EQUI 及其 NOZZ / ELCONN / 图元 → `equipment`；WALL / GWALL / STWALL / FLOOR 及其下的
/// FITT / 负体 → `civil`。支架区 = ZONE 的 NAME
/// 含 `support_zone_keywords` 之一，或 PURP 属于 `support_zone_purposes`；ZONE 一级的 STRU / REST 名字含
/// `support_exclude_keywords` 之一的不算支架（PML 支架窗体对名字含 `CIV` 的 STRU 报「Select Supp pls」）。
/// 再按 `rules` 的顺序取第一条 `subject` 相同、`site_keywords` 与 `zone_keywords` 都命中的规则（各自为空 =
/// 不限；非空 = 属主链上 SITE / ZONE 的 NAME 含其中之一），它的 `annotation_type`（plant-mbd
/// `AnnotationType` 的 wire 值）就是结果；一条都不中 = 不可标注。关键字比较都不分大小写，中文原样比。
///
/// ```toml
/// [mbd_type_rules]
/// support_zone_keywords = ["SUPP"]
/// support_zone_purposes = ["SUPP"]
/// support_exclude_keywords = ["CIV"]
///
/// [[mbd_type_rules.rules]]
/// subject = "support"
/// site_keywords = ["INST"]
/// zone_keywords = ["RACK"]
/// annotation_type = "em9_inst_supp"
/// ```
///
/// 段里没写的键取缺省。`rules` 写成空表等于没写（回落缺省规则表）；三张关键字表写成空表就是真的空
/// （例如只认 PURP、不认名字）。`subject` / `annotation_type` 用字符串而不是枚举：认不出的那一条在
/// 判型模块里跳过并点名，不会让整张扩展表跟着读坏（见 [`read_ext_fields`]）。
pub use aios_mbd::config::{
    MbdCivilConfig, MbdTypeRuleConfig, MbdTypeRulesConfig, default_mbd_type_rules,
    effective_mbd_type_rules,
};

pub fn mbd_type_rules() -> MbdTypeRulesConfig {
    effective_mbd_type_rules(load_ext_fields().mbd_type_rules.as_ref())
}

pub fn mbd_civil() -> MbdCivilConfig {
    load_ext_fields().mbd_civil.clone().unwrap_or_default()
}

/// 旧环境变量名（`AIOS_ROOM_MEMBERSHIP`）。**已退役（2026-10-23）**：房间归属不再是开关，还设着只会在
/// 启动横幅被 [`room_membership_notices`] 点名，与 `in_memory_db` / [`IN_MEMORY_DB_ENV`] 同一条先例。
pub const ROOM_MEMBERSHIP_ENV: &str = "AIOS_ROOM_MEMBERSHIP";

/// 本进程算不算房间归属（ADR-073 D1 的逐根房间归属）。
///
/// **2026-10-23 起不再是开关**：只要这个进程算得了房间（[`room_membership_capable`]：编译进了
/// `project_hd` / `project_hh`）就恒开——一个生成根算完几何，紧接着用常驻房间模型里的面板做点包含
/// 筛选、算出它每个构件属于哪些面板，边与模型行同一笔事务落库；判定点只有一处，任务开工冻房间计算器的
/// [`crate::fast_model::model_db_adapter::frozen_room_calculator`]。输入不全（缺 DESI 文件、面板缺几何）
/// 是 `Degraded`，照算（ADR-073 D8–D11）。
///
/// 算不了的进程（编译时没有 `project_hd` / `project_hh` 特性，或本站点在 `DbOption.toml` 里写了
/// `room_enabled = false`，见 [`room_enabled_configured`]）根本不建常驻房间模型（没编特性记 `Unsupported`，
/// 站点关了记 `Disabled`），
/// 返回 `false`：`frozen_room_calculator` 给 `Ok(None)`，模型根照常落库、`model_sesno` 照常前移，只是不写
/// 房间边；那段时间里 `model_sesno` 只承诺模型几何，`/health` 的 `room_membership=false` 是判据，启动横幅点名原因
/// （[`room_membership_off_reason`]）。开着却算不了只会让每个任务都冻不出计算器、全部根按「房间算不出来」判死，
/// 正是 0.1.25 那次全库瘫痪的形状，所以编译期特性这道门留着；`AIOS_SPATIAL_COMPUTE` 已退役，不再允许关闭空间计算。
///
/// `DbOption.toml` 的 `room_membership` 键与环境变量 [`ROOM_MEMBERSHIP_ENV`]（2026-09-10 ~ 2026-10-22 的总开关）
/// 已退役：还认得出来（老配置不进「未知键」告警）、写了不生效，只在启动横幅点名（[`room_membership_notices`]）。
/// 它们不是更早退役的 `room_incremental`（ADR-073 D7）：那个键门的「房间阶段」已经没了。
pub fn room_membership() -> bool {
    #[cfg(test)]
    match ROOM_MEMBERSHIP_OVERRIDE.load(std::sync::atomic::Ordering::SeqCst) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    room_membership_capable()
}

/// 编译时有没有房间层级特性（`project_hd` / `project_hh`，与 `room_topology::RoomHierarchy::configured`
/// 同一对）。
const ROOM_HIERARCHY_COMPILED: bool = cfg!(any(feature = "project_hd", feature = "project_hh"));

/// 这个进程有没有房间体制可用：编译时有没有编进房间层级特性（`project_hd` / `project_hh`），以及本站点
/// 有没有关掉房间（[`room_enabled_configured`]）。`AIOS_SPATIAL_COMPUTE` 已退役，空间计算与常驻房间计算
/// 对具备特性、没关房间的站点恒开。
fn room_membership_capable() -> bool {
    ROOM_HIERARCHY_COMPILED && room_enabled_configured()
}

/// 运行期动态覆盖的房间开关：0 = 未覆盖（读 DbOption.toml），1 = 开，2 = 关。
/// `PUT /api/v1/rooms/rule` 在不重启进程的前提下热更新房间开关时写这里。
static RUNTIME_ROOM_ENABLED: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

/// 运行期动态覆盖的房间认定规则（`PUT /api/v1/rooms/rule` 热更新）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeRoomRuleOverride {
    pub key_words: Option<Vec<String>>,
    pub room_noun: Option<String>,
    pub panel_depth: Option<usize>,
    /// `Some(None)` = 显式不校验房间号；`Some(Some(pat))` = 使用指定正则；`None` = 不覆盖。
    pub name_rule: Option<Option<String>>,
    /// `Some(None)` = 恢复默认提取（按 `-` 分割取最后一段）；`Some(Some(pat))` = 按正则提取；`None` = 不覆盖。
    pub extract_rule: Option<Option<String>>,
}

fn runtime_room_rule_slot() -> &'static std::sync::RwLock<RuntimeRoomRuleOverride> {
    static SLOT: std::sync::OnceLock<std::sync::RwLock<RuntimeRoomRuleOverride>> =
        std::sync::OnceLock::new();
    SLOT.get_or_init(|| std::sync::RwLock::new(RuntimeRoomRuleOverride::default()))
}

/// 热更新本进程的房间开关与认定规则（不需要重启后端；随后调用重新初始化房间模型生效）。
pub fn set_runtime_room_rule(enabled: Option<bool>, next: RuntimeRoomRuleOverride) {
    if let Some(on) = enabled {
        RUNTIME_ROOM_ENABLED.store(
            if on { 1 } else { 2 },
            std::sync::atomic::Ordering::SeqCst,
        );
    }
    if let Ok(mut guard) = runtime_room_rule_slot().write() {
        if let Some(words) = next.key_words {
            guard.key_words = Some(words);
        }
        if let Some(noun) = next.room_noun {
            guard.room_noun = Some(noun);
        }
        if let Some(depth) = next.panel_depth {
            guard.panel_depth = Some(depth);
        }
        if let Some(rule) = next.name_rule {
            guard.name_rule = Some(rule);
        }
        if let Some(extract) = next.extract_rule {
            guard.extract_rule = Some(extract);
        }
    }
}

/// 本进程生效的房间名称关键字：运行期热更新优先，否则读 `DbOption.toml` 的 `room_key_word`。
pub fn effective_room_key_words(db_option: &aios_core::options::DbOption) -> Vec<String> {
    if let Ok(guard) = runtime_room_rule_slot().read() {
        if let Some(words) = &guard.key_words {
            return words.clone();
        }
    }
    db_option.get_room_key_word()
}

/// 本进程生效的房间节点类型与面板搜索层数：运行期热更新 > `DbOption.toml` > 编译期默认。
pub fn effective_room_hierarchy(default_noun: &str, default_depth: usize) -> (String, usize) {
    let ext = load_ext_fields();
    let runtime = runtime_room_rule_slot().read().ok();
    let noun = runtime
        .as_ref()
        .and_then(|g| g.room_noun.as_deref())
        .or(ext.room_noun.as_deref())
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_noun.to_string());
    let depth = runtime
        .as_ref()
        .and_then(|g| g.panel_depth)
        .or(ext.room_panel_depth)
        .filter(|&d| (1..=8).contains(&d))
        .unwrap_or(default_depth);
    (noun, depth)
}

/// 本进程生效的房间号命名规则正则：运行期热更新 > `DbOption.toml`（空串表示不校验） > 编译期默认。
pub fn effective_room_name_rule(default_pattern: Option<&str>) -> Option<String> {
    if let Ok(guard) = runtime_room_rule_slot().read() {
        if let Some(rule) = &guard.name_rule {
            return rule.clone();
        }
    }
    if let Some(raw) = load_ext_fields().room_name_rule.as_deref() {
        let trimmed = raw.trim();
        return if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
    default_pattern.map(str::to_string)
}

/// 本进程生效的房间号提取正则：运行期热更新 > `DbOption.toml` > `None`（默认按 `-` 分割取最后一段）。
pub fn effective_room_extract_rule() -> Option<String> {
    if let Ok(guard) = runtime_room_rule_slot().read() {
        if let Some(rule) = &guard.extract_rule {
            return rule.clone();
        }
    }
    load_ext_fields()
        .room_extract_rule
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 本站点有没有房间：`DbOption.toml` 的 `room_enabled`，不写 = 有。工程里根本没有房间的现场写 `false`，
/// 按「算不了房间」处理，与没编房间层级特性同一条路：常驻房间模型不建、不写房间边、启动不等房间初始化，
/// 空间树照装。只能往关里拨：写 `true` 与不写一样，没编特性的进程照旧算不了。部署面板的设置页与
/// 「创建站点」写的就是这个键。
fn room_enabled_configured() -> bool {
    match RUNTIME_ROOM_ENABLED.load(std::sync::atomic::Ordering::SeqCst) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    load_ext_fields().room_enabled != Some(false)
}

/// 本进程算不了房间时的原因（给横幅 / `/health` / 拒绝文案用）；算得了是 `None`。
/// 与 [`room_membership_capable`] 逐字对应：两道门都关时先说编译期那道。
fn room_unavailable_reason_for(hierarchy: bool, site_rooms: bool) -> Option<String> {
    if !hierarchy {
        return Some("编译时没有 project_hd / project_hh 特性".to_string());
    }
    (!site_rooms).then(|| "本站点关了房间：DbOption.toml 里 room_enabled = false".to_string())
}

/// [`room_membership`] 为 `false` 时给人看的那一句原因（`/health.features.room.reason`、整库房间重算跳过的
/// 警告、`POST /rooms/rebuild` 的拒绝文案都用它）。单测用 [`RoomMembershipOverride`] 按关时编译期特性其实开着，
/// 那时只给一句没有括号的通用说法。
pub fn room_membership_off_reason() -> String {
    match room_unavailable_reason_for(ROOM_HIERARCHY_COMPILED, room_enabled_configured()) {
        Some(reason) => format!("本进程算不了房间（{reason}，常驻房间模型不建）"),
        None => "本进程算不了房间".to_string(),
    }
}

/// 启动横幅里关于房间归属与空间计算要点名的几句；正常运行状态（算得了房间、没有退役键/环境变量残留）一句不出。与
/// [`meshes_dir_notice`] / [`store_mode_notices`] 同一条纪律：写了却不生效的配置必须当场点名——老配置里那句
/// `room_membership = false` 或启动环境里那句 `AIOS_SPATIAL_COMPUTE=0` 会让读配置的人得出「没算房间」的相反结论。
pub fn room_membership_notices() -> Vec<String> {
    room_membership_notices_for(
        load_ext_fields().room_membership,
        std::env::var(ROOM_MEMBERSHIP_ENV).ok().as_deref(),
        std::env::var_os(SPATIAL_COMPUTE_ENV).as_deref(),
        ROOM_HIERARCHY_COMPILED,
        room_enabled_configured(),
    )
}

fn room_membership_notices_for(
    configured: Option<bool>,
    env_override: Option<&str>,
    spatial_env: Option<&OsStr>,
    hierarchy: bool,
    site_rooms: bool,
) -> Vec<String> {
    let unavailable = room_unavailable_reason_for(hierarchy, site_rooms);
    let running = match &unavailable {
        None => "本进程算得了房间，按开跑".to_string(),
        Some(reason) => format!("本进程算不了房间（{reason}），按关跑"),
    };
    let mut notices = Vec::new();
    if let Some(flag) = configured {
        notices.push(format!(
            "⚠ DbOption.toml 里的 room_membership = {flag} 已退役（2026-10-23 起房间归属恒开、不再是开关，\
             写了不生效）；{running}。请删掉这一行"
        ));
    }
    if let Some(raw) = env_override.filter(|raw| !raw.trim().is_empty()) {
        notices.push(format!(
            "⚠ 环境变量 {ROOM_MEMBERSHIP_ENV} = {raw:?} 已退役（2026-10-23 起房间归属恒开、不再是开关，\
             设了不生效）；{running}。请去掉它"
        ));
    }
    if let Some(notice) = retired_spatial_compute_notice_for(spatial_env, hierarchy) {
        notices.push(notice);
    }
    if let Some(reason) = unavailable {
        notices.push(format!(
            "房间归属计算：本进程算不了房间（{reason}，常驻房间模型不建）——按关处理：\
             模型根与 model_sesno 照常推进，不写房间边"
        ));
    }
    notices
}

/// 单测里把 [`room_membership`] 摁成某个取值的进程内覆盖（0 = 按配置来）。
///
/// 形状与 [`RoomIncrementalOverride`] 同一套、理由同一条：两条分支都得有用例走到，而
/// lib 测试是多线程进程，`std::env::set_var` 不能用。整段挂在 `cfg(test)` 下。
#[cfg(test)]
static ROOM_MEMBERSHIP_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
static ROOM_MEMBERSHIP_OVERRIDE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 覆盖的作用域守卫：离开作用域即恢复「按配置来」，用例之间不会互相串。
#[cfg(test)]
pub(crate) struct RoomMembershipOverride {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl RoomMembershipOverride {
    pub(crate) fn set(on: bool) -> Self {
        let lock = ROOM_MEMBERSHIP_OVERRIDE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ROOM_MEMBERSHIP_OVERRIDE.store(if on { 1 } else { 2 }, std::sync::atomic::Ordering::SeqCst);
        Self { _lock: lock }
    }
}

#[cfg(test)]
impl Drop for RoomMembershipOverride {
    fn drop(&mut self) {
        ROOM_MEMBERSHIP_OVERRIDE.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

/// 环境变量名：一次性覆盖 [`model_xgeometry_gate`]，不必改配置文件。
pub const MODEL_XGEOMETRY_GATE_ENV: &str = "AIOS_MODEL_XGEOMETRY_GATE";

/// XGEOMETRY 入口门开不开（`DbOption.toml` 的 `model_xgeometry_gate`，**默认 false**）。
///
/// 这是核对表 R2（T2.2）的灰度开关：core 对「自身或任一祖先是 XGEOM」的元素一律
/// 不进局部更新（显式几何走另一条路），我们此前把它卷进增量。开着时计划层在入口
/// 把这类变更从 regen / transform / delete-cleanup 三个集合里摘掉；关着时行为与
/// 引入前逐字相同。默认关，按计划灰度打开（每一步单独可回滚）。
///
/// 环境变量 [`MODEL_XGEOMETRY_GATE_ENV`] 压过配置，取值规则同 [`startup_autorun`]。
pub fn model_xgeometry_gate() -> bool {
    #[cfg(test)]
    match MODEL_XGEOMETRY_GATE_OVERRIDE.load(std::sync::atomic::Ordering::SeqCst) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    effective_default_off_switch(
        load_ext_fields().model_xgeometry_gate,
        std::env::var(MODEL_XGEOMETRY_GATE_ENV).ok().as_deref(),
    )
}

/// 环境变量名：一次性覆盖 [`model_significant_over_point`]，不必改配置文件。
pub const MODEL_SIGNIFICANT_OVER_POINT_ENV: &str = "AIOS_MODEL_SIGNIFICANT_OVER_POINT";

/// significant 位压过 point 跳过（`DbOption.toml` 的 `model_significant_over_point`，
/// **默认 false**）。
///
/// 这是核对表 R9 第二步（T2b）的灰度开关：core 位表判显著的 noun 即使字典
/// `point = true` 也能当生成根。按 E3D 3.1 快照的离线对账，44 个 point noun 里 core 判显著的
/// 只有 `AIDTEX` 一个，所以开关只改变 AIDTEX 的归属；关着时行为与引入前逐字相同。
/// 两态各一条断言在 `generation_root::tests::significant_over_point_only_promotes_aidtex_when_enabled`；
/// 「44 个 point noun 逐个跑、两态恰好只差 AIDTEX」由
/// `generation_root::tests::the_significant_over_point_override_only_moves_aidtex` 钉着。
/// 判据是 `core_significant_bit(noun) == Some(true)`——快照外的 noun 开关开着也不抬根（C1-3）。
///
/// 环境变量 [`MODEL_SIGNIFICANT_OVER_POINT_ENV`] 压过配置，取值规则同
/// [`startup_autorun`]。
pub fn model_significant_over_point() -> bool {
    #[cfg(test)]
    match MODEL_SIGNIFICANT_OVER_POINT_OVERRIDE.load(std::sync::atomic::Ordering::SeqCst) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    effective_default_off_switch(
        load_ext_fields().model_significant_over_point,
        std::env::var(MODEL_SIGNIFICANT_OVER_POINT_ENV)
            .ok()
            .as_deref(),
    )
}

/// 环境变量名：一次性覆盖 [`model_entry_drop_no_geometry`]，不必改配置文件。
pub const MODEL_ENTRY_DROP_NO_GEOMETRY_ENV: &str = "AIOS_MODEL_ENTRY_DROP_NO_GEOMETRY";

/// T2c 第一批入口丢弃门（`DbOption.toml` 的 `model_entry_drop_no_geometry`，
/// **默认 false**）。
///
/// 开启时，仅从模型工作分区中丢弃 core 判为既非 significant 也非 primitive、且
/// dabacon 字典没有 `geomset` / `extrusion` / 非零 `graphics_behaviour` 的已知 noun。
/// 数据明细与未知 noun 不受影响。
pub fn model_entry_drop_no_geometry() -> bool {
    #[cfg(test)]
    match MODEL_ENTRY_DROP_NO_GEOMETRY_OVERRIDE.load(std::sync::atomic::Ordering::SeqCst) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    effective_default_off_switch(
        load_ext_fields().model_entry_drop_no_geometry,
        std::env::var(MODEL_ENTRY_DROP_NO_GEOMETRY_ENV)
            .ok()
            .as_deref(),
    )
}

/// 环境变量名：一次性覆盖 [`model_skip_metadata_only_changes`]，不必改配置文件。
pub const MODEL_SKIP_METADATA_ONLY_CHANGES_ENV: &str = "AIOS_MODEL_SKIP_METADATA_ONLY_CHANGES";

/// direct 窗口规划器的元数据门（`DbOption.toml` 的 `model_skip_metadata_only_changes`，
/// **默认 true**，2026-09-08；2026-09-15 S6 语义变宽、开关名不变）。
///
/// 开着时 `WindowRootSources::collect` 经 e3d-model `plan_update_with` 给规划器一条谓词
/// （`window_root_plan::change_metadata_tier`）：一个 Modified 候选的改动**全部**落在
/// `model_impact::attribute_is_metadata_only` 放行的属性上（E3D 字典 DCHC=0 **且** 生成器不读——
/// 两票；S6 之前是效果表 DataOnly ∧ DCHC=0 的 `NAME / DESC / PURP / FUNC / LCHKDA` 五个；2026-09-17 Q6 起
/// 戳 `CACHID` 由 e3d-model 的戳表拿第一票——字典按构造收不到它；2026-09-19 起 `SPAMAP` 同档进戳表）、且成员 /
/// 属主 / 类型 / opaque 都没动
/// → 记 `no_model`（回执分 `metadata_only` 老名单 / `unread_attribute` 新档 / `cache_stamp` 只戳三个计数）、
/// 不上卷、不级联；它的根不因它进 `regen`；`cache_stamp` 那一档还从凭证前移比例护栏的分子里净掉
/// （`window_root_plan::WindowImpact::cache_stamp`，2026-09-19——整库戳扫写不再把窗顶成退化）。账本照记；闭包种子按戳分
/// （GitHub #76，2026-10-27，`window_root_plan::metadata_only_change_seeds_no_root`）：放行属性里**不带戳**的候选不再做
/// 祖先闭包的种子，它的根不因它进 `regen`、按 `advance` 走（库级承诺到 T）；只有戳跳了、或放行属性里夹着戳的照旧做种子
/// （级联关着时只有戳能把引用者的根留在 `regen`，2026-09-17 那条前置不碰）。房间结构触发（改名进 `RoomRecalcPanel`，读的是操作清单
/// 不是闭包）与设计引用级联都不受影响。此前（2026-09-08 → 2026-10-27）放行候选照做种子，它的根整根重算、几何逐字不变只推回执
/// （夹具 `data` 只改 EQUI 的 NAME 就是 342 ms 白算一根）；更早 direct 路径对「改了哪个属性」一律不分：改一个 ELBO 的 NAME
/// 就是它的 BRAN 整根重算。
///
/// 这是「少算」方向的开关，所以留着关的位置：关上就逐位回到 2026-09-08 之前。环境变量
/// [`MODEL_SKIP_METADATA_ONLY_CHANGES_ENV`] 压过配置，取值规则同 [`startup_autorun`]。
pub fn model_skip_metadata_only_changes() -> bool {
    effective_model_skip_metadata_only_changes(
        load_ext_fields().model_skip_metadata_only_changes,
        std::env::var(MODEL_SKIP_METADATA_ONLY_CHANGES_ENV)
            .ok()
            .as_deref(),
    )
}

fn effective_model_skip_metadata_only_changes(
    configured: Option<bool>,
    env_override: Option<&str>,
) -> bool {
    env_override
        .and_then(parse_bool_flag)
        .or(configured)
        .unwrap_or(true)
}

/// 环境变量名：一次性覆盖 [`model_rebuild_on_generator_change`]，不必改配置文件。
pub const MODEL_REBUILD_ON_GENERATOR_CHANGE_ENV: &str = "AIOS_MODEL_REBUILD_ON_GENERATOR_CHANGE";

/// 生成器变了就整库重排（`DbOption.toml` 的 `model_rebuild_on_generator_change`，**默认 true**，GitHub #73，
/// 2026-10-27）。
///
/// 开着时启动复核（`startup_reconcile`）与 `update/execute`（`generator_reconcile::reconcile_generator_now`）把水位行的
/// 库级生成器落款（`dbnum_watermark.model_generator`，任务收尾随 `model_sesno` 同盖）与本进程的生成器指纹
/// （`fast_model::generator_identity`：e3d-model vendor 构建身份 + 本仓版本 + 画法规则标签）比：不一致（含旧行没有
/// 落款）的 DESI 库各排一条 `ModelOnly` 起点 0——与 `POST /api/v1/dbnums/{dbnum}/model/rebuild` 同一条任务，由 worker
/// 照常跑。关着时只在 `/health` 点名（`initialization.startup.reconcile.generator_stale_dbnums`、
/// `generator_reconcile.stale`），重算仍靠人手打 rebuild。第一次带着这条上线会把每个盖过模型水位的库都排一遍：
/// 那正是换过 vendor 却从没按新口径整库算过的库（#73 的 1112 / 7997 / 7999 / 7329）。环境变量
/// [`MODEL_REBUILD_ON_GENERATOR_CHANGE_ENV`] 压过配置，取值规则同 [`startup_autorun`]。
pub fn model_rebuild_on_generator_change() -> bool {
    effective_model_rebuild_on_generator_change(
        load_ext_fields().model_rebuild_on_generator_change,
        std::env::var(MODEL_REBUILD_ON_GENERATOR_CHANGE_ENV)
            .ok()
            .as_deref(),
    )
}

fn effective_model_rebuild_on_generator_change(
    configured: Option<bool>,
    env_override: Option<&str>,
) -> bool {
    env_override
        .and_then(parse_bool_flag)
        .or(configured)
        .unwrap_or(true)
}

/// 环境变量名：一次性覆盖 [`model_transform_cheap_path`]，不必改配置文件。
pub const MODEL_TRANSFORM_CHEAP_PATH_ENV: &str = "AIOS_MODEL_TRANSFORM_CHEAP_PATH";

/// 刚体前移便宜路径开不开（`DbOption.toml` 的 `model_transform_cheap_path`，ADR-066，2026-09-08；
/// **默认开**，2026-10-14 起，见下）。
///
/// 开着时窗口规划器多一个 `transform` 桶：一窗里只动了 `POS / ORI`（e3d-model
/// `ElementDiff::is_placement_only`）、且不在路由容器 / 点容器 / `CWBRAN` 之内的锚点，其名下
/// **已安定**的生成根不再整根重算，改为在 dbnum Task 里对投影记录左乘刚体增量
/// `Δ = W_T(a)·W_S(a)⁻¹`（规划期算好随计划携带），再按 regen 同一条路发布一次（同锁、同守卫、
/// 同回执、同房间 / 空间收尾）。关着时 `transform` 桶为空、一切进 `regen`，计划与今天逐位相同。
///
/// 这是「少算」方向的开关。**2026-10-14 翻默认开**（Issue #36，分支 `feat/issues-36-50-34`）：
/// live #2 真机链验证清单与验收 3 性能测试方案已备好（`docs/evidence/2026-10-14-adr066-live2-*.md`），
/// 用户拍板先翻默认、跑验证、不通过再回退。环境变量 [`MODEL_TRANSFORM_CHEAP_PATH_ENV`] 压过配置，
/// 取值规则同 [`startup_autorun`]。与元数据门 [`model_skip_metadata_only_changes`] 彼此独立。
///
/// 开着也要 P4（[`model_design_reference_cascade`]）开着才分桶：同一根里靠引用定位、却不在锚点子树里的元素
/// 只会被 E3D 盖戳，能把那根挡回 `regen` 的只有 P4 的目标集（`WindowRootSources::rigid_motion_cascade_off`）。
pub fn model_transform_cheap_path() -> bool {
    effective_model_transform_cheap_path(
        load_ext_fields().model_transform_cheap_path,
        std::env::var(MODEL_TRANSFORM_CHEAP_PATH_ENV)
            .ok()
            .as_deref(),
    )
}

fn effective_model_transform_cheap_path(
    configured: Option<bool>,
    env_override: Option<&str>,
) -> bool {
    env_override
        .and_then(parse_bool_flag)
        .or(configured)
        .unwrap_or(true) // 2026-10-14 翻默认开（Issue #36）
}

/// 环境变量名：一次性覆盖 [`model_unit_level_publish`]，不必改配置文件。
pub const MODEL_UNIT_LEVEL_PUBLISH_ENV: &str = "AIOS_MODEL_UNIT_LEVEL_PUBLISH";

/// 单元级发布开不开（`DbOption.toml` 的 `model_unit_level_publish`，**默认开**，ADR-080 D9，
/// 2026-10-14 翻成默认开；2026-09-16 首版时为关）。缺键 / 环境变量未设时走
/// `effective_default_on_switch`，缺省为 `true`；只有显式 `false` 才关。
///
/// 开着时 DESI 窗口规划器在计划上带出本窗的基线 S（`ModelUpdatePlan::unit_publish_base_sesno`），
/// dbnum Task 里的 regen 单元先交给单元级执行体（`E3dModelService::republish_roots_by_unit_delta_from_window`）：
/// 只重建 `plan_update(S→T)` 点名的那几件，以 `Partial` 提交叠在根回执之下发布（章由存储在写锁里盖）；
/// 闸 / 完整性门 / 生产方任一条不成就回退整根重算，回退永远正确。关着时计划上那一格是 `None`、
/// 执行体一次都不被叫到，与今天逐位相同（实施约束 9）。
///
/// 两条便宜路的优先序定死为 **transform 优先、unit 兜底**（实施约束 7）：一根同时判成刚体前移与
/// 单元级时先走 [`model_transform_cheap_path`] 那一路，它回退下来的才试单元级，再不成才整根重算。
///
/// 开着时规划器还会把 `regen` 里**只被账本去向 `no_model` 的候选碰到**的根点名
/// （`ModelUpdatePlan::unit_publish_no_model_only_roots`，ADR-080 D10，2026-09-17）：那种根这一窗名下没有一件
/// 几何要变（Q6 第一手已把只跳 `CACHID` 戳的候选从上卷里摘掉），单元路对它切出的空子计划发一份空的 `Partial`
/// 只推回执，不再整根重算。**D10 的前置写死**（用户 2026-09-17 拍板「级联关着 ⇒ D10 不分桶」，安全优先）：
/// [`model_structural_connection_cascade`] / [`model_cable_endpoint_cascade`] / [`model_design_reference_cascade`]
/// 三条**都开着**规划器才分桶——跨根设计引用的引用者只被盖戳这一形状，今天靠戳做种子整根 regen 收住，D10 之后
/// 只有级联的目标集能把引用者的根挡在桶外；有一条关着，整窗一根都不点名、空子计划照旧回退整根 regen，
/// 计划 warnings 里报一句为什么。
///
/// 这是「少算」方向的开关。**2026-10-14 翻默认开**（Issue #50，分支 `feat/issues-36-50-34`）：
/// 窗口计划缓存（含 `DbSet`/`SourceIndex` 句柄移交）+ 按根大小设门（豁免 D10 零几何根）已落地，
/// 消除同一窗重复 `plan_update` 与 `generation_input` 单槽位乒乓逐出开销。按工程分开重跑的 A6 对拍
/// diff 为 0、A7 整窗单元路更快，覆盖范围与已知缺口见 `verification/2026-10-14-a6-test-report.md`。
/// 环境变量 [`MODEL_UNIT_LEVEL_PUBLISH_ENV`] 压过配置，取值规则同 [`startup_autorun`]。
pub fn model_unit_level_publish() -> bool {
    effective_default_on_switch(
        load_ext_fields().model_unit_level_publish,
        std::env::var(MODEL_UNIT_LEVEL_PUBLISH_ENV).ok().as_deref(),
    )
}

/// 环境变量名：一次性覆盖 [`model_structural_connection_cascade`]，不必改配置文件。
pub const MODEL_STRUCTURAL_CONNECTION_CASCADE_ENV: &str =
    "AIOS_MODEL_STRUCTURAL_CONNECTION_CASCADE";

/// 结构连接正向级联（`DbOption.toml` 的 `model_structural_connection_cascade`，**默认 false**）。
///
/// 联动对齐计划（`2026-09-06-core3d-cascade-parity-dev-plan.md` §3 C2）的灰度开关：direct 窗口
/// 规划器对变更的 `SCTN` / `GENSEC` / `STWALL` / `WALL`（`JOIS` / `JOIE`）、`PJOI` / `SJOI` / `SUBJ` /
/// `FIXING`（`CREF`）、`CMPF`（`CFRA`）正向读连接属性、到对端核对回指，把对端 owner 链上的生成根
/// 并进 `touched`——core `change/EVALAT` 规则 K → `ADSTCH` 的同形。对端落在别的设计库时本窗不上卷，计划带着它
/// 交给跨库交接（`cross_db_handoff`，2026-10-01，GitHub #34 前置 2）。关着时一次文件读都不发生，
/// `regen` 与引入前逐字相同；三态契约在 `structural_connection::tests`，真库窗口
/// （`aps7200_0001` 3→4、`aps250110_0001` 29→30）与九个钉死窗口两态逐字相同在
/// `structural_connection::tests::live`。
///
/// 环境变量 [`MODEL_STRUCTURAL_CONNECTION_CASCADE_ENV`] 压过配置，取值规则同 [`startup_autorun`]。
pub fn model_structural_connection_cascade() -> bool {
    #[cfg(test)]
    match MODEL_STRUCTURAL_CONNECTION_CASCADE_OVERRIDE.load(std::sync::atomic::Ordering::SeqCst) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    effective_default_off_switch(
        load_ext_fields().model_structural_connection_cascade,
        std::env::var(MODEL_STRUCTURAL_CONNECTION_CASCADE_ENV)
            .ok()
            .as_deref(),
    )
}

/// 环境变量名：一次性覆盖 [`model_cable_endpoint_cascade`]，不必改配置文件。
pub const MODEL_CABLE_ENDPOINT_CASCADE_ENV: &str = "AIOS_MODEL_CABLE_ENDPOINT_CASCADE";

/// 电缆端点 / 路由反向级联（`DbOption.toml` 的 `model_cable_endpoint_cascade`，**默认开**——2026-10-17 翻开，
/// GitHub #35 Phase C：`e3d-model` 电缆 `EXTGEO` 路由几何对拍收敛、桥架附着点与子路径输入上卷补齐、
/// 30 个真库窗口开关两态逐字相同、APS 跨库 196 条端点边 + 152 条 `EXTGEO` 路由边全部命中折回 `CABLE` 根；
/// 验收单 `docs/plans/2026-10-17-cable-endpoint-cascade-default-on-checklist.md`，此前默认关）。
///
/// 联动对齐计划（`2026-09-06-core3d-cascade-parity-dev-plan.md` §3 C8 同库版）的灰度开关：direct
/// 窗口规划器对变更的 `EQUI` / `ELCONN`（core 规则 F `ELCXRF`）与 `CWBRAN`（规则 E `CLIST`，含附着点
/// `HATTA` / `TATTA` / `RATTA` / `RNODE` 与 `CWBRAN` 子树内的 `RPATH` / `POINTR` / 桥架件上卷）到本库
/// T 端文件自带的 `STAREF` / `ENDREF` 反向引用表点查引用它们的电缆（`CABLE` 或其 `EXTGEO` 段），把
/// 电缆 owner 链上的生成根并进 `touched`——core 那两个伪属性底下就是 `DB_RefTableIterator`
/// （证据 `2026-09-06-ida-core3d-change-evalat-cascade.md` §8.6）。跨库版（2026-10-01，GitHub #35）：同一批键
/// 到 MDB 其余设计成员各自的同名表点查，别的库里的电缆随计划交给跨库交接（`cross_db_handoff`），落地之后给
/// 那个库排一条只带名单的 `ModelOnly`。关着时不开引擎、不查表，`regen` 与引入前逐字相同；三态契约在
/// `cable_endpoint::tests`，真库（`zdj7200_0001` 六根电缆的假定源 + 现有窗口两态逐字相同、APS 跨库端点
/// 查回别的库的电缆）在 `cable_endpoint::tests::live`。
///
/// 环境变量 [`MODEL_CABLE_ENDPOINT_CASCADE_ENV`] 压过配置，取值规则同 [`startup_autorun`]。
pub fn model_cable_endpoint_cascade() -> bool {
    #[cfg(test)]
    match MODEL_CABLE_ENDPOINT_CASCADE_OVERRIDE.load(std::sync::atomic::Ordering::SeqCst) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    effective_default_on_switch(
        load_ext_fields().model_cable_endpoint_cascade,
        std::env::var(MODEL_CABLE_ENDPOINT_CASCADE_ENV)
            .ok()
            .as_deref(),
    )
}

/// 环境变量名：一次性覆盖 [`model_design_reference_cascade`]，不必改配置文件。
pub const MODEL_DESIGN_REFERENCE_CASCADE_ENV: &str = "AIOS_MODEL_DESIGN_REFERENCE_CASCADE";

/// 设计侧通用一跳反查（`DbOption.toml` 的 `model_design_reference_cascade`，**默认开**——2026-09-30 翻开，
/// GitHub #32：31 个带 `POSREF` 表的设计库各自答得出自己的引用者、93 个真库窗口两态逐字相同、ams8000
/// 九个钉死窗口开关两态桶位逐字相同；此前默认关）。
///
/// 级联查询换源计划（`2026-09-06-cascade-query-via-dab-ref-tables-plan.md` P4）的开关：direct
/// 窗口规划器对 `plan_update` 报出的每个变更元素，到 **MDB 每个设计库**自带的 kind-16 反向引用表
/// 逐库点查「谁引用它」（表在就查，判据与 P1 同一条）。783 库差表里设计→设计、跨单元、e3d-model
/// 几何真读的引用属性只有 `POSREF` 一条（`docs/evidence/2026-09-06-ref-rev-vs-file-table-coverage.md`
/// §1.3），所以只有它的引用者上卷成根并进 `touched`；其余属性**只记账不改行为**，等几何覆盖扩到
/// 读它们那天入口已经在原位。
///
/// 反查判不了（变更件数超上限、成员库打不开、表读挂）时按计划 §2 原则 3「宁多算不漏算」退化：
/// 放弃凭证前移，这一窗所有已持久化的根重算，回执点名原因。关掉（`= false` 或环境变量置 0）时不开任何
/// 成员库、不查表，`regen` 与引入前逐字相同；三态契约在 `reverse_reference::tests`，真库两态对拍在
/// `reverse_reference::tests::live`。
///
/// 环境变量 [`MODEL_DESIGN_REFERENCE_CASCADE_ENV`] 压过配置，取值规则同 [`startup_autorun`]。
pub fn model_design_reference_cascade() -> bool {
    #[cfg(test)]
    match MODEL_DESIGN_REFERENCE_CASCADE_OVERRIDE.load(std::sync::atomic::Ordering::SeqCst) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    effective_default_on_switch(
        load_ext_fields().model_design_reference_cascade,
        std::env::var(MODEL_DESIGN_REFERENCE_CASCADE_ENV)
            .ok()
            .as_deref(),
    )
}

/// 默认开的开关的统一取值规则：环境变量（严格布尔，双向可压）> 配置 > `true`。
/// 拼错的环境变量退回配置值，理由同 [`effective_startup_autorun`]；与 [`effective_default_off_switch`] 对称
/// （2026-09-30 随 `model_design_reference_cascade` 翻默认引入，2026-10-14 复用于 Issue #36 / #50 翻默认）。
fn effective_default_on_switch(configured: Option<bool>, env_override: Option<&str>) -> bool {
    env_override
        .and_then(parse_bool_flag)
        .or(configured)
        .unwrap_or(true)
}

/// 默认关的灰度开关的统一取值规则：环境变量（严格布尔，双向可压）> 配置 > `false`。
/// 拼错的环境变量退回配置值，理由同 [`effective_startup_autorun`]。
fn effective_default_off_switch(configured: Option<bool>, env_override: Option<&str>) -> bool {
    env_override
        .and_then(parse_bool_flag)
        .or(configured)
        .unwrap_or(false)
}

/// 环境变量名：覆盖 [`group_scosel`]，不必改配置文件。
/// `0` / `false` / `no` / `off` 关，`1` / `true` / `yes` / `on` 开；拼错退回配置值。
pub const GROUP_SCOSEL_ENV: &str = "AIOS_GROUP_SCOSEL";

/// GPSET 规则组 `SCOSEL` 求值开不开（`DbOption.toml` 的 `group_scosel`，**默认开**）。
///
/// E3D 没有这个开关。gen-model 默认有非空 `SCOSEL` 就求值；这道开关只用于回退到旧口径。
/// 取值顺序是环境变量（严格布尔，双向可压）> 配置 > `true`（[`effective_default_on_switch`]）：
/// 配置缺省、未写或写 `true` 时开；显式 `false`，或 [`GROUP_SCOSEL_ENV`] 为 `0` / `false` 时关。
///
/// APS 真库 28 个 GPSET **全部**是存储成员为 0 的规则组，引入前点开是空白；开着时解析视图按
/// `SCOSEL` 求值追加命中成员（`ResolvedMember::Rule`，`via` 是 `null`），子树展开与生成根解析
/// 由现有机制自动继承。
///
/// 显式关闭时不读 `SCOSEL`、不建求值域，全部响应与旧口径**逐字相同**
/// （契约快照 `tests/fixtures/group-contract/tree-children-resolved-gpset-switch-off.json` 钉住）。
/// 环境变量压过配置，取值规则同 [`startup_autorun`]。
pub fn group_scosel() -> bool {
    #[cfg(any(test, feature = "test-helpers"))]
    match GROUP_SCOSEL_OVERRIDE.load(std::sync::atomic::Ordering::SeqCst) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    effective_default_on_switch(
        load_ext_fields().group_scosel,
        std::env::var(GROUP_SCOSEL_ENV).ok().as_deref(),
    )
}

/// 单测里摁住 [`group_scosel`] 的进程内覆盖（0 = 按配置来）。形状与
/// [`XgeometryGateOverride`] 一致，理由见那里：lib 测试是多线程进程，`std::env::set_var`
/// 在 2024 edition 起是 unsafe 的。
#[cfg(any(test, feature = "test-helpers"))]
static GROUP_SCOSEL_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(any(test, feature = "test-helpers"))]
static GROUP_SCOSEL_OVERRIDE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(any(test, feature = "test-helpers"))]
pub struct GroupScoselOverride {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(any(test, feature = "test-helpers"))]
impl GroupScoselOverride {
    pub fn set(on: bool) -> Self {
        let lock = GROUP_SCOSEL_OVERRIDE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        GROUP_SCOSEL_OVERRIDE.store(if on { 1 } else { 2 }, std::sync::atomic::Ordering::SeqCst);
        Self { _lock: lock }
    }
}

#[cfg(any(test, feature = "test-helpers"))]
impl Drop for GroupScoselOverride {
    fn drop(&mut self) {
        GROUP_SCOSEL_OVERRIDE.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

/// 环境变量名：一次性关掉 [`model_element_cache`]，不必改配置文件。
pub const MODEL_ELEMENT_CACHE_ENV: &str = "AIOS_MODEL_ELEMENT_CACHE";

/// 生成用 `DbSet` 的**池级元素缓存**开不开（**默认开**，2026-09-14）。
///
/// `DbSet::element` 每次造新句柄，句柄级 `OnceLock` 只挡得住同一个句柄上的重复；owner 链上溯
/// 与目录链走查（`SPRE→SPCO→CATR→SCOM→GMRE`）会把同一批祖先、同一批目录件反复查索引反复解析。
/// AMS 实测（`2026-09-14-zone-partitioned-model-persistence-dev-plan.md`）：7999 的 15,968 个元素
/// 跑出 **537 万次点查、264 s**，占生成 CPU 的 85%；开着之后点查 4.6 万次、生成 71.0 → 3.84 s。
/// 7997 是 18.2 → 7.19 s，1112 是 2.4 → 1.45 s。
///
/// **代价是内存**：缓存**满则整张清**（上限见 [`model_element_cache_max_entries`]，默认 200,000 条），
/// 清空后下一次读再从文件装、那一小段重新变冷；产物逐字不变。整库生成一轮是有界的，所以默认开；
/// 长驻进程按库全量读不是，真撞上内存墙就用
/// [`MODEL_ELEMENT_CACHE_ENV`]`=false` 关掉它——关掉只是慢回去，产物逐字不变
/// （三个库的 `READBACK` 六项开关两态逐字相同）。
pub fn model_element_cache() -> bool {
    effective_model_element_cache(std::env::var(MODEL_ELEMENT_CACHE_ENV).ok().as_deref())
}

/// 只认环境变量的默认开开关：拼错了当没设（回默认开），理由同 [`effective_startup_autorun`]。
fn effective_model_element_cache(env_override: Option<&str>) -> bool {
    env_override.and_then(parse_bool_flag).unwrap_or(true)
}

/// 单测里摁住 [`model_xgeometry_gate`] 的进程内覆盖（0 = 按配置来）。
/// 两条分支都得有用例走到，而 lib 测试是一个多线程进程，`std::env::set_var` 在 2024 edition
/// 起就是 unsafe 的（并发读环境是数据竞争）；覆盖整段挂在 `cfg(test)` 下，发布二进制里
/// 连这几行都不存在。本文件里其余 `*Override` 守卫都是这一套形状。
#[cfg(test)]
static MODEL_XGEOMETRY_GATE_OVERRIDE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
static MODEL_XGEOMETRY_GATE_OVERRIDE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) struct XgeometryGateOverride {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl XgeometryGateOverride {
    pub(crate) fn set(on: bool) -> Self {
        let lock = MODEL_XGEOMETRY_GATE_OVERRIDE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        MODEL_XGEOMETRY_GATE_OVERRIDE
            .store(if on { 1 } else { 2 }, std::sync::atomic::Ordering::SeqCst);
        Self { _lock: lock }
    }
}

#[cfg(test)]
impl Drop for XgeometryGateOverride {
    fn drop(&mut self) {
        MODEL_XGEOMETRY_GATE_OVERRIDE.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

/// 单测里摁住 [`model_significant_over_point`] 的进程内覆盖（0 = 按配置来）。
#[cfg(test)]
static MODEL_SIGNIFICANT_OVER_POINT_OVERRIDE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
static MODEL_SIGNIFICANT_OVER_POINT_OVERRIDE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) struct SignificantOverPointOverride {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl SignificantOverPointOverride {
    pub(crate) fn set(on: bool) -> Self {
        let lock = MODEL_SIGNIFICANT_OVER_POINT_OVERRIDE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        MODEL_SIGNIFICANT_OVER_POINT_OVERRIDE
            .store(if on { 1 } else { 2 }, std::sync::atomic::Ordering::SeqCst);
        Self { _lock: lock }
    }
}

#[cfg(test)]
impl Drop for SignificantOverPointOverride {
    fn drop(&mut self) {
        MODEL_SIGNIFICANT_OVER_POINT_OVERRIDE.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
static MODEL_ENTRY_DROP_NO_GEOMETRY_OVERRIDE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
static MODEL_ENTRY_DROP_NO_GEOMETRY_OVERRIDE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) struct ModelEntryDropNoGeometryOverride {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl ModelEntryDropNoGeometryOverride {
    pub(crate) fn set(on: bool) -> Self {
        let lock = MODEL_ENTRY_DROP_NO_GEOMETRY_OVERRIDE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        MODEL_ENTRY_DROP_NO_GEOMETRY_OVERRIDE
            .store(if on { 1 } else { 2 }, std::sync::atomic::Ordering::SeqCst);
        Self { _lock: lock }
    }
}

#[cfg(test)]
impl Drop for ModelEntryDropNoGeometryOverride {
    fn drop(&mut self) {
        MODEL_ENTRY_DROP_NO_GEOMETRY_OVERRIDE.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

/// 单测里摁住 [`model_structural_connection_cascade`] 的进程内覆盖（0 = 按配置来）。
#[cfg(test)]
static MODEL_STRUCTURAL_CONNECTION_CASCADE_OVERRIDE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
static MODEL_STRUCTURAL_CONNECTION_CASCADE_OVERRIDE_LOCK: std::sync::Mutex<()> =
    std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) struct StructuralConnectionCascadeOverride {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl StructuralConnectionCascadeOverride {
    pub(crate) fn set(on: bool) -> Self {
        let lock = MODEL_STRUCTURAL_CONNECTION_CASCADE_OVERRIDE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        MODEL_STRUCTURAL_CONNECTION_CASCADE_OVERRIDE
            .store(if on { 1 } else { 2 }, std::sync::atomic::Ordering::SeqCst);
        Self { _lock: lock }
    }
}

#[cfg(test)]
impl Drop for StructuralConnectionCascadeOverride {
    fn drop(&mut self) {
        MODEL_STRUCTURAL_CONNECTION_CASCADE_OVERRIDE.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

/// 单测里摁住 [`model_cable_endpoint_cascade`] 的进程内覆盖（0 = 按配置来）。
#[cfg(test)]
static MODEL_CABLE_ENDPOINT_CASCADE_OVERRIDE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
static MODEL_CABLE_ENDPOINT_CASCADE_OVERRIDE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) struct CableEndpointCascadeOverride {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl CableEndpointCascadeOverride {
    pub(crate) fn set(on: bool) -> Self {
        let lock = MODEL_CABLE_ENDPOINT_CASCADE_OVERRIDE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        MODEL_CABLE_ENDPOINT_CASCADE_OVERRIDE
            .store(if on { 1 } else { 2 }, std::sync::atomic::Ordering::SeqCst);
        Self { _lock: lock }
    }
}

#[cfg(test)]
impl Drop for CableEndpointCascadeOverride {
    fn drop(&mut self) {
        MODEL_CABLE_ENDPOINT_CASCADE_OVERRIDE.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

/// 单测里摁住 [`model_design_reference_cascade`] 的进程内覆盖（0 = 按配置来）。
#[cfg(test)]
static MODEL_DESIGN_REFERENCE_CASCADE_OVERRIDE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
static MODEL_DESIGN_REFERENCE_CASCADE_OVERRIDE_LOCK: std::sync::Mutex<()> =
    std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) struct DesignReferenceCascadeOverride {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl DesignReferenceCascadeOverride {
    pub(crate) fn set(on: bool) -> Self {
        let lock = MODEL_DESIGN_REFERENCE_CASCADE_OVERRIDE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        MODEL_DESIGN_REFERENCE_CASCADE_OVERRIDE
            .store(if on { 1 } else { 2 }, std::sync::atomic::Ordering::SeqCst);
        Self { _lock: lock }
    }
}

#[cfg(test)]
impl Drop for DesignReferenceCascadeOverride {
    fn drop(&mut self) {
        MODEL_DESIGN_REFERENCE_CASCADE_OVERRIDE.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

/// 已退役的环境变量名（ADR-031）。曾经一次性覆盖收集口径，现在没有口径可覆盖。
pub const RETIRED_NET_WINDOW_ENV: &str = "AIOS_NET_WINDOW";

/// 退役开关探测（ADR-031）：`net_window_collection` 与 [`RETIRED_NET_WINDOW_ENV`]
/// 随「收集口径唯一」一并退役——增量窗口只走净窗口（会话索引双根差分），逐会话
/// 回放只剩 legacy 诊断入口。
///
/// **为什么不是一删了之**：`DbOptionExtFields` 没有 `deny_unknown_fields`，删掉
/// 字段后配置里残留的 `net_window_collection = false` 会被安静吃掉——那句话的
/// 字面意思（关掉净收集）与实际行为（跑的正是净收集）恰好相反，是教科书式的静默
/// 失效。所以它由独立的原始 TOML 探针读取，不与扩展字段反序列化共命运。
///
/// 返回 `Some(告警文本)` 时调用方**必须**把它打出来；`None` 表示配置干净。
pub fn retired_net_window_notice() -> Option<String> {
    retired_net_window_notice_for(
        std::env::var_os("DB_OPTION_FILE"),
        std::env::var_os(RETIRED_NET_WINDOW_ENV).as_deref(),
    )
}

fn retired_net_window_notice_for(
    configured_path: Option<OsString>,
    env_override: Option<&OsStr>,
) -> Option<String> {
    let (configured, probe_error) = match probe_retired_net_window_config(configured_path) {
        Ok(configured) => (configured, None),
        Err(error) => (None, Some(error)),
    };
    let mut found = Vec::new();
    if let Some(value) = configured {
        found.push(format!("DbOption 的 net_window_collection = {value}"));
    }
    if let Some(value) = env_override {
        found.push(format!("环境变量 {RETIRED_NET_WINDOW_ENV} = {value:?}"));
    }
    match (found.is_empty(), probe_error) {
        (true, None) => None,
        (false, None) => Some(format!(
            "⚠ 收集口径开关已退役（ADR-031），但仍被设置：{}。\
             增量窗口现在只有净窗口一种口径（会话索引双根差分），该设置不起任何作用；\
             逐会话回放只保留为 legacy 诊断入口。请从配置与环境中移除它。",
            found.join("；")
        )),
        (true, Some(error)) => Some(format!(
            "⚠ 退役收集口径开关探测失败（ADR-031）：{error}。\
             不能确认 DbOption 中是否残留 net_window_collection；请修复配置读取/语法错误。"
        )),
        (false, Some(error)) => Some(format!(
            "⚠ 收集口径开关已退役（ADR-031），但仍被设置：{}；同时配置探测失败：{error}。\
             增量窗口现在只有净窗口一种口径，该设置不起任何作用；请移除环境变量并修复配置。",
            found.join("；")
        )),
    }
}

/// 已退役的环境变量名（S6 定稿，2026-09-17）。曾经单独开关元数据门的第二档，现在没有档可开关。
pub const RETIRED_MODEL_SKIP_UNREAD_ATTRIBUTE_CHANGES_ENV: &str =
    "AIOS_MODEL_SKIP_UNREAD_ATTRIBUTE_CHANGES";

/// 退役开关探测（S6 定稿）：`model_skip_unread_attribute_changes` 与
/// [`RETIRED_MODEL_SKIP_UNREAD_ATTRIBUTE_CHANGES_ENV`] 随「两票就是谓词本身」一并退役——
/// 「字典 DCHC=0 ∧ 生成侧不读」不再是可选的第二档，而是
/// `model_impact::attribute_is_metadata_only` 的定义，跟着
/// [`model_skip_metadata_only_changes`] 一起开关。
///
/// **为什么不是一删了之**：与 [`retired_net_window_notice`] 同一条理由——配置里残留的
/// `model_skip_unread_attribute_changes = false` 会被安静吃掉，而它的字面意思（第二档关着、
/// 只放行老五个名字）与实际行为（两票常开、放行面宽得多）恰好相反。少算方向的静默失效，
/// 代价是一张停在旧形状上的网格。
///
/// 返回 `Some(告警文本)` 时调用方**必须**把它打出来；`None` 表示配置干净。
pub fn retired_unread_attribute_tier_notice() -> Option<String> {
    retired_unread_attribute_tier_notice_for(
        std::env::var_os("DB_OPTION_FILE"),
        std::env::var_os(RETIRED_MODEL_SKIP_UNREAD_ATTRIBUTE_CHANGES_ENV).as_deref(),
    )
}

fn retired_unread_attribute_tier_notice_for(
    configured_path: Option<OsString>,
    env_override: Option<&OsStr>,
) -> Option<String> {
    let (configured, probe_error) =
        match probe_retired_config_key(configured_path, "model_skip_unread_attribute_changes") {
            Ok(configured) => (configured, None),
            Err(error) => (None, Some(error)),
        };
    let mut found = Vec::new();
    if let Some(value) = configured {
        found.push(format!(
            "DbOption 的 model_skip_unread_attribute_changes = {value}"
        ));
    }
    if let Some(value) = env_override {
        found.push(format!(
            "环境变量 {RETIRED_MODEL_SKIP_UNREAD_ATTRIBUTE_CHANGES_ENV} = {value:?}"
        ));
    }
    match (found.is_empty(), probe_error) {
        (true, None) => None,
        (false, None) => Some(format!(
            "⚠ 元数据门第二档的开关已退役（S6 定稿 2026-09-17），但仍被设置：{}。\
             「字典 DCHC=0 ∧ 生成侧不读」现在就是两票谓词本身，跟着 \
             model_skip_metadata_only_changes 一起开关，该设置不起任何作用——\
             尤其设成 false 时它的字面意思与实际行为相反。请从配置与环境中移除它。",
            found.join("；")
        )),
        (true, Some(error)) => Some(format!(
            "⚠ 退役的第二档开关探测失败（S6 定稿）：{error}。\
             不能确认 DbOption 中是否残留 model_skip_unread_attribute_changes；\
             请修复配置读取/语法错误。"
        )),
        (false, Some(error)) => Some(format!(
            "⚠ 元数据门第二档的开关已退役（S6 定稿 2026-09-17），但仍被设置：{}；\
             同时配置探测失败：{error}。该设置不起任何作用；请移除环境变量并修复配置。",
            found.join("；")
        )),
    }
}

/// 已退役的环境变量名（ADR-085 D4，2026-09-29）：执行范围缓存的 TTL（秒，`0` = 每次都重查）。
pub const RETIRED_SCOPE_CACHE_SECS_ENV: &str = "AIOS_SCOPE_CACHE_SECS";

/// 退役开关探测（ADR-085 D4）：执行范围不再有独立缓存——取范围读进程内登记的 MDB 声明，声明随
/// SYST 批次落库刷新——这个 TTL 已无处可用。它只有环境变量一种写法，没有配置键。
///
/// 与 [`retired_net_window_notice`] 同一条理由：留着它的部署会以为范围还按这个节奏刷新
/// （尤其是设成 `0` 的，那本是「每次事件都重查」的排障开关）。
///
/// 返回 `Some(告警文本)` 时调用方**必须**把它打出来；`None` 表示环境干净。
pub fn retired_scope_cache_notice() -> Option<String> {
    retired_scope_cache_notice_for(std::env::var_os(RETIRED_SCOPE_CACHE_SECS_ENV).as_deref())
}

fn retired_scope_cache_notice_for(env_value: Option<&OsStr>) -> Option<String> {
    let value = env_value?;
    Some(format!(
        "⚠ 环境变量 {RETIRED_SCOPE_CACHE_SECS_ENV} = {value:?} 已退役、不再生效（ADR-085）：执行范围\
         不再有独立缓存，取范围读进程内登记的 MDB 声明，声明随 SYST 批次落库刷新。请从环境中移除它。"
    ))
}

/// 独立读取 DbOption 的原始 TOML，取一个退役键的字面值。这里故意不复用 [`load_ext_fields`]：
/// 任一扩展字段类型漂移都不应把退役键的告警一起吞掉。
fn probe_retired_net_window_config(configured: Option<OsString>) -> Result<Option<String>, String> {
    probe_retired_config_key(configured, "net_window_collection")
}

fn probe_retired_config_key(
    configured: Option<OsString>,
    key: &str,
) -> Result<Option<String>, String> {
    let candidates = config_path_candidates(configured);
    let path = candidates
        .iter()
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| {
            format!(
                "找不到配置文件（依次尝试：{}）",
                candidates
                    .iter()
                    .map(|candidate| candidate.display().to_string())
                    .collect::<Vec<_>>()
                    .join("，")
            )
        })?;
    let text = fs::read_to_string(path)
        .map_err(|error| format!("读取 {} 失败：{error}", path.display()))?;
    let document = toml::from_str::<toml::Value>(&text)
        .map_err(|error| format!("解析 {} 失败：{error}", path.display()))?;
    let table = document
        .as_table()
        .ok_or_else(|| format!("解析 {} 失败：TOML 顶层不是 table", path.display()))?;
    Ok(table.get(key).map(std::string::ToString::to_string))
}

fn config_path_candidates(configured: Option<OsString>) -> Vec<PathBuf> {
    let literal = PathBuf::from(ext_config_name(configured));
    let mut candidates = vec![literal.clone()];
    if literal.extension().is_none() {
        candidates.push(Path::new(&literal).with_extension("toml"));
    }
    candidates
}

/// 本进程实际在读的那份 `DbOption.toml` 的路径。
///
/// setup 面（`/api/v1/setup/*`，计划 2026-09-09-setup-wizard-web-frontend.md）要改的
/// 就是这一份——候选口径必须与 [`read_ext_fields`] 逐字相同（`DB_OPTION_FILE` 字面
/// 路径，无扩展名时补 `.toml`），否则「向导写的」和「服务读的」会是两个文件，改完
/// 重启什么都没变。取第一个**存在**的候选；都不存在给候选头一个（`DbOption` 相对
/// 运行目录），此时读端本来也会在 `aios_core::get_db_option()` 上失败，setup 写口
/// 留这个路径是为了能把文件建出来。
pub fn active_config_path() -> PathBuf {
    let candidates = config_path_candidates(std::env::var_os("DB_OPTION_FILE"));
    candidates
        .iter()
        .find(|candidate| candidate.exists())
        .cloned()
        .unwrap_or_else(|| {
            candidates
                .into_iter()
                .next()
                .unwrap_or_else(|| PathBuf::from("DbOption.toml"))
        })
}

// `watermark_realign` 档位（off/check/rebaseline，2026-08-12 引入）随 ADR-021
// 移除：回退的默认且唯一处置是「worker 冻结点复核后整库清空重建」，档位剩下的
// 「先别动我看看」由 startup_autorun / 队列暂停承担（清库只发生在 worker 出队
// 之后），同一件事不留两道闸门。环境变量 AIOS_WATERMARK_REALIGN 一并退役。

fn parse_bool_flag(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// 数据面事务切块上限的三个配置值（原样、未填默认）；合成与默认值在
/// `data_interface::tx_limits::DataTxLimits::from_config`。
pub fn data_tx_limits_config() -> (Option<u64>, Option<u64>, Option<u64>) {
    let ext = load_ext_fields();
    (
        ext.data_tx_max_bytes,
        ext.data_tx_max_write_rows,
        ext.data_tx_elements,
    )
}

#[cfg(test)]
mod tests;
