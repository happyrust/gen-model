use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::harness::{cases_dir, repo};

#[derive(Debug, Deserialize, Serialize)]
pub struct Case {
    pub name: String,
    #[serde(default)]
    pub registry: Vec<String>,
    pub dbnum: u32,
    /// 相对影子工程根的 DESI 文件路径。
    pub db_file: String,
    /// 终稿来源：zip 里的一个条目（issue 夹具）或 `aios-session-fixture-v1` 目录。
    #[serde(default)]
    pub source_zip: Option<SourceZip>,
    #[serde(default)]
    pub fixture_dir: Option<String>,
    #[serde(default)]
    pub source_file: Option<String>,
    /// 被回放的库不在缺省工程（AMS，MDB `/ALL`）里时写这一节：派生配置按它改工程名、工程号、MDB，
    #[serde(default)]
    pub project: Option<ProjectSpec>,
    pub start: u32,
    /// 多给服务进程的环境变量（如测试钩 `AIOS_TEST_DELAY_BEFORE_FROZEN_VERIFY`）。
    #[serde(default)]
    pub service_env: BTreeMap<String, String>,
    #[serde(default)]
    pub init: Option<Step>,
    pub steps: Vec<Step>,
    #[serde(default)]
    pub budget_gate: bool,
    /// `probe_execute` 里那条「`unselected` 必须非空」的断言：只有工程里存在**第二个 DESI** 时才该打开。
    /// 影子工程根目前只有被回放的那一个 DESI，非 DESI 一律不受勾选约束（`subset_selects`），
    /// 所以 db8000-two-delete 上 unselected 合法为空（2026-10-27 实测）。INC-H03 有了两库夹具再开。
    #[serde(default)]
    pub expect_unselected_non_empty: bool,
    /// 链跑完、还没杀进程时打一枪 `POST /update/execute`（只勾选本库）并核对 `/health`
    #[serde(default)]
    pub probe_execute: bool,
    /// INC-G01（RI-12）：链跑完之后，这些根名下的 `room_relate` 边集合必须与**同数据的整库全量重建**之后相等。
    /// 做法：先按根把库上的边读成集合，`POST /api/v1/dbnums/{dbnum}/model/rebuild`（ModelOnly、起点 0）等任务落终态，
    #[serde(default)]
    pub rebuild_edges_equal: Vec<String>,
    #[serde(default)]
    pub rebuild_records_equal: Vec<String>,
    #[serde(default = "default_reprime_tolerance")]
    pub rebuild_records_tolerance: f64,
    /// 这条用例的监听限定（`watch_dbnums`）。空 = 只监听 `dbnum`（其余链都是这样）。
    /// 排一条只盖落款的空任务，在域外只点名、不排工。
    #[serde(default)]
    pub watch_dbnums: Vec<u32>,
    /// 只给「回放链本身造不出来的前置状态」用：库级目录落款（`dbnum_watermark.model_catalogue_sessions`）
    /// 只有真跑过整库生成才会写，而回放链只动一个 DESI。INC-E02 / E03 靠它把某个库的落款
    #[serde(default)]
    pub seed: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogue_seed: Option<CatalogueSeed>,
    /// 或 `AIOS_REPLAY_CASE` 点名它时才跑（整档是一个 `#[test]`，一条 panic 会把后面全部用例一起带走）。
    #[serde(default)]
    pub known_red: bool,
    /// 伙伴库（见 [`Companion`]）：自动并进监听名单，init 时各自 replay-init 并等三水位。
    #[serde(default)]
    pub companions: Vec<Companion>,
    #[serde(default)]
    pub config_overrides: BTreeMap<String, Value>,
    #[serde(skip)]
    pub unknown_keys: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct CatalogueSeed {
    pub design: u32,
    pub dbnum: u32,
    pub file: String,
}

/// 用例所在的工程（缺省不写 = 仓根配置里的那一个，AMS）。
/// `name` 是工程目录名（`AvevaPlantSample`），`code` 是工程号（APS 是 2501），`mdb` 不带斜杠（`ALL`、`SDNF`）。
#[derive(Debug, Deserialize, Serialize)]
pub struct ProjectSpec {
    /// 工程目录名，也是派生配置里的 `project_name`（例：`AvevaPlantSample`）。
    pub name: String,
    /// 工程码（`project_code`，库的命名空间也用它；APS 是 2501）。
    pub code: u32,
    #[serde(default = "default_mdb")]
    pub mdb: String,
    #[serde(default)]
    pub catalogue_project_priority: Vec<String>,
}

fn default_mdb() -> String { "ALL".to_string() }

#[derive(Debug, Deserialize, Serialize)]
pub struct SourceZip {
    pub path: String,
    pub entry: String,
}

/// 或随链演进的非 DESI 伙伴库（如目录库 CATA `db5052`，`non_desi = true`）。
#[derive(Debug, Deserialize, Serialize)]
pub struct Companion {
    pub dbnum: u32,
    pub db_file: String,
    /// `aios-session-fixture-v1` 目录；伙伴库不接 `source_zip`。与 `source_file` 二选一。
    #[serde(default)]
    pub fixture_dir: Option<String>,
    #[serde(default)]
    pub source_file: Option<String>,
    pub start: u32,
    /// 非 DESI 库（如 CATA 目录库、DICT 字典库）：只在磁盘上按 `start` / `companion_to` 回放文件，
    /// 不加入 `watch_dbnums`，也不在 `init` 等待 DESI 三水位；后端通过目录对账（`catalogue_reconcile`）
    #[serde(default)]
    pub non_desi: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Race {
    pub next: u32,
    #[serde(default = "default_anchor_message")]
    pub message_contains: String,
}

fn default_anchor_message() -> String { "anchor 已改变".to_string() }

/// 三水位必须还在 `to`（不重新初始化），库上行供出来的 `/model/records` 与重启前逐字段相等（数字容差 `tolerance`）；
#[derive(Debug, Deserialize, Serialize)]
pub struct Restart {
    pub records_equal: Vec<String>,
    /// 只做冷读，保留重启后的原始行供后续整库对拍。
    #[serde(default)]
    pub cold_read_only: bool,
    #[serde(default = "default_restart_tolerance")]
    pub tolerance: f64,
    #[serde(default = "default_reprime_tolerance")]
    pub reprime_tolerance: f64,
}

fn default_restart_tolerance() -> f64 { 1e-3 }

fn default_reprime_tolerance() -> f64 { 0.5 }

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RebuildOrder {
    ModelFirst,
    DataFirst,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RebuildReview {
    Replaced,
    Rollback,
}

#[derive(Debug, Deserialize, Serialize, Default)]
pub struct Step {
    pub to: u32,
    #[serde(default)]
    pub race: Option<Race>,
    #[serde(default)]
    pub restart: Option<Restart>,
    /// 写在 `init` 里也行（按用例的 `start` 存）；根可以是伙伴库里的。
    #[serde(default)]
    pub stash_records: Vec<String>,
    #[serde(default)]
    pub records_equal_to_step: Option<u32>,
    /// 对指定根的基线记录先施加世界坐标平移，其他存下的根仍须逐行相等。
    #[serde(default)]
    pub records_translation: BTreeMap<String, [f64; 3]>,
    #[serde(default = "default_reprime_tolerance")]
    pub records_equal_tolerance: f64,
    /// 这一步的任务 `intent`（如 `reinitialize`）与 `reinit_trigger`（如 `rollback`）。
    #[serde(default)]
    pub expect_intent: Option<String>,
    #[serde(default)]
    pub expect_reinit_trigger: Option<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub half: Option<String>,
    #[serde(default)]
    pub rollback: bool,
    #[serde(default)]
    pub no_wait: bool,
    #[serde(default)]
    pub known_red: bool,
    /// INC-E03（GitHub #67）：等 `/health.catalogue_reconcile.behind_out_of_scope_libraries` 出现这些
    #[serde(default)]
    pub expect_catalogue_out_of_scope_behind: Vec<u32>,
    /// INC-E02：等 `/health.catalogue_reconcile.catalogue_cascade.stamp_only` 出现这些库号，然后核
    #[serde(default)]
    pub expect_catalogue_stamp_only: Vec<u32>,
    /// 配合 `expect_catalogue_stamp_only`：断言各目录库盖上的 `session` 严格大于预置旧会话号。
    #[serde(default)]
    pub expect_catalogue_stamp_gt: BTreeMap<u32, u64>,
    #[serde(default)]
    pub fail_roots: Vec<String>,
    #[serde(default)]
    pub clear_fail_injection: bool,
    /// 在故障注入重启的停机间隙设置模型水位，避免启动核对抢先消费缺口。
    #[serde(default)]
    pub seed_model_sesno_while_down: Option<u32>,
    /// 带指定的模型阶段许可重启，并核对服务实际采用的开关。配合 hold_primary 可不再保存。
    #[serde(default)]
    pub restart_model_stage: Option<bool>,
    /// 暂停派发，在同一队列中按指定次序合入整库重建和数据窗，再恢复派发。
    #[serde(default)]
    pub merge_rebuild: Option<RebuildOrder>,
    /// 持久收尾后、运行行释放前暂停派发，避免重试抢在下一步重启之前。
    #[serde(default)]
    pub pause_at_finish: bool,
    /// 已追平时，在派发暂停期间回退、恢复原文件再提交整库重算。
    #[serde(default)]
    pub rollback_before_rebuild: Option<u32>,
    #[serde(default)]
    pub expect_rebuild_roots: Option<u32>,
    #[serde(default)]
    pub expect_deferred_model: Option<u32>,
    #[serde(default)]
    pub interrupt_model_rebuild: bool,
    #[serde(default)]
    pub restart_queued_rebuild: bool,
    #[serde(default)]
    pub restart_with_model_disabled: bool,
    #[serde(default)]
    pub rebuild_review: Option<RebuildReview>,
    #[serde(default)]
    pub recover_room_reference: bool,
    /// 要求数据和文件到达目标会话，模型仍停在这个 sesno。
    #[serde(default)]
    pub expect_model_sesno_stay: Option<u32>,
    /// 直接读取水位行。initial 指本次服务初始化完成后、注入旧指纹之前的值。
    #[serde(default)]
    pub expect_model_generator: Option<String>,
    /// 等本次冷启动收尾，核对最后一次 ModelOnly 的实际起点和终态。0 为整库。
    #[serde(default)]
    pub expect_startup_model_base: Option<u32>,
    /// 与任务回执中的失败根逐一比较，包括重复次数。
    #[serde(default)]
    pub expect_failed_roots: Option<Vec<String>>,
    /// 服务要带 `AIOS_TEST_FAIL_DATA_ENDS="<dbnum>:<to>"`，并把对账 / 限频 / 轮询间隔调短，
    /// 否则「本轮不自动重跑」要等到下一轮对账。判：`/health` 的 `batch_failures[dbnum]` 已 `parked` 且
    /// `applied_sesno` 仍停在 `to` 之前。
    #[serde(default)]
    pub expect_batch_parked: bool,
    /// 这一步追平之后，该 dbnum 的连败账必须已经清掉（新会话把右端推过 park 点，INC-H02 的复活半边）。
    #[serde(default)]
    pub expect_batch_failure_cleared: bool,
    #[serde(default)]
    pub history_root: Option<String>,
    #[serde(default)]
    pub records_present: Vec<String>,
    #[serde(default)]
    pub records_absent: Vec<String>,
    #[serde(default)]
    pub unit_kinds: BTreeMap<String, String>,
    #[serde(default)]
    pub generate_prime: Vec<String>,
    #[serde(default)]
    pub generate_already_available: Vec<String>,
    #[serde(default)]
    pub geometry_moved: BTreeMap<String, u64>,
    /// 这些根的 `rooms_before == rooms_after`（房内小位移，INC-G02）。
    #[serde(default)]
    pub rooms_unchanged: Vec<String>,
    /// 根 refno → 期望的房间号集合（只比 `room_num`，不比面板和成员数）。
    #[serde(default)]
    pub rooms_changed: BTreeMap<String, RoomChange>,
    /// 根 refno → 库上 `room_relate` 边的期望（INC-G02 的 O2 半边）。边按**边目标**读
    /// （`type::thing('pe', …)<-room_relate`，与 `fn::room_relate_of` 同一写法；#66：按 `out =` 过滤够不着
    /// `unique_room_relate (in, out)` 前缀，整表扫）。跨房位移的「库上旧房边消失」只有这里看得见，
    /// 回执的 `rooms_after` 只是 O3 那一半。
    #[serde(default)]
    pub room_edges: BTreeMap<String, RoomEdgeExpect>,
    #[serde(default)]
    pub aabb_shift: BTreeMap<String, [f32; 3]>,
    #[serde(default)]
    pub generate_budget_ms: Option<u64>,
    #[serde(default)]
    pub log_must_not_contain: Vec<String>,
    #[serde(default)]
    pub task_state: Option<String>,
    #[serde(default)]
    pub unit_count: Option<usize>,
    /// 先把这些伙伴库推到给定会话（dbnum → to），再推主库。
    #[serde(default)]
    pub companion_to: BTreeMap<u32, u32>,
    /// 等这些库三水位都到给定会话（dbnum → sesno；主库或伙伴库），复用 `Service::wait_in_sync`。
    #[serde(default)]
    pub expect_in_sync: BTreeMap<u32, u32>,
    #[serde(default)]
    pub hold_primary: bool,
    /// 是中间某一步才有的，它的 `datacenter_version` 行得在删它的那一步之前补上。
    #[serde(default)]
    pub seed: Vec<String>,
    #[serde(default)]
    pub units_absent: Vec<String>,
    #[serde(default)]
    pub warnings_contain: Vec<String>,
    #[serde(default, alias = "warnings_not_contain")]
    pub warnings_absent: Vec<String>,
    #[serde(default)]
    pub expect_health: Vec<HealthExpect>,
    #[serde(default)]
    pub log_must_contain: Vec<String>,
    /// 后端停着的时候推文件：先停服务，推这一步的文件，再用同一套环境变量拉起来，然后照常等水位、跑断言。
    /// 「停机期间有人保存，启动之后自己补」就是这个形状；若同一步设了 `fail_roots` / `clear_fail_injection`，会在停机期间一并更新环境变量再推文件拉起。
    #[serde(default)]
    pub push_while_down: bool,
    #[serde(default)]
    pub kill_on_log: Option<String>,
    #[serde(default)]
    pub plan_totals: BTreeMap<String, u64>,
    #[serde(default)]
    pub geometry_counts: BTreeMap<String, GeometryCounts>,
    #[serde(default)]
    pub geometry_sample: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub companion_tasks: Vec<OtherDbTaskExpect>,
    /// 交付删除记录（`GET /datacenter/deletes`，本库、`sesno >= start`）的期望，逐条。
    #[serde(default)]
    pub datacenter_deletes: Vec<DeleteExpect>,
    #[serde(default)]
    pub rvm_compare: Option<RvmCompare>,
    /// 这一步落库之后的三张房间表（`room_relate` / `room_panel_relate` / `room_panel_anchor`），要与**另起一台空库、
    /// 这一时刻再初始化一遍，读出来对拍（`main.rs` 的 `assert_rooms_equal_fresh_init`）。每开一格多一次初始化
    /// （几分钟），挑关键的步开；`init` 上和不等主库水位的步上不能开（[`fresh_init_step_problems`]）。
    #[serde(default)]
    pub rooms_equal_fresh_init: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct HealthExpect {
    pub path: String,
    #[serde(default)]
    pub eq: Option<serde_json::Value>,
    #[serde(default)]
    pub ge: Option<f64>,
    #[serde(default)]
    pub absent: bool,
    #[serde(default)]
    pub present: bool,
}

/// 用在跨库交接上（gen-model #143：管道库里被支撑的管件换了规格 → 支撑库收到一条只带根名单的任务）。
#[derive(Debug, Deserialize, Serialize)]
pub struct OtherDbTaskExpect {
    /// 哪个库：要在监听范围里（`companions` 里的库，或写在 `watch_dbnums` 里的）。
    pub dbnum: u32,
    /// `true` = 对照：这一步之后这个库上**不该**多出任务。观察 `timeout_secs` 秒（缺省 15）。
    #[serde(default)]
    pub absent: bool,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub task_state: Option<String>,
    #[serde(default)]
    pub intent_contains: Option<String>,
    #[serde(default)]
    pub units_exactly: Option<Vec<String>>,
    #[serde(default)]
    pub unit_kinds: BTreeMap<String, String>,
    #[serde(default)]
    pub aabb_shift: BTreeMap<String, [f32; 3]>,
    #[serde(default)]
    pub aabb_min_shift: BTreeMap<String, [f32; 3]>,
    #[serde(default)]
    pub aabb_max_shift: BTreeMap<String, [f32; 3]>,
    #[serde(default)]
    pub aabb_tolerance: Option<f32>,
    #[serde(default)]
    pub geometry_counts: BTreeMap<String, GeometryCounts>,
    #[serde(default)]
    pub warnings_contain: Vec<String>,
    #[serde(default)]
    pub warnings_absent: Vec<String>,
    /// 这条任务落终态之后，早先在这个会话（`init` 是用例的 `start`，步是它的 `to`）用 `stash_records` 存下的根，
    #[serde(default)]
    pub records_equal_to_step: Option<u32>,
    #[serde(default)]
    pub records_equal_tolerance: Option<f64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RvmCompare {
    pub snapshot: String,
    #[serde(default)]
    pub rvm: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Default)]
pub struct GeometryCounts {
    #[serde(default)]
    pub moved: Option<u64>,
    #[serde(default)]
    pub added: Option<u64>,
    #[serde(default)]
    pub removed: Option<u64>,
    #[serde(default)]
    pub records_before: Option<u64>,
    #[serde(default)]
    pub records_after: Option<u64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DeleteExpect {
    pub refno: String,
    #[serde(default = "default_true")]
    pub present: bool,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub sesno: Option<u32>,
}

fn default_true() -> bool { true }

#[derive(Debug, Deserialize, Serialize)]
pub struct RoomChange {
    pub before: Vec<String>,
    pub after: Vec<String>,
}

/// 库上 `room_relate` 边的期望（INC-G02 的 O2 半边）。只比房间号：`present` 必须都在、`absent` 必须都不在；
/// 设 `exact: true` 时还要求实际房间集合恰好等于 `present`（多余残留房号也失败）。
#[derive(Debug, Deserialize, Serialize)]
pub struct RoomEdgeExpect {
    #[serde(default)]
    pub present: Vec<String>,
    #[serde(default)]
    pub absent: Vec<String>,
    #[serde(default)]
    pub exact: bool,
}

pub fn companion_of<'a>(case: &'a Case, dbnum: u32) -> &'a Companion {
    case.companions
        .iter()
        .find(|companion| companion.dbnum == dbnum)
        .unwrap_or_else(|| {
            panic!("用例 {} 的步里点了伙伴库 {dbnum}，但 companions 里没有它", case.name)
        })
}

pub fn companion_args(companion: &Companion) -> Vec<String> {
    if let Some(file) = &companion.source_file {
        return vec!["--source".into(), repo().join(file).to_string_lossy().into_owned(),];
    }
    let dir = companion.fixture_dir.as_ref().unwrap_or_else(|| {
        panic!("伙伴库 {} 没有终稿来源（fixture_dir / source_file 二选一）", companion.dbnum)
    });
    vec!["--fixture".into(), repo().join(dir).to_string_lossy().into_owned(),]
}

/// 监听名单：用例写了就用它，没写就是主库；DESI 伙伴库总在里面，`non_desi` 伙伴库（CATA/DICT 等）不入 DESI 监听名单。
pub fn watch_list(case: &Case) -> Vec<u32> {
    let mut watch = if case.watch_dbnums.is_empty() {
        vec![case.dbnum]
    } else {
        case.watch_dbnums.clone()
    };
    for companion in &case.companions {
        if !companion.non_desi && !watch.contains(&companion.dbnum) {
            watch.push(companion.dbnum);
        }
    }
    watch
}

/// `expect_in_sync` 只点主库或 DESI 伙伴库；`companion_tasks` 点监听范围内的 DESI 库
/// （`hold_primary` 步允许点主库，用于核对非 DESI 伙伴库前移触发的主库级联任务）。
pub fn check_companions(case: &Case) {
    let norm_path = |p: &str| p.trim().replace('\\', "/").to_ascii_lowercase();
    let mut declared = BTreeSet::new();
    let mut desi_companions = BTreeSet::new();
    let mut declared_files = BTreeSet::from([norm_path(&case.db_file)]);
    for companion in &case.companions {
        assert!(
            companion.dbnum != case.dbnum && declared.insert(companion.dbnum),
            "用例 {} 的伙伴库 {} 与主库或别的伙伴库重复",
            case.name,
            companion.dbnum
        );
        assert!(
            declared_files.insert(norm_path(&companion.db_file)),
            "用例 {} 的伙伴库文件 {:?} 与主库或别的伙伴库重复",
            case.name,
            companion.db_file
        );
        if !companion.non_desi {
            desi_companions.insert(companion.dbnum);
        }
    }
    for step in case.init.iter().chain(&case.steps) {
        for dbnum in step.companion_to.keys() {
            assert!(declared.contains(dbnum), "用例 {} 的 companion_to 点了未声明的伙伴库 {dbnum}", case.name);
        }
        for expect in &step.companion_tasks {
            let allowed_primary = step.hold_primary && expect.dbnum == case.dbnum;
            let allowed_other = expect.dbnum != case.dbnum
                && (desi_companions.contains(&expect.dbnum)
                    || case.watch_dbnums.contains(&expect.dbnum));
            assert!(
                allowed_primary || allowed_other,
                "用例 {} 的 companion_tasks 点了 {}：它得是监听范围里的 DESI 库（非 hold_primary 时不能点主库，也不能点 non_desi 伙伴库）",
                case.name,
                expect.dbnum
            );
        }
        for dbnum in step.expect_in_sync.keys() {
            assert!(
                *dbnum == case.dbnum || desi_companions.contains(dbnum),
                "用例 {} 的 expect_in_sync 点了既不是主库也不是 DESI 伙伴库的 {dbnum}",
                case.name
            );
        }
    }
}

/// `rooms_equal_fresh_init` 只能开在「推文件、等主库三水位到 `to`」的步上：对拍要把工作文件重置到这一步的时刻再
/// 初始化一遍，那个时刻得是一个完整的会话。`init` 本身就是初始化，没有可比的；半截、赛跑、主库不动、
pub fn fresh_init_step_problems(case: &Case) -> Vec<String> {
    let mut problems = Vec::new();
    if case
        .init
        .as_ref()
        .is_some_and(|init| init.rooms_equal_fresh_init)
    {
        problems.push("init 上写了 rooms_equal_fresh_init：init 本身就是初始化，这一格要写在步上".to_string());
    }
    for step in &case.steps {
        if !step.rooms_equal_fresh_init {
            continue;
        }
        let odd = [
            ("race", step.race.is_some()),
            ("half", step.half.is_some()),
            ("no_wait", step.no_wait),
            ("hold_primary", step.hold_primary),
            ("expect_model_sesno_stay", step.expect_model_sesno_stay.is_some()),
            ("expect_batch_parked", step.expect_batch_parked),
        ]
        .iter()
        .filter(|(_, set)| *set)
        .map(|(name, _)| *name)
        .collect::<Vec<_>>();
        if !odd.is_empty() {
            problems.push(format!(
                "步 → {} 既写了 rooms_equal_fresh_init 又写了 {}：这样的步库停在哪一时刻不由 to 决定，没法和全新初始化对拍",
                step.to,
                odd.join("、")
            ));
        }
    }
    problems
}

const KEY_ALIASES: &[(&str, &str)] = &[("warnings_not_contain", "warnings_absent")];

pub fn unknown_keys(original: &Value, known: &Value, path: &str, out: &mut Vec<String>) {
    match (original, known) {
        (Value::Object(have), Value::Object(want)) => {
            for (key, value) in have {
                if key.starts_with('_') {
                    continue;
                }
                let here = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                let real = KEY_ALIASES
                    .iter()
                    .find(|(alias, _)| alias == key)
                    .map_or(key.as_str(), |(_, real)| *real);
                match want.get(real) {
                    Some(inner) => unknown_keys(value, inner, &here, out),
                    None => out.push(here),
                }
            }
        }
        (Value::Array(have), Value::Array(want)) => {
            for (index, (item, inner)) in have.iter().zip(want).enumerate() {
                unknown_keys(item, inner, &format!("{path}[{index}]"), out);
            }
        }
        _ => {}
    }
}

pub fn load_cases() -> Vec<Case> {
    let dir = cases_dir();
    let mut cases = Vec::new();
    let mut entries: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    entries.sort();
    for path in entries {
        let text = fs::read_to_string(&path).expect("read case");
        let mut case: Case = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("用例 {} 解不开：{e}", path.display()));
        check_companions(&case);
        let misplaced = fresh_init_step_problems(&case);
        assert!(
            misplaced.is_empty(),
            "用例 {} 的 rooms_equal_fresh_init 写错了地方：\n{}",
            case.name,
            misplaced.join("\n")
        );
        let original: Value = serde_json::from_str(&text).expect("刚解过一遍");
        let known = serde_json::to_value(&case).expect("用例结构能序列化");
        unknown_keys(&original, &known, "", &mut case.unknown_keys);
        case.unknown_keys.sort();
        if case.known_red && !known_red_allowed(&case.name) {
            eprintln!(
                "== 跳过用例 {}：规格已钉、产品未修（`known_red`）。要看真红：set AIOS_REPLAY_INCLUDE_KNOWN_RED=1，\
                 或 set AIOS_REPLAY_CASE={}",
                case.name, case.name
            );
            continue;
        }
        cases.push(case);
    }
    cases
}

/// 或者 `AIOS_REPLAY_CASE` 正好点名它。
pub fn known_red_allowed(name: &str) -> bool {
    let include = std::env::var("AIOS_REPLAY_INCLUDE_KNOWN_RED").unwrap_or_default();
    if !matches!(include.trim(), "" | "0" | "false") {
        return true;
    }
    std::env::var("AIOS_REPLAY_CASE")
        .map(|case| case == name)
        .unwrap_or(false)
}
