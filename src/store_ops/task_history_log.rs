//! 终态任务的落盘账本（每日 JSONL）+ 进程内归档缓存：`GET /api/v1/tasks` 的「历史」那一半。
//! 任务注册表（[`super::task_registry`]）是进程内的 UI 视图：`MAX_TASKS` 封顶、重启即空。增量记录页
//! （plant-ui「增量记录」页签）要回答的却是「这几天每一轮增量改了什么」：服务一重启账本就空，在
//! 用的人眼里就是历史被吃掉了（`docs/plans/2026-10-24-increment-records-server-gaps-plan.md` W5）。
//! `logs/task-history-YYYY-MM-DD.jsonl` 追加一行，形制与 [`super::batch_failure_log`] 一致（同一个目录、

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use chrono::{DateTime, Local};
use serde_json::Value;

/// 落盘目录。与失败记录 / 停滞看门狗同一个，相对进程工作目录。
const DIRECTORY: &str = "logs";
const FILE_PREFIX: &str = "task-history-";
const FILE_SUFFIX: &str = ".jsonl";

/// 进程内归档上限（条）。一条收口行带全部告警约 5 KB，五千条约 25 MB；再早的要看就翻文件。
const MAX_CACHED: usize = 5000;

/// 预热时最多翻几天的文件。
const MAX_FILES_SCANNED: usize = 30;

pub const TASK_KIND_DATA_BATCH: &str = "data_batch";

/// JSONL 成功写入才允许卸载明细。只在按需读取时打开文件，避免每个库持有一个句柄。
#[derive(Clone, Debug)]
pub(crate) struct StoredUnits {
    path: PathBuf,
    start: u64,
    len: u64,
}

impl StoredUnits {
    fn read(&self, task_id: &str, finished: Option<&str>) -> std::io::Result<Value> {
        let mut file = fs::File::open(&self.path)?;
        file.seek(SeekFrom::Start(self.start))?;
        let mut line = Vec::new();
        file.take(self.len).read_to_end(&mut line)?;
        let mut row: Value = serde_json::from_slice(&line)?;
        // 日志被轮转或替换时绝不能返回别的任务的明细。
        if line.len() as u64 != self.len || row["task_id"] != task_id
            || row["finished_at"].as_str() != finished || !row["result"]["units"].is_array()
        {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        Ok(row["result"]["units"].take())
    }

    pub(crate) fn restore(&self, task_id: &str, finished: Option<&str>, result: &mut Value) {
        match self.read(task_id, finished) {
            Ok(units) => result["units"] = units,
            Err(error) => {
                log::warn!("任务 {task_id} 的归档明细不可用: {error}");
                result["units_unavailable"] = Value::Bool(true);
            }
        }
    }
}

#[derive(Clone)]
struct Archived {
    row: Value,
    units: Option<StoredUnits>,
}

impl Archived {
    fn new(mut row: Value, location: Option<StoredUnits>) -> Self {
        let units = location.filter(|_| {
            row["kind"] == TASK_KIND_DATA_BATCH
                && row["result"]["units"].as_array().is_some_and(|items| !items.is_empty())
        });
        if units.is_some() {
            row["result"]["units"].take();
        }
        Self { row, units }
    }

    fn into_value(mut self) -> Value {
        if let Some(location) = self.units {
            let mut result = self.row["result"].take();
            location.restore(
                self.row["task_id"].as_str().unwrap_or_default(),
                self.row["finished_at"].as_str(),
                &mut result,
            );
            self.row["result"] = result;
        }
        self.row
    }
}

// 失败行可能在后继入队前就已经写完。只索引归档行明确声明的补排关系，
// 即使后继不在当前页，也能从失败任务号直接找到它。与归档共用一把锁和淘汰边界。
#[derive(Default)]
struct ArchiveCache {
    rows: VecDeque<Archived>,
    successors: HashMap<String, Successor>,
}

struct Successor {
    task_id: String,
    project: String,
    dbnum: u64,
}

impl ArchiveCache {
    fn index(&mut self, row: &Value) {
        let Some(ids) = row["supersedes"].as_array() else { return };
        let (Some(task_id), Some(project), Some(dbnum)) = (
            row["task_id"].as_str(), row["project"].as_str(), row["dbnum"].as_u64(),
        ) else { return };
        if row["kind"] != TASK_KIND_DATA_BATCH { return; }
        for old in ids.iter().filter_map(Value::as_str).filter(|old| *old != task_id) {
            self.successors.entry(old.to_owned()).or_insert_with(|| Successor {
                task_id: task_id.to_owned(), project: project.to_owned(), dbnum,
            });
        }
    }

