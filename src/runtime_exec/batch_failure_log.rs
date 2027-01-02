//! 失败数据批次的落盘记录（每日 JSONL）。
//! 控制台上的「[增量] 失败原因」那一行解决的是「人正站在机器前」的情形。真实现场
//! - cmd.exe 的回滚缓冲有限，一轮冷启动的阶段日志就能把几小时前那句冲掉；
//! - 任务注册表是**进程内**的（`MAX_TASKS`，重启即清空），所以 `/api/v1/tasks`
//! - `enable_log` 默认关，且它接的是 `log::` 宏，`println!` 一个字都进不去。
//! 2026-08-27 的 SYST 8191 三个洞全踩了：屏幕上只剩一张照片，回执取不到，磁盘上
//! | `/health` 的 `batch_failures` | 连败次数与最近一句（只跑模型的任务有没生成成的根时是根摘要，其余是 `warnings.last()`） | 进程内 |
//! | `logs/queue-stalls-*.jsonl` | 队列**姿态**（谁在等、被哪道门挡着） | 落盘 |
//! 三者互不替代：停滞记录说得出 30999 被 meta 焊住，但说不出 8191 为什么失败。

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, Local};
use serde_json::{Value, json};

use crate::store_ops::task_registry::TaskStep;

/// 原因取自单元清单时 `reason_from` 的写法。模型根失败与库文件字节无关：`to_record` 见到它就不抓
/// 256 字节现场（详情见 `runtime_exec::batch_worker::failure_reason`）。
pub(crate) const REASON_FROM_UNITS: &str = "result.units（没生成成的根）";

/// 落盘目录。与停滞看门狗同一个，相对进程工作目录——现场拷走 `logs/` 就是全部证据。
const DIRECTORY: &str = "logs";
const FILE_PREFIX: &str = "batch-failures-";
const FILE_SUFFIX: &str = ".jsonl";

/// 回读时最多翻几天的文件。失败是低频事件，一周足够覆盖「周五出事周一来看」。
const MAX_FILES_SCANNED: usize = 7;

/// 记录编号的前缀：`bf-` 是批次失败（`batch_failure`），`bp-` 是 park（`batch_park`）。
const FAILURE_ID_PREFIX: &str = "bf-";
const PARK_ID_PREFIX: &str = "bp-";

/// 能按编号打开的两种记录。副作用死信也有 `id` 一格，但那是队列行号，不是这里的编号。
const ID_KINDS: [&str; 2] = ["batch_failure", "batch_park"];

static RECORD_SEQ: AtomicU64 = AtomicU64::new(1);

/// 记录编号：`<前缀><落盘时刻 %Y%m%dT%H%M%S%.3f>-<dbnum>-<进程内序号>`，例如 `bf-20261203T130914.123-5100-1`。
/// 序号让同一毫秒、同一个库的两条也不撞号。时刻与同一条记录的 `at`、所在文件的日期是同一个 `now`，
fn record_id(prefix: &str, now: DateTime<Local>, dbnum: u32) -> String {
    let seq = RECORD_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}{}-{dbnum}-{seq}", now.format("%Y%m%dT%H%M%S%.3f"))
}

/// 编号的写法：1..=64 个 `[A-Za-z0-9._-]`，与部署代理校验 `failure_id` 的规则是同一条。
pub fn is_valid_failure_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// 一次失败批次的全部可记事实。
pub struct BatchFailure<'a> {
    pub task_id: &'a str,
    pub project: &'a str,
    pub dbnum: u32,
    pub db_type: &'a str,
    pub phase: &'a str,
    pub epoch_id: u64,
    /// 任务终态标签（`failed` / `partial`）。
    pub state: &'a str,
    pub window: (i32, i32),
    /// 窗口右端那次保存在 E3D 里的时刻。回答「这批对应我哪次 SAVEWORK」。
    pub save_time: Option<&'a str>,
    pub file_path: Option<&'a str>,
    /// 死在哪一步（`TaskEntry::current_stage`）。收集口有十几个各自具名的硬失败
    pub died_at: Option<&'a str>,
    pub reason: &'a str,
    pub reason_from: &'a str,
    /// **不截断**。控制台那份只留前三条是怕冲掉阶段行，文件没有这个约束，而
    /// 净窗口的口径标注恰恰常常是判断收集口径的唯一依据。
    pub warnings: &'a [String],
    /// 同右端连败第几次；数据窗口收口了（失败只在模型侧）时为 `None`。
    pub streak: Option<u32>,
    /// 这次失败让这个库停了自动重跑时，是哪一种原因（`batch_worker::ParkCause::as_str`：`data_batch` /
    /// `model_only` / `whole_library_retry_limit`）；没停为 `None`。
    pub park_cause: Option<&'a str>,
    /// 整库模型重排（起点 0 的 `ModelOnly`）败在还会重试的根上时：这是同右端连续第几次、上限多少（`0` = 不限）。
    /// 到了上限这一次就停（`park_cause = whole_library_retry_limit`）。别的失败为 `None`。
    pub whole_library_run: Option<(u32, usize)>,
    pub elapsed_ms: u128,
    /// 落记录这一刻，该 dbnum 名下还挂着的暂存窗口（与 `/health` 的 `staging_windows` 同形）。
    /// 暂存窗口退役（ADR-056 P1）以后没有窗口可挂，写记录的地方恒给空数组。字段留着，
    pub staging: &'a [Value],
    /// 分步账（ISSUE-025 §一）：任务经过的每个阶段各一行 `{name, at, ms, ok}`，
    pub steps: &'a [TaskStep],
    /// 被环形上限（32 步）挤掉的更早步数；0 = 账是全的。挤掉了多少必须随记录
    pub steps_dropped: u64,
}

/// 「这个库从此不再自动重跑」——park 生效的那一刻。
/// （去重靠 `batch_worker` 那边的 `first_notice`）。
pub struct BatchPark<'a> {
    pub dbnum: u32,
    pub db_type: &'a str,
    pub project: &'a str,
    pub phase: &'a str,
    pub streak: u32,
    pub max_attempts: u32,
    /// 为什么停的。解除路径按它给：数据批次失败与模型侧停下来（判死停、整库重排到上限）人工那一条不同。
    pub cause: crate::runtime_exec::increment_host::ParkCause,
    /// 连败期间观察到的窗口右端。它不前进，就说明没人往这个库里存新会话。
    pub end_sesno: i32,
    pub file_path: Option<&'a str>,
    /// 账本里记的最近一句失败原因（`batch_worker::ledger_failure_sentence`：只跑模型的任务有没生成成的根时
    /// 是它们的摘要，其余是 `warnings.last()`；权威那句在同 dbnum 的 `batch_failure` 记录里）。
    pub last_reason: &'a str,
    pub first_at: &'a str,
    pub last_at: &'a str,
}