    fn remove(&mut self, position: usize) {
        let Some(entry) = self.rows.remove(position) else { return };
        if let Some(ids) = entry.row["supersedes"].as_array() {
            for old in ids.iter().filter_map(Value::as_str) {
                if self.successors.get(old).is_some_and(|s| entry.row["task_id"] == s.task_id) {
                    self.successors.remove(old);
                }
            }
        }
    }

    fn snapshot(&self, entry: &Archived) -> Archived {
        let mut copy = entry.clone();
        let row = &mut copy.row;
        if row["kind"] == TASK_KIND_DATA_BATCH && row["state"] == "failed"
            && row["superseded_by"].is_null() && row["result"]["batch"]["status"] != "applied"
            && let Some(next) = row["task_id"].as_str().and_then(|id| self.successors.get(id))
            && row["project"] == next.project && row["dbnum"] == next.dbnum
        {
            row["superseded_by"] = Value::String(next.task_id.clone());
        }
        copy
    }
}

/// 进程内归档：按 `created_at` 倒序（最新在前）。
pub struct TaskHistory {
    directory: PathBuf,
    cache: Mutex<ArchiveCache>,
}

static HISTORY: OnceLock<TaskHistory> = OnceLock::new();

impl TaskHistory {
    /// 进程级单例；第一次拿到时把 `logs/` 里最近几天的行预热进来。
    pub fn global() -> &'static TaskHistory { HISTORY.get_or_init(|| TaskHistory::open(Path::new(DIRECTORY))) }

    /// 开一份指定目录的归档（单测用临时目录）。目录不存在 / 读不动就是空归档，不拦启动。
    pub fn open(directory: &Path) -> Self {
        let cache = match preload(directory) {
            Ok(cache) => cache,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    eprintln!("[任务历史] 读不动 {}：{error}；归档从空开始，这次进程收口的任务照记", directory.display());
                }
                VecDeque::new()
            }
        };
        if !cache.is_empty() {
            println!(
                "[任务历史] 从 {} 预热 {} 条已收口任务（/api/v1/tasks 重启后照样翻得到）",
                directory.display(),
                cache.len()
            );
        }
        let mut indexed = ArchiveCache::default();
        for entry in cache.iter().rev() {
            indexed.index(&entry.row);
        }
        indexed.rows = cache;
        Self { directory: directory.to_path_buf(), cache: Mutex::new(indexed) }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, ArchiveCache> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 记一条已收口的任务 JSON 行：追加到当天文件，再进归档。
    pub fn record_value(&self, task_id: &str, value: Value) {
        self.record_indexed(task_id, value);
    }

    pub(crate) fn record_indexed(&self, task_id: &str, value: Value) -> Option<StoredUnits> {
        let path = daily_path(&self.directory, Local::now());
        let location = match append_json_line(&path, &value) {
            Ok(location) => Some(location),
            Err(error) => {
                eprintln!("[任务历史] {} 落盘失败 {}: {error}——这条只活在进程内", task_id, path.display());
                None
            }
        };
        let archived = Archived::new(value, location);
        let units = archived.units.clone();
        let mut cache = self.cache();
        if let Some(position) = cache.rows.iter().position(|entry| entry.row["task_id"] == task_id) {
            cache.remove(position);
        }
        let at = created_at_of(&archived.row);
        let position = cache.rows.iter().position(|entry| created_at_of(&entry.row) < at)
            .unwrap_or(cache.rows.len());
        if position < MAX_CACHED {
            if cache.rows.len() == MAX_CACHED {
                cache.remove(MAX_CACHED - 1);
            }
            cache.index(&archived.row);
            cache.rows.insert(position, archived);
        }
        units
    }

    /// Recent verification expectations without paging archived model rows back into memory.
    pub(crate) fn verification_expectations(&self, site: &str, limit: usize) -> Vec<Value> {
        let cache = self.cache();
        cache.rows.iter().filter_map(|entry| {
            let row = &entry.row;
            let receipt = row.pointer("/result/rvm_verification")?;
            if row["kind"] != TASK_KIND_DATA_BATCH || receipt["site"] != site {
                return None;
            }
            let mut receipt = receipt.clone();
            receipt["task_id"] = row["task_id"].clone();
            Some(receipt)
        }).take(limit).collect()
    }