/// 落一条 park 记录。
pub fn record_park(park: &BatchPark<'_>) {
    let now = Local::now();
    let path = daily_path(Path::new(DIRECTORY), now);
    let line = to_park_record(park, now);
    match append_json_line(&path, &line) {
        Ok(()) => println!(
            "[增量] dbnum={} 已 park（连败 {}/{}，右端 {} 未前进）：重扫从此不再自动重跑它，\
             已落盘 {}",
            park.dbnum,
            park.streak,
            park.max_attempts,
            park.end_sesno,
            path.display()
        ),
        Err(error) => eprintln!(
            "[增量] dbnum={} park 记录落盘失败 {}: {error}",
            park.dbnum,
            path.display()
        ),
    }
}

fn to_park_record(park: &BatchPark<'_>, now: DateTime<Local>) -> Value {
    json!({
        "event": "batch_park",
        "at": now.to_rfc3339(),
        "id": record_id(PARK_ID_PREFIX, now, park.dbnum),
        "dbnum": park.dbnum,
        "db_type": park.db_type,
        "project": park.project,
        "phase": park.phase,
        "streak": park.streak,
        "max_attempts": park.max_attempts,
        "cause": park.cause.as_str(),
        "end_sesno": park.end_sesno,
        "file_path": park.file_path,
        "last_reason": park.last_reason,
        "first_at": park.first_at,
        "last_at": park.last_at,
        // 解除路径写进记录本身，而不是只留在文档里：读这个文件的人多半是被叫来
        // 确定性失败解开之后照样会再走一遍这五次。哪三条按 `cause` 给：人工那一条都是 `update/execute`
        "auto_retry": false,
        "unblock": park.cause.unblock(),
        "unblock_note": "三条路清的是重试账不是病因；先修 batch_failure 记录里那句 reason，否则解开后仍会再 park 一次。",
    })
}

/// 一条进了死信的副作用任务（今天只有 `spatial_reconcile` 走这里）。
pub struct SideEffectDeadLetter<'a> {
    /// `incr_side_effect_pending` 里那一行的 id（`spatial_reconcile_<dbnum>_<end_sesno>`）。
    pub id: &'a str,
    pub kind: &'a str,
    pub dbnum: u32,
    pub db_type: &'a str,
    pub end_sesno: i32,
    /// 行上记着的冻结源（文件身份 + 会话）；`None` = 老格式 / 非文件轮次意图。
    pub commit_token: Option<&'a str>,
    pub refresh_refnos: usize,
    pub remove_refnos: usize,
    pub room_clear_refnos: usize,
    /// 这次是第几次撞墙（不重试的话恒为 1；老行被人工复活再死一次会累加）。
    pub attempts: u32,
    pub reason: &'a str,
}

/// 落一条副作用死信记录（`event = side_effect_dead_letter`）。
/// 与 [`record`] 同一目录、同一族文件，`/api/v1/error-log` 与网页「错误日志」卡不加
pub fn record_side_effect_dead_letter(dead: &SideEffectDeadLetter<'_>) {
    let now = Local::now();
    let path = daily_path(Path::new(DIRECTORY), now);
    let line = to_dead_letter_record(dead, now);
    match append_json_line(&path, &line) {
        Ok(()) => println!(
            "[副作用] {} dbnum={} end_sesno={} 收敛失败已进死信（不重试），原因已落盘 {}\
             （重启不丢；网页「错误日志」卡读 /api/v1/error-log）",
            dead.kind,
            dead.dbnum,
            dead.end_sesno,
            path.display()
        ),
        Err(error) => eprintln!(
            "[副作用] {} dbnum={} end_sesno={} 死信原因落盘失败 {}: {error}——本次原因只剩控制台这一份: {}",
            dead.kind,
            dead.dbnum,
            dead.end_sesno,
            path.display(),
            dead.reason
        ),
    }
}

/// Durable publication failures have no timer-driven retry path.
pub fn record_model_publish_error(job_id: &str, dbnum: u32, reason: &str) {
    let now = Local::now();
    let path = daily_path(Path::new(DIRECTORY), now);
    let superseded = reason.contains("model_publish_superseded");
    let restart_required =
        job_id == "journal" || reason.starts_with("journal ack:") || reason.starts_with("payload:");
    let is_job = job_id.len() == 64 && job_id.bytes().all(|b| b.is_ascii_hexdigit());
    let replay = (is_job && !superseded && !restart_required)
        .then(|| format!("POST /api/v1/model-publish/jobs/{job_id}/replay"));
    let resume = (!is_job && !restart_required).then_some("POST /api/v1/model-publish/resume");
    let line = json!({"event":"model_publish_failure", "at":now.to_rfc3339(),
        "job_id":job_id,"dbnum":dbnum,"reason":reason,"auto_retry":false,
        "replay":replay,"resume":resume,"restart_required":restart_required,"superseded":superseded});
    if let Err(error) = append_json_line(&path, &line) {
        log::error!("model publish error log failed: {error}; {job_id}: {reason}");
    }
}

fn to_dead_letter_record(dead: &SideEffectDeadLetter<'_>, now: DateTime<Local>) -> Value {
    json!({
        "event": "side_effect_dead_letter",
        "at": now.to_rfc3339(),
        "id": dead.id,
        "kind": dead.kind,
        "dbnum": dead.dbnum,
        "db_type": dead.db_type,
        "end_sesno": dead.end_sesno,
        "commit_token": dead.commit_token,
        "refresh_refnos": dead.refresh_refnos,
        "remove_refnos": dead.remove_refnos,
        "room_clear_refnos": dead.room_clear_refnos,
        "attempts": dead.attempts,
        "reason": dead.reason,
        "auto_retry": false,
        // 解除路径写进记录本身：读这个文件的人手上只有这一个文件。
        "unblock": [
            format!("修好 reason 之后把该行放回队列：UPDATE {} SET status = 'pending', last_error = NONE;", dead.id),
            "或删除该行放弃这次空间发布（树将停在上一次成功发布的状态）",
        ],
        "unblock_note": "空间收敛不自动重试：不修 reason 直接放回队列只会再死一次、再落一条。",
    })
}