    /// 翻一页归档：`exclude` 是注册表里还在的 task_id（那份更新，不重复给）；`before` 是入队时刻上界（不含）；
    pub fn page(
        &self,
        exclude: &HashSet<String>,
        state: Option<&str>,
        kind: Option<&str>,
        before: Option<&str>,
        limit: usize,
    ) -> Vec<Value> {
        let cache = self.cache();
        let selected: Vec<_> = cache.rows.iter().filter(|entry| {
            let row = &entry.row;
            before.is_none_or(|before| created_at_of(row) < before)
                && state.is_none_or(|s| row["state"] == s)
                && kind.is_none_or(|k| row["kind"] == k)
                && row["task_id"].as_str().is_none_or(|id| !exclude.contains(id))
        }).take(limit).map(|entry| cache.snapshot(entry)).collect();
        drop(cache);
        selected.into_iter().map(Archived::into_value).collect()
    }

    pub fn get(&self, task_id: &str) -> Option<Value> {
        let cache = self.cache();
        let found = cache.rows.iter().find(|entry| entry.row["task_id"] == task_id)
            .map(|entry| cache.snapshot(entry));
        drop(cache);
        found.map(Archived::into_value)
    }

    pub fn created_at(&self, task_id: &str) -> Option<String> {
        self.cache().rows.iter().find(|entry| entry.row["task_id"] == task_id)
            .and_then(|entry| entry.row["created_at"].as_str().map(str::to_owned))
    }

    /// 归档里有几条（单测与 `/health` 用）。
    pub fn len(&self) -> usize { self.cache().rows.len() }

    pub fn is_empty(&self) -> bool { self.len() == 0 }
}

fn created_at_of(row: &Value) -> &str { row.get("created_at").and_then(Value::as_str).unwrap_or("") }

fn daily_path(directory: &Path, now: DateTime<Local>) -> PathBuf {
    directory.join(format!("{FILE_PREFIX}{}{FILE_SUFFIX}", now.format("%Y-%m-%d")))
}

/// 几个任务可能同一时刻收口、从不同线程追加。`writeln!` 会把一行拆成许多次小写，交错了两行都读不回来
fn append_json_line(path: &Path, record: &Value) -> std::io::Result<StoredUnits> {
    static ONE_WRITER: Mutex<()> = Mutex::new(());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut line = record.to_string();
    line.push('\n');
    let _one_writer = ONE_WRITER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())?;
    file.flush()?;
    let end = file.stream_position()?;
    let len = line.len() as u64;
    Ok(StoredUnits { path: path.to_owned(), start: end.checked_sub(len).ok_or(std::io::ErrorKind::InvalidData)?, len })
}