/// 这条失败记录的停跑上限：与 `batch_worker::note_batch_failure` 记账时用的是同一条规矩——数据批次失败按相取
fn park_after_of(phase: &str, park_cause: Option<&str>) -> u32 {
    use crate::runtime_exec::increment_host::{
        DATA_BATCH_PARK_AFTER, DataPhase, ParkCause, data_batch_park_after,
    };
    let data_batch = park_cause.is_none_or(|cause| cause == ParkCause::DataBatch.as_str());
    if data_batch && phase == DataPhase::Meta.as_str() {
        data_batch_park_after(DataPhase::Meta)
    } else {
        DATA_BATCH_PARK_AFTER
    }
}

/// 落一条失败记录，并在控制台指出它落在哪儿。
pub fn record(failure: &BatchFailure<'_>) {
    let now = Local::now();
    let path = daily_path(Path::new(DIRECTORY), now);
    let line = to_record(failure, now);
    match append_json_line(&path, &line) {
        Ok(()) => println!(
            "[增量] 失败原因 已落盘 {}（重启不丢；网页「错误日志」卡读 /api/v1/error-log）",
            path.display()
        ),
        Err(error) => eprintln!(
            "[增量] 失败原因 落盘失败 {}: {error}——本次原因只剩控制台这一份",
            path.display()
        ),
    }
}

fn to_record(failure: &BatchFailure<'_>, now: DateTime<Local>) -> Value {
    // 翻文件的人要一眼看出「这一次已经停了」「还会自动重试几次」还是「没有连败账」。设计库的数据批次不自动重试
    // （上限 1）；必备数据库（Meta 相）的数据批次上限 3（ADR-110）。模型侧停下来的两种原因记到这里时就是停。
    let max_attempts = park_after_of(failure.phase, failure.park_cause);
    let parked = failure.streak.is_some_and(|streak| streak >= max_attempts);
    // 根没生成成不是库文件坏了：抓 256 字节下来只会把人引到一张健康的描述页上（2026-12-11 现场：
    // "首次按需初始化完成…（失败 2）" 里没有页坐标，自动定位落到 extent 1 的 page 0）。判断依据是
    // 原因来源而不是「原话里没有页坐标」——没有页号的真实解析错误照旧要留现场。
    let suspect_is_the_file =
        failure.reason_from != REASON_FROM_UNITS;
    let hex_context = failure
        .file_path
        .filter(|_| suspect_is_the_file)
        .and_then(|fp| {
            aios_db_hex::capture_failure_hex_context(fp, failure.dbnum, failure.reason)
        });
    json!({
        "event": "batch_failure",
        "at": now.to_rfc3339(),
        "id": record_id(FAILURE_ID_PREFIX, now, failure.dbnum),
        "task_id": failure.task_id,
        "project": failure.project,
        "dbnum": failure.dbnum,
        "db_type": failure.db_type,
        "phase": failure.phase,
        "epoch_id": failure.epoch_id,
        "state": failure.state,
        "start_sesno": failure.window.0,
        "end_sesno": failure.window.1,
        "save_time": failure.save_time,
        "file_path": failure.file_path,
        "died_at": failure.died_at,
        "reason": failure.reason,
        "reason_from": failure.reason_from,
        "warnings": failure.warnings,
        "streak": failure.streak,
        "max_attempts": max_attempts,
        "parked": parked,
        "park_cause": failure.park_cause,
        "auto_retry_left": failure
            .streak
            .map(|streak| max_attempts.saturating_sub(streak)),
        // 整库模型重排的次数账：第几次 / 上限（0 = 不限）。不是这种失败时两格都是 null。
        "whole_library_failed_runs": failure.whole_library_run.map(|(runs, _)| runs),
        "whole_library_retry_limit": failure.whole_library_run.map(|(_, limit)| limit),
        "elapsed_ms": failure.elapsed_ms,
        "staging": failure.staging,
        "steps": failure.steps,
        "steps_dropped": failure.steps_dropped,
        "hex_context": hex_context,
    })
}

fn daily_path(directory: &Path, now: DateTime<Local>) -> PathBuf {
    directory.join(format!("{FILE_PREFIX}{}{FILE_SUFFIX}", now.format("%Y-%m-%d")))
}

/// 失败与 park 两条常在同一时刻从两个线程追加进同一个文件。`writeln!` 会把一条记录拆成许多次小写，
fn append_json_line(path: &Path, record: &Value) -> std::io::Result<()> {
    static ONE_WRITER: Mutex<()> = Mutex::new(());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut line = record.to_string();
    line.push('\n');
    let _one_writer = ONE_WRITER.lock().unwrap_or_else(PoisonError::into_inner);
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())?;
    file.flush()
}

/// 落盘错误事件的全部来源。
/// 30999 停滞就是同一件事的两端。
const SOURCES: [&str; 2] = [FILE_PREFIX, crate::runtime_exec::increment_host::STALL_FILE_PREFIX,];

/// 落盘错误事件的读取口：两个文件族并成一条时间线，最新在前。
/// 与 park」是一个天然的组合（`/api/v1/batch-failures` 要的正是这两种）——只给单值
/// `dbnum` 为 `None` 时不筛。
/// `project`：这本账落在**进程工作目录**下，跨配置改动活着——同一个目录先后跑过
/// 两个 `project_name` 时，`dbnum=8191` 会把上一份配置留下的记录一并端出来（库号
/// 空间只在项目内唯一，ISSUE-025 §五 5a）。`Some(名字)` 只留该项目；`None` 不筛。
/// **没有 `project` 字段的行不筛掉**：`queue_stall` 记录与老版本记录本来就不带这一
pub fn recent(kinds: &[&str], project: Option<&str>, dbnum: Option<u32>, limit: usize) -> Value {
    read_recent(Path::new(DIRECTORY), kinds, project, dbnum, limit)
}