/// 预热：最近 [`MAX_FILES_SCANNED`] 天的文件，按文件名（即日期）倒序读，认不出的行跳过而不是整份放弃；
fn preload(directory: &Path) -> std::io::Result<VecDeque<Archived>> {
    let mut files: Vec<PathBuf> = fs::read_dir(directory)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(FILE_PREFIX) && name.ends_with(FILE_SUFFIX))
        })
        .collect();
    files.sort();
    files.reverse();
    // 预热也只保留最新的 MAX_CACHED 行。按日期倒序读文件，同一文件后写的行优先。
    let mut rows = BTreeMap::<(String, usize, u64), Archived>::new();
    let mut keys = HashMap::<String, (String, usize, u64)>::new();
    for (file_no, path) in files.iter().take(MAX_FILES_SCANNED).enumerate() {
        let day = MAX_FILES_SCANNED - file_no;
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) => {
                eprintln!("[任务历史] 跳过读不动的 {}: {error}", path.display());
                continue;
            }
        };
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let mut offset = 0u64;
        // 行内明细解析后立即放掉。同一文件重复的 id 以后写者为准。
        loop {
            line.clear();
            let Ok(len) = reader.read_until(b'\n', &mut line) else { break };
            if len == 0 { break; }
            let start = offset;
            offset += len as u64;
            let Ok(row) = serde_json::from_slice::<Value>(&line) else { continue };
            let Some(id) = row["task_id"].as_str() else { continue };
            if let Some(previous) = keys.get(id) {
                if previous.1 != day { continue; }
                rows.remove(previous);
            }
            let key = (created_at_of(&row).to_owned(), day, start);
            let location = StoredUnits { path: path.clone(), start, len: len as u64 };
            keys.insert(id.to_owned(), key.clone());
            rows.insert(key, Archived::new(row, Some(location)));
            if rows.len() > MAX_CACHED {
                let (_, oldest) = rows.pop_first().unwrap();
                keys.remove(oldest.row["task_id"].as_str().unwrap());
            }
        }
        if rows.len() == MAX_CACHED { break; }
    }
    Ok(rows.into_values().rev().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store_ops::task_registry::{
        TASK_KIND_MODEL_DRAIN, TaskEntry, TaskState, should_record_history,
    };

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "task-history-{name}-{}-{}",
            std::process::id(),
            Local::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn entry(task_id: &str, kind: &'static str, state: TaskState, created_at: &str) -> TaskEntry {
        let mut entry = TaskEntry::blank(task_id, kind, "P");
        entry.state = state;
        entry.created_at = created_at.to_owned();
        entry.finished_at = Some(created_at.to_owned());
        entry.dbnum = Some(8000);
        entry
    }

    fn record_entry(history: &TaskHistory, entry: &TaskEntry) {
        if should_record_history(entry) {
            if let Ok(value) = serde_json::to_value(entry) {
                history.record_value(&entry.task_id, value);
            }
        }
    }

    #[test]
    fn finished_tasks_survive_a_reopen_newest_first() {
        let dir = temp_dir("reopen");
        let history = TaskHistory::open(&dir);
        record_entry(&history, &entry("db-1", TASK_KIND_DATA_BATCH, TaskState::Succeeded, "2026-10-23T12:12:54+08:00"));
        record_entry(&history, &entry("db-3", TASK_KIND_DATA_BATCH, TaskState::Failed, "2026-10-23T13:06:24+08:00"));
        record_entry(&history, &entry("db-2", TASK_KIND_DATA_BATCH, TaskState::Succeeded, "2026-10-23T12:53:29+08:00"));
        assert_eq!(history.len(), 3);
        let reopened = TaskHistory::open(&dir);
        let ids: Vec<String> = reopened
            .page(&HashSet::new(), None, None, None, 10)
            .iter()
            .map(|row| row["task_id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(ids, vec!["db-3", "db-2", "db-1"]);
        let older: Vec<String> = reopened
            .page(&HashSet::new(), None, None, Some("2026-10-23T12:53:29+08:00"), 10)
            .iter()
            .map(|row| row["task_id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(older, vec!["db-1"], "上界不含，只剩更早的");
        let failed: Vec<String> = reopened
            .page(&HashSet::new(), Some("failed"), Some(TASK_KIND_DATA_BATCH), None, 10)
            .iter()
            .map(|row| row["task_id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(failed, vec!["db-3"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn archived_failures_follow_explicit_successors_across_pages_and_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let history = TaskHistory::open(dir.path());
        let batch = |id: &str, state: &str, supersedes: &[&str]| serde_json::json!({
            "task_id": id, "kind": TASK_KIND_DATA_BATCH, "project": "P", "dbnum": 8000,
            "created_at": id, "state": state, "supersedes": supersedes,
            "result": { "units": [id] }
        });
        // 后继先写完，前驱才落盘。归档和分页都不能依赖文件中的先后次序。
        history.record_value("c", batch("c", "succeeded", &["b"]));
        history.record_value("a", batch("a", "failed", &[]));
        history.record_value("b", batch("b", "failed", &["a"]));
        for archive in [history, TaskHistory::open(dir.path())] {
            let first = archive.get("a").unwrap();
            assert_eq!(first["superseded_by"], "b");
            assert_eq!(first["result"]["units"][0], "a");
            assert_eq!(archive.get("b").unwrap()["superseded_by"], "c");
            let exclude = HashSet::from(["c".to_owned()]);
            let page = archive.page(&exclude, Some("failed"), None, None, 1);
            assert_eq!(page[0]["superseded_by"], "c");
            assert_eq!(archive.page(&exclude, None, None, Some("b"), 1), [first]);
            assert_eq!(archive.len(), 3);
        }
    }

    #[test]
    fn archived_links_respect_scope_applied_data_and_existing_claims() {
        let dir = tempfile::tempdir().unwrap();
        let history = TaskHistory::open(dir.path());
        for (id, extra) in [
            ("other-db", serde_json::json!({"dbnum": 7997})),
            ("other-project", serde_json::json!({"project": "Q"})),
            ("applied", serde_json::json!({"result": {"batch": {"status": "applied"}}})),
            ("claimed", serde_json::json!({"superseded_by": "original"})),
            ("unrelated", serde_json::json!({})),
            ("valid", serde_json::json!({})),
        ] {
            let mut row = serde_json::json!({
                "task_id": id, "kind": TASK_KIND_DATA_BATCH, "state": "failed",
                "project": "P", "dbnum": 8000
            });
            row.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            history.record_value(id, row);
        }
        history.record_value("next", serde_json::json!({
            "task_id": "next", "kind": TASK_KIND_DATA_BATCH, "state": "succeeded",
            "project": "P", "dbnum": 8000,
            "supersedes": ["other-db", "other-project", "applied", "claimed", "valid"]
        }));
        for id in ["other-db", "other-project", "applied", "unrelated"] {
            assert!(history.get(id).unwrap().get("superseded_by").is_none(), "{id}");
        }
        assert_eq!(history.get("claimed").unwrap()["superseded_by"], "original");
        assert_eq!(history.get("valid").unwrap()["superseded_by"], "next");
    }

    #[test]
    fn replacing_or_evicting_a_successor_retires_its_links() {
        let dir = tempfile::tempdir().unwrap();
        let history = TaskHistory::open(dir.path());
        let record = |id: &str, old: &str| history.record_value(id, serde_json::json!({
            "task_id": id, "kind": TASK_KIND_DATA_BATCH, "project": "P", "dbnum": 8000,
            "created_at": id, "state": "succeeded", "supersedes": [old]
        }));
        record("b", "old");
        record("b", "a");
        assert_eq!(history.len(), 1);
        assert!(!history.cache().successors.contains_key("old"));
        assert_eq!(history.cache().successors["a"].task_id, "b");
        // 让 b 成为最老一条，插入更新的任务后验证容量淘汰。
        history.cache().rows.resize_with(MAX_CACHED, || {
            Archived::new(serde_json::json!({"created_at": "c"}), None)
        });
        history.cache().rows.rotate_left(1);
        record("d", "c");
        assert_eq!(history.len(), MAX_CACHED);
        assert!(!history.cache().successors.contains_key("a"));
        assert_eq!(history.cache().successors["c"].task_id, "d");
        record("a", "discarded");
        assert!(!history.cache().successors.contains_key("discarded"));
    }

    #[test]
    fn preload_caps_a_single_large_day_and_reads_the_last_duplicate() {
        let dir = temp_dir("large-day");
        fs::create_dir_all(&dir).unwrap();
        let path = daily_path(&dir, Local::now());
        let mut file = std::io::BufWriter::new(fs::File::create(&path).unwrap());
        for index in 0..=MAX_CACHED {
            writeln!(file, "{}", serde_json::json!({
                "task_id": format!("db-{index}"), "created_at": format!("{index:06}"),
                "kind": TASK_KIND_DATA_BATCH, "result": { "units": [index] }
            })).unwrap();
        }
        writeln!(file, "{}", serde_json::json!({
            "task_id": "db-2", "created_at": "000002", "kind": TASK_KIND_DATA_BATCH,
            "result": { "units": ["last"] }
        })).unwrap();
        drop(file);
        let history = TaskHistory::open(&dir);
        assert_eq!(history.len(), MAX_CACHED);
        assert!(history.get("db-0").is_none());
        assert!(history.cache().rows.iter().all(|e| e.row["result"]["units"].is_null()));
        assert_eq!(history.get("db-2").unwrap()["result"]["units"][0], "last");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn live_rows_drains_and_torn_lines_stay_out() {
        let dir = temp_dir("filters");
        let history = TaskHistory::open(&dir);
        record_entry(&history, &entry("db-1", TASK_KIND_DATA_BATCH, TaskState::Succeeded, "2026-10-23T12:12:54+08:00"));
        record_entry(&history, &entry("drain-1", TASK_KIND_MODEL_DRAIN, TaskState::Succeeded, "2026-10-23T12:13:00+08:00"));
        record_entry(&history, &entry("db-9", TASK_KIND_DATA_BATCH, TaskState::Running, "2026-10-23T12:14:00+08:00"));
        assert_eq!(history.len(), 1, "只有终态的非 drain 行进账");
        let live: HashSet<String> = ["db-1".to_owned()].into_iter().collect();
        assert!(history.page(&live, None, None, None, 10).is_empty(), "注册表里还在的不重复给");
        let path = daily_path(&dir, Local::now());
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        write!(
            file,
            "{{\"task_id\":\"db-torn\",\"created_at\":\"2026-10-23T12:15"
        )
        .unwrap();
        drop(file);
        let reopened = TaskHistory::open(&dir);
        assert_eq!(reopened.len(), 1, "残行跳过，完整的那条还在");
        let _ = fs::remove_dir_all(&dir);
    }
}