fn read_recent(directory: &Path, kinds: &[&str], project: Option<&str>, dbnum: Option<u32>, limit: usize) -> Value {
    let sources = SOURCES
        .iter()
        .map(|prefix| {
            directory
                .join(format!("{prefix}*{FILE_SUFFIX}"))
                .display()
                .to_string()
        })
        .collect::<Vec<_>>();
    let mut files = match daily_files(directory) {
        Ok(files) => files,
        Err(error) => {
            return json!({
                "records": [],
                "sources": sources,
                // 「读不到」与「没有出过错」必须分得清：后者是好消息，前者是这一页
                "error": format!("{error}"),
            });
        }
    };
    // 文件名带日期，字典序即时间序。每族只翻最近几天，坏库连着几周的记录不该让
    files.sort();
    files.reverse();
    let mut per_family = [0usize; SOURCES.len()];
    files.retain(|path| {
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        SOURCES.iter().position(|prefix| name.starts_with(prefix)).is_some_and(|family| {
            per_family[family] += 1;
            per_family[family] <= MAX_FILES_SCANNED
        })
    });

    let mut records: Vec<Value> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    for path in files {
        match read_one(&path, kinds, project, dbnum) {
            Ok(mut day) => records.append(&mut day),
            Err(error) => errors.push(format!("{}: {error}", path.display())),
        }
    }
    // 两个文件族各自有序，合起来不是——必须真排一次，否则「队列停滞」会整段压在
    records.sort_by(|left, right| at_of(right).cmp(at_of(left)));
    if limit > 0 {
        records.truncate(limit);
    }

    // 用了哪个筛子必须随回执一起回去（`null` = 没筛）：「这个库没失败过」与
    let mut payload = json!({ "records": records, "sources": sources, "project_filter": project });
    if !errors.is_empty()
        && let Some(object) = payload.as_object_mut()
    {
        object.insert("error".into(), json!(errors.join("; ")));
    }
    payload
}

/// 排序键。RFC3339 在同一时区下字典序即时间序，而这些记录全由本进程用
fn at_of(record: &Value) -> &str { record.get("at").and_then(Value::as_str).unwrap_or("") }

fn daily_files(directory: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.ends_with(FILE_SUFFIX) && SOURCES.iter().any(|prefix| name.starts_with(prefix)) {
            files.push(path);
        }
    }
    Ok(files)
}

/// 读一个文件里符合筛选的记录。
fn read_one(path: &Path, kinds: &[&str], project: Option<&str>, dbnum: Option<u32>) -> std::io::Result<Vec<Value>> {
    let file = fs::File::open(path)?;
    let mut records = Vec::new();
    for line in BufReader::new(file).lines() {
        let line = line?;
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        let kind_matches = kinds.is_empty()
            || value
                .get("event")
                .and_then(Value::as_str)
                .is_some_and(|event| kinds.contains(&event));
        // 只筛「带 project 且对不上」的行：没有这一格的（queue_stall、老版本记录）
        // 归不了属，留下让人看见，比替它猜一个项目再滤掉诚实。
        let project_matches = project.is_none_or(|wanted| {
            value
                .get("project")
                .and_then(Value::as_str)
                .is_none_or(|recorded| recorded == wanted)
        });
        let dbnum_matches = dbnum.is_none_or(|wanted| {
            value.get("dbnum").and_then(Value::as_u64) == Some(u64::from(wanted))
        });
        if kind_matches && project_matches && dbnum_matches {
            records.push(value);
        }
    }
    Ok(records)
}

/// 按编号找一条批次失败或 park 记录（`/api/v1/db-hex?failure_id=` 用）。
/// 只翻本族最近 [`MAX_FILES_SCANNED`] 个日文件，同 [`recent`] 的口径。先开编号里那一天的文件，没有再把其余几天
pub fn find_by_id(id: &str, project: Option<&str>) -> Option<Value> {
    find_by_id_in(Path::new(DIRECTORY), id, project)
}

fn find_by_id_in(directory: &Path, id: &str, project: Option<&str>) -> Option<Value> {
    if !is_valid_failure_id(id) {
        return None;
    }
    let file_name = |path: &PathBuf| path.file_name().and_then(|name| name.to_str()).map(str::to_string);
    let mut files = daily_files(directory).ok()?;
    files.retain(|path| file_name(path).is_some_and(|name| name.starts_with(FILE_PREFIX)));
    files.sort();
    files.reverse();
    files.truncate(MAX_FILES_SCANNED);
    if let Some(day) = id_day(id) {
        let wanted = format!("{FILE_PREFIX}{day}{FILE_SUFFIX}");
        if let Some(at) = files.iter().position(|path| file_name(path).as_deref() == Some(wanted.as_str())) {
            let that_day = files.remove(at);
            files.insert(0, that_day);
        }
    }
    files.iter().find_map(|path| {
        read_one(path, &ID_KINDS, project, None)
            .ok()?
            .into_iter()
            .find(|record| record.get("id").and_then(Value::as_str) == Some(id))
    })
}

/// 编号里的日子（`YYYY-MM-DD`）；不是本模块写法的编号为 `None`。
fn id_day(id: &str) -> Option<String> {
    let rest = id
        .strip_prefix(FAILURE_ID_PREFIX)
        .or_else(|| id.strip_prefix(PARK_ID_PREFIX))?;
    let digits = rest
        .get(..8)
        .filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))?;
    Some(format!("{}-{}-{}", &digits[..4], &digits[4..6], &digits[6..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aios-batch-failure-{name}-{}-{}",
            std::process::id(),
            Local::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn failure<'a>(task_id: &'a str, dbnum: u32, reason: &'a str) -> BatchFailure<'a> {
        BatchFailure {
            task_id,
            project: "JEU",
            dbnum,
            db_type: "SYST",
            phase: "meta",
            epoch_id: 1,
            state: "failed",
            window: (36, 37),
            save_time: Some("2026-08-25T04:08:03+00:00"),
            file_path: Some(r"D:\release\9001\project\JEU\JEU000\jeusys"),
            died_at: Some("collect_window"),
            reason,
            reason_from: "result.batch.message",
            warnings: &[],
            streak: Some(1),
            park_cause: Some("data_batch"),
            whole_library_run: None,
            elapsed_ms: 3449,
            staging: &[],
            steps: &[],
            steps_dropped: 0,
        }
    }

    #[test]
    fn one_record_answers_which_window_died_where_and_why() {
        let record = to_record(&failure("db-20260827-114844-000000", 8191, "读取增量数据失败: boom"), Local::now());
        assert_eq!(record["dbnum"], 8191);
        assert_eq!(record["start_sesno"], 36);
        assert_eq!(record["end_sesno"], 37);
        assert_eq!(record["died_at"], "collect_window");
        assert_eq!(record["reason"], "读取增量数据失败: boom");
        assert_eq!(record["reason_from"], "result.batch.message");
        assert_eq!(record["phase"], "meta");
        // 保存时刻回答「这批对应我哪一次 SAVEWORK」——它与挂钟 `at` 差了两天时，
        assert_eq!(record["save_time"], "2026-08-25T04:08:03+00:00");
    }

    /// 设计库的数据批次不自动重试：有连败次数就是已停。必备数据库（Meta 相，ADR-110）前两次失败还会自动重试，
    #[test]
    fn a_record_says_whether_the_engine_will_still_retry_on_its_own() {
        let cap = crate::runtime_exec::increment_host::DATA_BATCH_PARK_AFTER;
        let mut once = failure("t", 7997, "boom");
        once.db_type = "DESI";
        once.phase = "design";
        once.streak = Some(cap);
        let record = to_record(&once, Local::now());
        assert_eq!(record["parked"], true, "设计库第一次失败就要自己说停了");
        assert_eq!(record["max_attempts"], cap);
        assert_eq!(record["auto_retry_left"], 0);
        let mut meta = failure("t", 8191, "boom");
        meta.streak = Some(1);
        let record = to_record(&meta, Local::now());
        assert_eq!(record["parked"], false, "第 1 次失败：还会自动重试");
        assert_eq!(record["max_attempts"], 3);
        assert_eq!(record["auto_retry_left"], 2);
        meta.streak = Some(3);
        let record = to_record(&meta, Local::now());
        assert_eq!(record["parked"], true, "第 3 次失败：停");
        assert_eq!(record["auto_retry_left"], 0);
        meta.streak = Some(1);
        meta.park_cause = Some(crate::runtime_exec::increment_host::ParkCause::ModelOnly.as_str());
        let record = to_record(&meta, Local::now());
        assert_eq!(record["parked"], true);
        assert_eq!(record["max_attempts"], cap);
        let mut model_side = failure("t", 8191, "boom");
        model_side.streak = None;
        let record = to_record(&model_side, Local::now());
        assert_eq!(record["parked"], false);
        assert!(record["auto_retry_left"].is_null(), "没有账就不该编一个数出来");
    }

    #[test]
    fn the_park_record_is_its_own_event_and_carries_the_way_out() {
        let record = to_park_record(
            &BatchPark {
                dbnum: 8191,
                db_type: "SYST",
                project: "JEU",
                phase: "meta",
                streak: 5,
                max_attempts: 5,
                cause: crate::runtime_exec::increment_host::ParkCause::DataBatch,
                end_sesno: 37,
                file_path: Some(r"D:\release\9001\project\JEU\JEU000\jeusys"),
                last_reason: "读取增量数据失败: boom",
                first_at: "2026-08-27T11:48:47+08:00",
                last_at: "2026-08-27T12:08:47+08:00",
            },
            Local::now(),
        );
        assert_eq!(record["event"], "batch_park");
        assert_eq!(record["dbnum"], 8191);
        assert_eq!(record["streak"], 5);
        assert_eq!(record["end_sesno"], 37, "右端不前进正是 park 成立的前提");
        assert_eq!(record["auto_retry"], false);
        assert_eq!(record["cause"], "data_batch");
        assert_eq!(record["unblock"].as_array().map(Vec::len), Some(3));
        assert!(record["unblock"].to_string().contains("POST /api/v1/update/execute"), "数据批次失败的库还有窗口可跑，人工执行会清账重跑: {record}");
        assert!(
            record["unblock_note"]
                .as_str()
                .is_some_and(|note| note.contains("不是病因")),
            "{record}"
        );
    }

    /// 失败同一条——`update/execute` 是通用的「再试一次」，对数据已追平的库也清账、重排模型补算（2026-11-12；
    #[test]
    fn a_model_side_park_names_its_cause_and_points_at_the_manual_retry_and_the_rebuild() {
        use crate::runtime_exec::increment_host::ParkCause;
        for (cause, word) in [
            (ParkCause::ModelOnly, "model_only"),
            (ParkCause::WholeLibraryRetryLimit, "whole_library_retry_limit"),
        ] {
            let record = to_park_record(
                &BatchPark {
                    dbnum: 7997,
                    db_type: "DESI",
                    project: "AMS",
                    phase: "design",
                    streak: 1,
                    max_attempts: 1,
                    cause,
                    end_sesno: 1139,
                    file_path: None,
                    last_reason: "dbnum=7997 整库模型重排已连续失败 3 次，到上限（3，…）",
                    first_at: "2026-11-11T19:00:00+08:00",
                    last_at: "2026-11-11T19:24:00+08:00",
                },
                Local::now(),
            );
            assert_eq!(record["cause"], word);
            let unblock = record["unblock"].to_string();
            assert!(unblock.contains("POST /api/v1/update/execute") && unblock.contains("/model/rebuild"), "{record}");
            assert_eq!(record["unblock"].as_array().map(Vec::len), Some(3));
        }
    }

    #[test]
    fn a_failure_record_carries_the_whole_library_retry_count() {
        let mut second = failure("t", 7997, "3 根生成失败");
        second.streak = None;
        second.park_cause = None;
        second.whole_library_run = Some((2, 3));
        let record = to_record(&second, Local::now());
        assert_eq!(record["parked"], false, "没到上限：还会自动重排");
        assert!(record["park_cause"].is_null());
        assert_eq!(record["whole_library_failed_runs"], 2);
        assert_eq!(record["whole_library_retry_limit"], 3);
        let mut third = failure("t", 7997, "3 根生成失败");
        third.streak = Some(1);
        third.park_cause = Some("whole_library_retry_limit");
        third.whole_library_run = Some((3, 3));
        let record = to_record(&third, Local::now());
        assert_eq!(record["parked"], true, "到上限：停下等人");
        assert_eq!(record["park_cause"], "whole_library_retry_limit");
        assert_eq!(record["whole_library_failed_runs"], 3);
        let plain = to_record(&failure("t", 8191, "boom"), Local::now());
        assert_eq!(plain["park_cause"], "data_batch");
        assert!(plain["whole_library_failed_runs"].is_null());
        assert!(plain["whole_library_retry_limit"].is_null());
    }

    /// 控制台截断到三条，文件一条都不许少：净窗口的口径标注常常是判断收集口径的
    #[test]
    fn the_file_keeps_every_warning_the_console_had_to_drop() {
        let warnings = (0..9).map(|i| format!("w{i}")).collect::<Vec<_>>();
        let mut base = failure("t", 8191, "boom");
        base.warnings = &warnings;
        let record = to_record(&base, Local::now());
        assert_eq!(record["warnings"].as_array().map(Vec::len), Some(9));
    }

    #[test]
    fn records_round_trip_newest_first() {
        let dir = fixture("round-trip");
        let base_at = Local::now();
        let path = daily_path(&dir, base_at);
        for (index, reason) in ["第一次", "第二次", "第三次"].iter().enumerate() {
            let mut one = failure("t", 8191, reason);
            one.streak = Some(index as u32 + 1);
            let at = base_at + chrono::Duration::seconds(index as i64);
            append_json_line(&path, &to_record(&one, at)).expect("append");
        }
        let last = base_at + chrono::Duration::seconds(9);
        append_json_line(&path, &to_record(&failure("o", 30999, "别的库"), last)).expect("append");
        let all = read_recent(&dir, &[], None, None, 0);
        assert_eq!(all["records"].as_array().map(Vec::len), Some(4));
        assert_eq!(all["records"][0]["dbnum"], 30999, "最新的在最前");
        assert!(all.get("error").is_none(), "读成功不该有 error: {all}");
        let one = read_recent(&dir, &[], None, Some(8191), 2);
        assert_eq!(one["records"].as_array().map(Vec::len), Some(2));
        assert_eq!(one["records"][0]["reason"], "第三次");
        assert_eq!(one["records"][1]["reason"], "第二次");
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// 项目筛只滤「带 project 且对不上」的行；没这一格的行（queue_stall、老版本
    /// `dbnum=8191` 会把上一份配置的记录一并端出来——库号空间只在项目内唯一
    /// （ISSUE-025 §五 5a）。而 stall 记录本来就不带 project，按项目筛把它静默滤没，
    #[test]
    fn the_project_filter_keeps_own_and_unattributed_rows() {
        let dir = fixture("project-filter");
        let base_at = Local::now();
        let path = daily_path(&dir, base_at);
        append_json_line(&path, &to_record(&failure("own", 8191, "本项目的"), base_at)).expect("append own");
        let mut foreign = failure("foreign", 8191, "上一份配置留下的");
        foreign.project = "ACP";
        append_json_line(&path, &to_record(&foreign, base_at + chrono::Duration::seconds(1))).expect("append foreign");
        append_json_line(
            &path,
            &json!({
                "event": "queue_stall",
                "at": (base_at + chrono::Duration::seconds(2)).to_rfc3339(),
                "dbnum": 30999,
                "reasons": ["blocked_by_phase:meta"],
            }),
        )
        .expect("append stall");
        let own = read_recent(&dir, &[], Some("JEU"), None, 0);
        assert_eq!(own["project_filter"], "JEU", "用了哪个筛子要随回执回去: {own}");
        let records = own["records"].as_array().expect("records");
        assert_eq!(records.len(), 2, "本项目 + 无归属，别的项目滤掉: {own}");
        assert_eq!(records[0]["event"], "queue_stall", "不带 project 的行不许静默消失");
        assert_eq!(records[1]["reason"], "本项目的");
        let all = read_recent(&dir, &[], None, None, 0);
        assert_eq!(all["records"].as_array().map(Vec::len), Some(3));
        assert!(all["project_filter"].is_null(), "没筛就说没筛: {all}");
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// 阶段行原本全是 `println!`，控制台一滚就没：「死在收集」与「收集正常、跑了
    #[test]
    fn a_record_carries_the_step_ledger_with_durations() {
        let steps = [
            TaskStep { name: "identity_check".into(), at: "2026-08-27T11:48:44+08:00".into(), ms: 120, ok: true, },
            TaskStep { name: "collect_window".into(), at: "2026-08-27T11:48:44+08:00".into(), ms: 41_233, ok: true, },
            TaskStep { name: "stage_apply".into(), at: "2026-08-27T11:49:25+08:00".into(), ms: 8, ok: false, },
        ];
        let mut with = failure("t", 8191, "boom");
        with.steps = &steps;
        with.steps_dropped = 2;
        let record = to_record(&with, Local::now());
        assert_eq!(record["steps"].as_array().map(Vec::len), Some(3));
        assert_eq!(record["steps"][1]["name"], "collect_window");
        assert_eq!(record["steps"][1]["ms"], 41_233);
        assert_eq!(record["steps"][1]["ok"], true);
        assert_eq!(record["steps"][2]["ok"], false, "死在手里的那步要自己说出来");
        assert_eq!(record["steps_dropped"], 2, "挤掉了多少不许瞒");
        let bare = to_record(&failure("t", 8191, "boom"), Local::now());
        assert!(bare["steps"].as_array().is_some_and(Vec::is_empty), "没报过阶段要写成空数组，不是把这一格藏起来: {bare}");
        assert_eq!(bare["steps_dropped"], 0);
    }

    #[test]
    fn a_record_carries_the_staging_leftovers_at_write_time() {
        let leftovers = [json!({
            "dbnum": 8191,
            "window_id": 1,
            "label": "staging_8191_1",
            "start_sesno": 36,
            "end_sesno": 37,
            "state": "writeback_stalled",
            "writeback_error": "写回卡住的原话",
            "band": "warn",
        })];
        let mut with = failure("t", 8191, "boom");
        with.staging = &leftovers;
        let record = to_record(&with, Local::now());
        assert_eq!(record["staging"][0]["label"], "staging_8191_1");
        assert_eq!(record["staging"][0]["state"], "writeback_stalled");
        assert_eq!(record["staging"][0]["start_sesno"], 36);
        assert_eq!(record["staging"][0]["end_sesno"], 37);
        let clean = to_record(&failure("t", 8191, "boom"), Local::now());
        assert!(clean["staging"].as_array().is_some_and(Vec::is_empty), "记录时没有残留要写成空数组，不是把这一格藏起来: {clean}");
    }

    /// 8191 失败与 30999 停滞是同一件事的两端：批次失败写在本模块那份文件里，队列
    #[test]
    fn both_log_families_merge_into_one_ordered_timeline() {
        let dir = fixture("merge");
        let base_at = Local::now();
        let stalls = dir.join(format!(
            "{}{}{FILE_SUFFIX}",
            crate::runtime_exec::increment_host::STALL_FILE_PREFIX,
            base_at.format("%Y-%m-%d")
        ));

        // 失败在前，停滞在后：现实里的次序正是这样，8191 倒下之后 30999 才饿死。
        append_json_line(&daily_path(&dir, base_at), &to_record(&failure("t", 8191, "boom"), base_at))
        .expect("append failure");
        append_json_line(
            &stalls,
            &json!({
                "event": "queue_stall",
                "at": (base_at + chrono::Duration::seconds(60)).to_rfc3339(),
                "dbnum": 30999,
                "reasons": ["blocked_by_phase:meta"],
            }),
        )
        .expect("append stall");
        let all = read_recent(&dir, &[], None, None, 0);
        assert_eq!(all["records"].as_array().map(Vec::len), Some(2));
        assert_eq!(all["records"][0]["event"], "queue_stall", "晚的排前面");
        assert_eq!(all["records"][1]["event"], "batch_failure");
        assert_eq!(all["sources"].as_array().map(Vec::len), Some(2), "两个来源都要报出来: {all}");
        assert_eq!(
            read_recent(&dir, &["batch_failure"], None, None, 0)["records"].as_array().map(Vec::len),
            Some(1),
            "按 event 筛"
        );
        assert_eq!(read_recent(&dir, &[], None, Some(30999), 0)["records"][0]["event"], "queue_stall", "按 dbnum 筛要能跨文件族");
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn a_torn_line_does_not_discard_the_rest_of_the_day() {
        let dir = fixture("torn");
        let now = Local::now();
        let path = daily_path(&dir, now);
        append_json_line(&path, &to_record(&failure("t", 8191, "完整的"), now)).expect("append");
        fs::create_dir_all(&dir).expect("dir");
        let mut file = OpenOptions::new().append(true).open(&path).expect("open");
        writeln!(file, "{{\"event\":\"batch_fail").expect("torn line");
        drop(file);
        let read = read_recent(&dir, &[], None, None, 0);
        assert_eq!(read["records"].as_array().map(Vec::len), Some(1));
        assert_eq!(read["records"][0]["reason"], "完整的");
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn concurrent_appends_do_not_tear_each_other() {
        const WRITERS: u32 = 8;
        const EACH: u32 = 50;
        let dir = fixture("concurrent");
        let now = Local::now();
        let path = daily_path(&dir, now);
        let warnings = (0..32)
            .map(|i| format!("告警 {i}：{}", "长".repeat(64)))
            .collect::<Vec<_>>();
        let start = std::sync::Barrier::new(WRITERS as usize);
        std::thread::scope(|scope| {
            for writer in 0..WRITERS {
                let (path, warnings, start) = (&path, &warnings, &start);
                scope.spawn(move || {
                    start.wait();
                    for _ in 0..EACH {
                        let mut one = failure("t", 8000 + writer, "并发追加");
                        one.warnings = warnings;
                        append_json_line(path, &to_record(&one, now)).expect("append");
                    }
                });
            }
        });
        let bytes = fs::read(&path).expect("read");
        let text = String::from_utf8_lossy(&bytes);
        let torn = text
            .lines()
            .filter(|line| serde_json::from_str::<Value>(line).is_err())
            .count();
        assert_eq!(torn, 0, "写串成了残句");
        let read = read_recent(&dir, &[], None, None, 0);
        assert_eq!(read["records"].as_array().map(Vec::len), Some((WRITERS * EACH) as usize));
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// 目录还不存在（本进程一次都没失败过）与「读不出来」在面板上是两句话，
    #[test]
    fn an_unreadable_directory_is_reported_not_rendered_as_no_failures() {
        let read = read_recent(&fixture("absent"), &[], None, None, 0);
        assert_eq!(read["records"].as_array().map(Vec::len), Some(0));
        assert!(read["error"].is_string(), "{read}");
        let sources = read["sources"].as_array().expect("读不到也要说清去哪儿找");
        assert!(
            sources
                .iter()
                .filter_map(Value::as_str)
                .any(|source| source.contains("batch-failures-")),
            "{read}"
        );
        assert!(
            sources
                .iter()
                .filter_map(Value::as_str)
                .any(|source| source.contains("queue-stalls-")),
            "{read}"
        );
    }

    #[test]
    fn to_record_attaches_hex_context_when_file_is_readable() {
        let dir = fixture("hex-ctx");
        fs::create_dir_all(&dir).expect("mkdir");
        let db_file = dir.join("ams5100_0001");
        let mut raw = vec![0u8; 4 * 2048];
        raw[0x34..0x38].copy_from_slice(&512u32.to_be_bytes());
        for b in &mut raw[2 * 2048..2 * 2048 + 16] {
            *b = 0xFF;
        }
        fs::write(&db_file, &raw).expect("write db fixture");
        let fp = db_file.to_string_lossy().into_owned();
        let rec = to_record(
            &BatchFailure {
                task_id: "db-hex-1",
                project: "AvevaMarineSample",
                dbnum: 5100,
                db_type: "DICT",
                phase: "meta",
                epoch_id: 1,
                state: "failed",
                window: (0, 27),
                save_time: None,
                file_path: Some(&fp),
                died_at: Some("task_end"),
                reason: "extent 1 page 2 is page type 4294967295, not a session page (type 3)",
                reason_from: "result.batch.message",
                warnings: &[],
                streak: Some(1),
                park_cause: None,
                whole_library_run: None,
                elapsed_ms: 10,
                staging: &[],
                steps: &[],
                steps_dropped: 0,
            },
            Local::now(),
        );
        assert_eq!(rec["hex_context"]["page"], 2);
        assert_eq!(rec["hex_context"]["offset_hex"], "0x00001000");
        assert_eq!(rec["hex_context"]["page_type_hex"], "0xffffffff");
        let no_file = to_record(
            &BatchFailure {
                task_id: "db-hex-2",
                project: "AvevaMarineSample",
                dbnum: 5100,
                db_type: "DICT",
                phase: "meta",
                epoch_id: 1,
                state: "failed",
                window: (0, 27),
                save_time: None,
                file_path: None,
                died_at: None,
                reason: "boom",
                reason_from: "result.batch.message",
                warnings: &[],
                streak: Some(1),
                park_cause: None,
                whole_library_run: None,
                elapsed_ms: 10,
                staging: &[],
                steps: &[],
                steps_dropped: 0,
            },
            Local::now(),
        );
        assert!(no_file["hex_context"].is_null());
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// 2026-12-11 现场：模型根没生成成，原话里没有页坐标，抓下来的 256 字节是健康的文件头。
    /// 根失败与库文件字节无关，这一格就该是 null；真实解析错误照旧抓（上一条用例钉着）。
    #[test]
    fn a_root_failure_does_not_capture_the_header_as_the_scene() {
        let dir = fixture("hex-roots");
        fs::create_dir_all(&dir).expect("mkdir");
        let db_file = dir.join("je30511_0001");
        let mut raw = vec![0u8; 4 * 2048];
        raw[0x34..0x38].copy_from_slice(&512u32.to_be_bytes());
        fs::write(&db_file, &raw).expect("write db fixture");
        let fp = db_file.to_string_lossy().into_owned();
        let rec = to_record(
            &BatchFailure {
                task_id: "db-roots",
                project: "JEU",
                dbnum: 30511,
                db_type: "DESI",
                phase: "design",
                epoch_id: 1,
                state: "partial",
                window: (0, 120),
                save_time: None,
                file_path: Some(&fp),
                died_at: Some("task_end"),
                reason: "2 根没生成成：24384/7（EQUI）：manifold boolean failed",
                reason_from: REASON_FROM_UNITS,
                warnings: &[],
                streak: None,
                park_cause: None,
                whole_library_run: None,
                elapsed_ms: 10,
                staging: &[],
                steps: &[],
                steps_dropped: 0,
            },
            Local::now(),
        );
        assert_eq!(rec["reason_from"], REASON_FROM_UNITS);
        assert!(rec["hex_context"].is_null(), "根失败不该把文件头当成现场: {}", rec["hex_context"]);
        fs::remove_dir_all(&dir).expect("cleanup");
    }
    #[test]
    fn every_failure_and_park_record_carries_a_distinct_well_formed_id() {
        let now = Local::now();
        let first = to_record(&failure("t", 5100, "boom"), now);
        let second = to_record(&failure("t", 5100, "boom"), now);
        let id = first["id"].as_str().expect("failure id");
        assert!(is_valid_failure_id(id), "{id}");
        let stamp = now.format("%Y%m%dT%H%M%S%.3f").to_string();
        assert!(id.starts_with(&format!("bf-{stamp}-5100-")), "{id}");
        assert_ne!(first["id"], second["id"], "同一毫秒的两条撞号了");
        assert_eq!(id_day(id), Some(now.format("%Y-%m-%d").to_string()));
        let park = to_park_record(
            &BatchPark {
                dbnum: 5100,
                db_type: "DICT",
                project: "JEU",
                phase: "meta",
                streak: 3,
                max_attempts: 3,
                cause: crate::runtime_exec::increment_host::ParkCause::DataBatch,
                end_sesno: 27,
                file_path: None,
                last_reason: "boom",
                first_at: "2026-12-03T13:00:00+08:00",
                last_at: "2026-12-03T13:09:14+08:00",
            },
            now,
        );
        let park_id = park["id"].as_str().expect("park id");
        assert!(park_id.starts_with(&format!("bp-{stamp}-5100-")), "{park_id}");
        assert!(is_valid_failure_id(park_id), "{park_id}");
    }

    #[test]
    fn the_id_rule_matches_the_agent() {
        assert!(is_valid_failure_id("bf-20261203T130914.123-5100-1"));
        assert!(is_valid_failure_id(&"a".repeat(64)));
        assert!(!is_valid_failure_id(""));
        assert!(!is_valid_failure_id(&"a".repeat(65)));
        assert!(!is_valid_failure_id("bf 1"));
        assert!(!is_valid_failure_id("bf-1/../x"));
        assert!(!is_valid_failure_id("bf-编号"));
    }

    #[test]
    fn find_by_id_opens_exactly_that_record() {
        let dir = fixture("find-by-id");
        let now = Local::now();
        let path = daily_path(&dir, now);
        append_json_line(
            &path,
            &json!({ "event": "batch_failure", "at": now.to_rfc3339(), "project": "JEU", "dbnum": 5100, "reason": "老记录" }),
        )
        .expect("append old");
        let wanted = to_record(&failure("t", 5100, "要找的这条"), now);
        append_json_line(&path, &wanted).expect("append wanted");
        append_json_line(&path, &to_record(&failure("t", 5100, "同库另一条"), now)).expect("append other");
        append_json_line(
            &path,
            &json!({ "event": "side_effect_dead_letter", "at": now.to_rfc3339(), "id": "dl-5100-1", "dbnum": 5100 }),
        )
        .expect("append dead letter");
        append_json_line(
            &path,
            &json!({ "event": "batch_failure", "at": now.to_rfc3339(), "id": "bf-20200101T000000.000-5100-7", "project": "JEU", "dbnum": 5100, "reason": "拨过钟" }),
        )
        .expect("append skewed");
        let id = wanted["id"].as_str().expect("id");
        let found = find_by_id_in(&dir, id, Some("JEU")).expect("found by id");
        assert_eq!(found["reason"], "要找的这条");
        assert_eq!(found["id"], id);
        assert_eq!(
            find_by_id_in(&dir, "bf-20200101T000000.000-5100-7", None).map(|r| r["reason"].clone()),
            Some(json!("拨过钟"))
        );
        assert!(find_by_id_in(&dir, id, Some("ACP")).is_none(), "别的项目的记录不认");
        assert!(find_by_id_in(&dir, "dl-5100-1", None).is_none(), "死信的 id 不归这里");
        assert!(find_by_id_in(&dir, "bf-20261203T000000.000-5100-999", None).is_none());
        assert!(find_by_id_in(&dir, "bad id", None).is_none());
        assert!(find_by_id_in(&fixture("find-by-id-absent"), id, None).is_none());
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn many_days_of_stall_files_do_not_hide_the_failures() {
        let dir = fixture("stalls-crowd-out");
        let _ = fs::remove_dir_all(&dir);
        let stall_prefix = crate::runtime_exec::increment_host::STALL_FILE_PREFIX;
        for day in 1..=20 {
            let path = dir.join(format!("{stall_prefix}2026-11-{day:02}{FILE_SUFFIX}"));
            append_json_line(&path, &json!({ "event": "queue_stall", "at": format!("2026-11-{day:02}T08:00:00+08:00") }))
                .expect("append stall");
        }
        let failures = dir.join(format!("{FILE_PREFIX}2026-11-20{FILE_SUFFIX}"));
        append_json_line(
            &failures,
            &json!({ "event": "batch_failure", "at": "2026-11-20T09:00:00+08:00", "dbnum": 5100, "reason": "boom" }),
        )
        .expect("append failure");
        let got = read_recent(&dir, &["batch_failure", "batch_park"], None, None, 0);
        let records = got["records"].as_array().expect("records");
        assert_eq!(records.len(), 1, "{got}");
        assert_eq!(records[0]["dbnum"], 5100);
        let stalls = read_recent(&dir, &["queue_stall"], None, None, 0);
        assert_eq!(stalls["records"].as_array().map(Vec::len), Some(MAX_FILES_SCANNED), "停滞也只翻最近几天");
        fs::remove_dir_all(&dir).expect("cleanup");
    }
}
