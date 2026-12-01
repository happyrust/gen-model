//! db_index — 本站工程里每个 E3D db 文件的 `dbnum / db_type / latest_sesno / 指纹` 与它拥有的区段号（ref0），
//! 落在与台账同一份 `relay.sqlite`（[`super::paths::RelayPaths::sqlite`]，表 `db_file_index` /
//! `ref0_owner`，与台账表名不撞）。中继每轮轮询先刷一遍；收包、对账清单按内存里的 [`LocalFileIndex`] 找本地文件。
//!
//! 识别与读取全用 e3d-io：[`e3d_io::ReadOnlyEngine::open`] 只读页 0（库号 / 类型 / 主区段）、页 1（区段表）
//! 与最新会话页（sesno），不碰索引树。页 1 的签名字是把 db 文件与工程目录里那些无扩展名文本文件分开的唯一依据——
//! 只看头部几个字节像不像库号，会把 `.bat` / `.xml` 当成库。每个文件按 `mtime:size` 指纹记住探测结果
//! （不是 db 的也记），指纹没变就不再打开。

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::UNIX_EPOCH;

use super::paths::RelayPaths;

/// db 文件索引记录（对应 `db_file_index` 表一行）。
#[derive(Debug, Clone)]
pub struct DbFileRecord {
    pub dbnum: u32,
    pub db_type: String,
    pub file_name: String,
    pub file_path: String,
    pub project: String,
    pub latest_sesno: u32,
    /// [`file_fingerprint`]：`{mtime_nanos}:{size}`。
    pub fingerprint: String,
}

/// 一轮扫描的统计。
#[derive(Debug, Default, Clone)]
pub struct ScanReport {
    /// 本轮（重新）探测并写入的 db 文件数。
    pub scanned: usize,
    /// 指纹与路径都没变、跳过的 db 文件数。
    pub skipped: usize,
    /// 索引库内 db 文件总数（扫描后）。
    pub db_files: usize,
    /// 本轮写入的区段号总数。
    pub ref0_total: usize,
    /// 读不了的文件（不致命，记录后继续，下一轮再试）。
    pub errors: Vec<String>,
}

/// 站点级 db 文件索引（SQLite）。
pub struct DbIndexStore {
    conn: Connection,
}

impl DbIndexStore {
    /// 打开（必要时创建）索引库并建表。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)
            .with_context(|| format!("打开文件索引失败: {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000; PRAGMA synchronous=NORMAL;",
        )
        .context("初始化 db_index pragma 失败")?;
        let store = Self { conn };
        store.ensure_schema()?;
        Ok(store)
    }

    fn ensure_schema(&self) -> Result<()> {
        // 迁移：旧版 ref0_owner(ref0 PRIMARY KEY, dbnum) 以 ref0 为全局主键，既无法表达
        // 「同一 dbnum 拥有的多个 ref0」（跨库同 ref0 会相互覆盖），也未记录 dbfile。
        // 检测到旧结构（缺 file_name 列）则丢弃重建——ref0_owner 是可由扫描重建的缓存。
        let ref0_owner_exists = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='ref0_owner'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            > 0;
        if ref0_owner_exists {
            let has_file_name = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('ref0_owner') WHERE name='file_name'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0)
                > 0;
            if !has_file_name {
                self.conn
                    .execute_batch("DROP TABLE IF EXISTS ref0_owner;")
                    .context("迁移 ref0_owner 旧结构失败")?;
            }
        }
        self.conn
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS db_file_index (
                    dbnum        INTEGER PRIMARY KEY,
                    db_type      TEXT    NOT NULL DEFAULT '',
                    file_name    TEXT    NOT NULL DEFAULT '',
                    file_path    TEXT    NOT NULL DEFAULT '',
                    project      TEXT    NOT NULL DEFAULT '',
                    latest_sesno INTEGER NOT NULL DEFAULT 0,
                    fingerprint  TEXT    NOT NULL DEFAULT '',
                    scanned_at   TEXT    NOT NULL DEFAULT ''
                );
                -- 同一 dbnum 可拥有多个 ref0，但一个 ref0 只能属于一个 dbnum。
                CREATE TABLE IF NOT EXISTS ref0_owner (
                    dbnum     INTEGER NOT NULL,
                    ref0      INTEGER NOT NULL,
                    file_name TEXT    NOT NULL DEFAULT '',
                    PRIMARY KEY (dbnum, ref0)
                );
                CREATE UNIQUE INDEX IF NOT EXISTS unique_ref0_owner_ref0 ON ref0_owner(ref0);
                CREATE INDEX IF NOT EXISTS idx_db_file_index_type ON db_file_index(db_type);",
            )
            .context("建立 db_index schema 失败")?;
        Ok(())
    }

    /// 读取某 dbnum 已存指纹（用于过期判定）。
    pub fn fingerprint_of(&self, dbnum: u32) -> Option<String> {
        self.conn
            .query_row(
                "SELECT fingerprint FROM db_file_index WHERE dbnum = ?1",
                params![dbnum],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// upsert 一条 db 文件记录。
    pub fn upsert_db_file(&self, rec: &DbFileRecord) -> Result<()> {
        let now = chrono::Utc::now().to_rfc3339();
        self.conn
            .execute(
                "INSERT INTO db_file_index
                    (dbnum, db_type, file_name, file_path, project, latest_sesno, fingerprint, scanned_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(dbnum) DO UPDATE SET
                    db_type=excluded.db_type,
                    file_name=excluded.file_name,
                    file_path=excluded.file_path,
                    project=excluded.project,
                    latest_sesno=excluded.latest_sesno,
                    fingerprint=excluded.fingerprint,
                    scanned_at=excluded.scanned_at",
                params![
                    rec.dbnum,
                    rec.db_type,
                    rec.file_name,
                    rec.file_path,
                    rec.project,
                    rec.latest_sesno,
                    rec.fingerprint,
                    now
                ],
            )
            .with_context(|| format!("写入 db_file_index 失败 dbnum={}", rec.dbnum))?;
        Ok(())
    }

    /// 用最新的区段号集合覆盖某 dbnum 的 ref0_owner 记录（事务）。
    ///
    /// - `file_name`：该 dbnum 对应的 dbfile 文件名，随 ref0 一并存储。
    /// - 同一次传入的重复 ref0 先去重再写；跨 dbnum 的冲突（唯一索引 `unique_ref0_owner_ref0`）回滚整个事务——
    ///   一个 ref0 只能属于一个 dbnum。
    pub fn replace_ref0_owners(&self, dbnum: u32, file_name: &str, ref0s: &[u32]) -> Result<()> {
        let mut unique = ref0s.to_vec();
        unique.sort_unstable();
        unique.dedup();

        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM ref0_owner WHERE dbnum = ?1", params![dbnum])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO ref0_owner (dbnum, ref0, file_name) VALUES (?1, ?2, ?3)",
            )?;
            for &ref0 in &unique {
                stmt.execute(params![dbnum, ref0, file_name])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 全局唯一 ref0 -> dbnum。
    pub fn dbnum_by_ref0(&self, ref0: u32) -> Option<u32> {
        self.conn
            .query_row(
                "SELECT dbnum FROM ref0_owner WHERE ref0 = ?1",
                params![ref0],
                |row| row.get::<_, u32>(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// 取某 dbnum 拥有的（去重、升序）ref0 列表。
    pub fn ref0s_by_dbnum(&self, dbnum: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let Ok(mut stmt) = self
            .conn
            .prepare("SELECT ref0 FROM ref0_owner WHERE dbnum = ?1 ORDER BY ref0")
        else {
            return out;
        };
        if let Ok(rows) = stmt.query_map(params![dbnum], |row| row.get::<_, u32>(0)) {
            for r in rows.flatten() {
                out.push(r);
            }
        }
        out
    }

    /// 取某 dbnum 在 ref0_owner 中记录的 dbfile 文件名。
    pub fn dbfile_of(&self, dbnum: u32) -> Option<String> {
        self.conn
            .query_row(
                "SELECT file_name FROM ref0_owner WHERE dbnum = ?1 LIMIT 1",
                params![dbnum],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// 一组 ref0 -> 去重 dbnum 列表。
    pub fn resolve_dbnums(&self, ref0s: &[u32]) -> Vec<u32> {
        let mut set: BTreeSet<u32> = BTreeSet::new();
        for &ref0 in ref0s {
            if let Some(dbnum) = self.dbnum_by_ref0(ref0) {
                set.insert(dbnum);
            }
        }
        set.into_iter().collect()
    }

    /// 按 db_type 取 dbnum 列表（大小写不敏感）。
    pub fn dbnums_by_type(&self, db_type: &str) -> Vec<u32> {
        let mut out = Vec::new();
        let Ok(mut stmt) = self
            .conn
            .prepare("SELECT dbnum FROM db_file_index WHERE UPPER(db_type) = UPPER(?1)")
        else {
            return out;
        };
        if let Ok(rows) = stmt.query_map(params![db_type], |row| row.get::<_, u32>(0)) {
            for dbnum in rows.flatten() {
                out.push(dbnum);
            }
        }
        out
    }

    /// 全量导出 `ref0 -> dbnum` 映射（行数 = Σ每库区段数，量级小）。
    pub fn all_ref0_owners(&self) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        let Ok(mut stmt) = self.conn.prepare("SELECT ref0, dbnum FROM ref0_owner") else {
            return out;
        };
        if let Ok(rows) =
            stmt.query_map([], |row| Ok((row.get::<_, u32>(0)?, row.get::<_, u32>(1)?)))
        {
            for r in rows.flatten() {
                out.push(r);
            }
        }
        out
    }

    /// 全量导出 db 文件记录。
    pub fn all_db_files(&self) -> Vec<DbFileRecord> {
        query_all_db_files(&self.conn).unwrap_or_default()
    }

    /// 取某 dbnum 的文件记录。
    pub fn file_by_dbnum(&self, dbnum: u32) -> Option<DbFileRecord> {
        self.conn
            .query_row(
                "SELECT dbnum, db_type, file_name, file_path, project, latest_sesno, fingerprint
                 FROM db_file_index WHERE dbnum = ?1",
                params![dbnum],
                |row| {
                    Ok(DbFileRecord {
                        dbnum: row.get(0)?,
                        db_type: row.get(1)?,
                        file_name: row.get(2)?,
                        file_path: row.get(3)?,
                        project: row.get(4)?,
                        latest_sesno: row.get(5)?,
                        fingerprint: row.get(6)?,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
    }

    /// 索引库内 db 文件总数。
    pub fn db_file_count(&self) -> usize {
        self.conn
            .query_row("SELECT COUNT(*) FROM db_file_index", [], |row| {
                row.get::<_, i64>(0)
            })
            .map(|n| n as usize)
            .unwrap_or(0)
    }
}

/// 文件过期指纹：`{mtime_nanos}:{size}`（对账清单的源文件 hash 缓存也按它失效）。
pub fn file_fingerprint(path: &Path) -> Result<String> {
    let md = std::fs::metadata(path)?;
    let size = md.len();
    let mtime = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Ok(format!("{mtime}:{size}"))
}

/// 不当作本站在用库的路径：备份 / 归档目录，`_old` `_new` `_test` ` copy` 之类的手工副本，
/// 以及中继自己落盘时的中间文件（`.bak.*` 旧版本、`.incoming`、`.cba`、`.tmp`）。
fn inactive_db_path(path: &Path) -> bool {
    if path.components().any(|component| {
        matches!(
            component
                .as_os_str()
                .to_string_lossy()
                .to_ascii_lowercase()
                .as_str(),
            "back" | "backup" | "cbas"
        )
    }) {
        return true;
    }

    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    name.ends_with("_old")
        || name.ends_with("-old")
        || name.ends_with(".old")
        || name.contains("_old.")
        || name.contains("-old.")
        || name.contains(" copy")
        || name.contains("_copy")
        || name.contains("-copy")
        || name.ends_with("_new")
        || name.ends_with("-new")
        || name.ends_with(".new")
        || name.contains("_new.")
        || name.contains("-new.")
        || name.ends_with("_test")
        || name.ends_with("-test")
        || name.ends_with(".test")
        || name.contains("_test.")
        || name.contains("-test.")
        || name.contains(".bak.")
        || name.ends_with(".bak")
        || name.ends_with(".incoming")
        || name.ends_with(".cba")
        || name.ends_with(".tmp")
}

fn db_candidate_rank(path: &Path) -> (u8, usize, String) {
    let parent = path
        .parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let parent_rank = if parent.ends_with("000") { 0 } else { 1 };
    let depth = path.components().count();
    (
        parent_rank,
        usize::MAX.saturating_sub(depth),
        path.to_string_lossy().to_string(),
    )
}

/// 一个 db 文件头里中继要的东西。
#[derive(Debug, Clone)]
struct DbProbe {
    dbnum: u32,
    db_type: String,
    latest_sesno: u32,
    /// 区段号（ref0），主区段在前。
    extent_ref0s: Vec<u32>,
}

enum Probe {
    Db(DbProbe),
    /// e3d-io 认不出（不是 db 文件）。
    NotADb(String),
    /// 读不了（I/O 错误、被独占锁住）。
    Unreadable(String),
}

fn probe_db_file(path: &Path) -> Probe {
    let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        e3d_io::ReadOnlyEngine::open(path)
    }));
    match opened {
        Ok(Ok(engine)) => {
            let descriptor = engine.descriptor();
            if descriptor.db_mark == 0 {
                return Probe::NotADb("库号为 0".to_string());
            }
            Probe::Db(DbProbe {
                dbnum: descriptor.db_mark,
                db_type: descriptor.db_type_name().unwrap_or_default(),
                latest_sesno: engine.session().sesno,
                extent_ref0s: engine
                    .file_info()
                    .extent_refs(descriptor)
                    .into_iter()
                    .filter(|&ref0| ref0 != 0)
                    .collect(),
            })
        }
        Ok(Err(error)) => {
            // 读到文件尾（比头里声称的页还短）说明不是库；其余 I/O 错误（被锁、权限）下一轮再试
            let transient = match &error {
                e3d_io::E3dReaderError::Io { source, .. }
                | e3d_io::E3dReaderError::Page(e3d_io::error::PageIoError::Io { source, .. }) => {
                    source.kind() != std::io::ErrorKind::UnexpectedEof
                }
                _ => false,
            };
            if transient {
                Probe::Unreadable(error.to_string())
            } else {
                Probe::NotADb(error.to_string())
            }
        }
        Err(_) => Probe::Unreadable("e3d-io 打开时 panic".to_string()),
    }
}

type ProbeCache = HashMap<PathBuf, (String, Option<DbProbe>)>;

/// 每个文件最近一次探测：`路径 → (指纹, 结果)`，结果 `None` = 不是 db。
fn probe_cache() -> &'static Mutex<ProbeCache> {
    static CACHE: OnceLock<Mutex<ProbeCache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// 扫描一组 `(project_name, root_path)`，写入索引库。
///
/// - `force=false`：指纹没变的文件沿用上次的探测结果；库号对应的路径与指纹也没变就不写库。
/// - `force=true`：每个文件重新打开、每条记录重写。
///
/// 同一个库号出现在多个文件里（手工拷贝）时只登记一份：`…000` 目录下、层级浅的优先。
pub fn prescan_roots(store: &DbIndexStore, roots: &[(String, PathBuf)], force: bool) -> ScanReport {
    let mut report = ScanReport::default();
    let mut candidates: Vec<(String, PathBuf, String, DbProbe)> = Vec::new();
    let mut walked: HashSet<PathBuf> = HashSet::new();
    let mut cache = probe_cache().lock().unwrap_or_else(|poisoned| poisoned.into_inner());

    for (project, root) in roots {
        if !root.exists() {
            report
                .errors
                .push(format!("工程根不存在: {}", root.display()));
            continue;
        }
        for entry in walkdir::WalkDir::new(root)
            .max_depth(8)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() || inactive_db_path(entry.path()) {
                continue;
            }
            let path = entry.path().to_path_buf();
            let Ok(fingerprint) = file_fingerprint(&path) else {
                continue;
            };
            walked.insert(path.clone());
            let cached = cache
                .get(&path)
                .filter(|(stored, _)| !force && *stored == fingerprint)
                .map(|(_, probe)| probe.clone());
            let probe = match cached {
                Some(probe) => probe,
                None => match probe_db_file(&path) {
                    Probe::Db(db) => {
                        cache.insert(path.clone(), (fingerprint.clone(), Some(db.clone())));
                        Some(db)
                    }
                    Probe::NotADb(reason) => {
                        if matches!(cache.get(&path), Some((_, Some(_)))) {
                            // 上一版还是库：多半是 E3D 正写到一半，不记住，下一轮再看
                            report
                                .errors
                                .push(format!("{}: 暂时打不开（{reason}）", path.display()));
                        } else {
                            cache.insert(path.clone(), (fingerprint.clone(), None));
                        }
                        None
                    }
                    Probe::Unreadable(reason) => {
                        report.errors.push(format!("{}: {reason}", path.display()));
                        None
                    }
                },
            };
            if let Some(db) = probe {
                candidates.push((project.clone(), path, fingerprint, db));
            }
        }
    }
    cache.retain(|path, _| walked.contains(path));
    drop(cache);

    candidates.sort_by_key(|(_, path, _, db)| (db.dbnum, db_candidate_rank(path)));
    let mut seen_dbnums = BTreeSet::new();
    for (project, path, fingerprint, db) in candidates {
        if !seen_dbnums.insert(db.dbnum) {
            continue;
        }
        let file_path = path.to_string_lossy().to_string();
        if !force
            && let Some(stored) = store.file_by_dbnum(db.dbnum)
            && stored.fingerprint == fingerprint
            && stored.file_path == file_path
        {
            report.skipped += 1;
            continue;
        }
        let rec = DbFileRecord {
            dbnum: db.dbnum,
            db_type: db.db_type,
            file_name: path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default(),
            file_path,
            project,
            latest_sesno: db.latest_sesno,
            fingerprint,
        };
        if let Err(error) = store.upsert_db_file(&rec) {
            report.errors.push(format!("{}: {error:#}", path.display()));
            continue;
        }
        match store.replace_ref0_owners(rec.dbnum, &rec.file_name, &db.extent_ref0s) {
            Ok(()) => report.ref0_total += db.extent_ref0s.len(),
            // 同一份库拷贝出来改了库号：区段与原库重复，唯一索引拒收；按库号找文件不受影响
            Err(error) => log::debug!("db_index {}: 区段归属没记上: {error:#}", path.display()),
        }
        report.scanned += 1;
    }

    report.db_files = store.db_file_count();
    report
}

/// 本站 db 文件的内存索引：文件名 → 路径、路径 → 库号。激活时按 `db_file_index` 填，中继每轮轮询合并一次，
/// 收包落下的新文件当场登记。只增不删：文件被删了，后续消息 / 清单仍按原路径把它落回来。
#[derive(Debug, Default)]
pub struct LocalFileIndex {
    paths: RwLock<HashMap<String, PathBuf>>,
    dbnums: RwLock<HashMap<PathBuf, u32>>,
}

impl LocalFileIndex {
    pub fn from_records(records: &[DbFileRecord]) -> Self {
        let index = Self::default();
        index.merge_records(records);
        index
    }

    pub fn merge_records(&self, records: &[DbFileRecord]) {
        for record in records {
            self.insert(&record.file_name, Path::new(&record.file_path), Some(record.dbnum));
        }
    }

    pub fn insert(&self, file_name: &str, path: &Path, dbnum: Option<u32>) {
        write_lock(&self.paths).insert(file_name.to_string(), path.to_path_buf());
        if let Some(dbnum) = dbnum {
            write_lock(&self.dbnums).insert(path.to_path_buf(), dbnum);
        }
    }

    pub fn path_of(&self, file_name: &str) -> Option<PathBuf> {
        read_lock(&self.paths).get(file_name).cloned()
    }

    pub fn dbnum_of(&self, path: &Path) -> Option<u32> {
        read_lock(&self.dbnums).get(path).copied()
    }

    /// 文件名 → 路径（按文件名排序）。
    pub fn snapshot(&self) -> BTreeMap<String, PathBuf> {
        read_lock(&self.paths)
            .iter()
            .map(|(name, path)| (name.clone(), path.clone()))
            .collect()
    }

    pub fn len(&self) -> usize {
        read_lock(&self.paths).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn read_lock<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write_lock<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn query_all_db_files(conn: &Connection) -> rusqlite::Result<Vec<DbFileRecord>> {
    let mut stmt = conn.prepare(
        "SELECT dbnum, db_type, file_name, file_path, project, latest_sesno, fingerprint
         FROM db_file_index",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(DbFileRecord {
            dbnum: row.get(0)?,
            db_type: row.get(1)?,
            file_name: row.get(2)?,
            file_path: row.get(3)?,
            project: row.get(4)?,
            latest_sesno: row.get(5)?,
            fingerprint: row.get(6)?,
        })
    })?;
    rows.collect()
}

/// 只读读取 `db_file_index`；文件或表不存在时不建库，返回 `None`。
pub fn read_all_db_files_ro(sqlite_path: &Path) -> Option<Vec<DbFileRecord>> {
    let conn = super::ledger::open_ro_if_exists(sqlite_path)?;
    if !super::ledger::table_exists(&conn, "db_file_index") {
        return None;
    }
    query_all_db_files(&conn).ok()
}

pub async fn load_all_db_files_ro(sqlite_path: PathBuf) -> Option<Vec<DbFileRecord>> {
    tokio::task::spawn_blocking(move || read_all_db_files_ro(&sqlite_path))
        .await
        .ok()
        .flatten()
}

/// 读 `paths.sqlite` 里的 `db_file_index`，装进内存索引。文件还不在就给空索引，不另建库。
pub fn load_file_index(paths: &RelayPaths) -> Result<LocalFileIndex> {
    let Some(records) = read_all_db_files_ro(&paths.sqlite) else {
        return Ok(LocalFileIndex::default());
    };
    Ok(LocalFileIndex::from_records(&records))
}

/// 按调用方给的工程根刷一遍文件索引，写入 `paths.sqlite`（与台账同一个文件）。
/// `force=true` 时每个文件重新打开。
///
/// 放在阻塞线程池里跑：walkdir + 逐个文件读头是同步 IO。
pub async fn rebuild_file_index(
    paths: &RelayPaths,
    roots: &[(String, PathBuf)],
    force: bool,
) -> anyhow::Result<ScanReport> {
    let sqlite = paths.sqlite.clone();
    let roots = roots.to_vec();
    let report = tokio::task::spawn_blocking(move || -> anyhow::Result<ScanReport> {
        let store = DbIndexStore::open(&sqlite)?;
        let report = prescan_roots(&store, &roots, force);
        if report.scanned > 0 || !report.errors.is_empty() {
            log::info!(
                "db_index 文件索引: scanned={} skipped={} db_files={} errors={} → {}{}",
                report.scanned,
                report.skipped,
                report.db_files,
                report.errors.len(),
                sqlite.display(),
                report
                    .errors
                    .first()
                    .map(|e| format!("；首条错误: {e}"))
                    .unwrap_or_default()
            );
        }
        Ok(report)
    })
    .await
    .context("db_index 文件索引任务异常退出")??;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("relay.sqlite");
        let store = DbIndexStore::open(&path).unwrap();

        store
            .upsert_db_file(&DbFileRecord {
                dbnum: 17496,
                db_type: "DESI".to_string(),
                file_name: "aps250132_0001".to_string(),
                file_path: "/x/aps250132_0001".to_string(),
                project: "AvevaPlantSample".to_string(),
                latest_sesno: 12,
                fingerprint: "111:222".to_string(),
            })
            .unwrap();
        // 同一 ref0 传入两次，验证 (dbnum, ref0) 主键去重。
        store
            .replace_ref0_owners(17496, "aps250132_0001", &[2013286676, 100, 100])
            .unwrap();

        assert_eq!(store.dbnum_by_ref0(2013286676), Some(17496));
        assert_eq!(store.dbnum_by_ref0(100), Some(17496));
        assert_eq!(store.dbnum_by_ref0(999), None);
        assert_eq!(store.resolve_dbnums(&[2013286676, 100, 999]), vec![17496]);
        assert_eq!(store.dbnums_by_type("desi"), vec![17496]);
        assert_eq!(store.fingerprint_of(17496).as_deref(), Some("111:222"));
        assert_eq!(store.db_file_count(), 1);

        // dbnum -> 去重后的 ref0 列表（升序），以及随存的 dbfile。
        assert_eq!(store.ref0s_by_dbnum(17496), vec![100, 2013286676]);
        assert_eq!(store.dbfile_of(17496).as_deref(), Some("aps250132_0001"));

        // 覆盖式更新 ref0（迁移/删除场景）。
        store
            .replace_ref0_owners(17496, "aps250132_0001", &[2013286676])
            .unwrap();
        assert_eq!(store.dbnum_by_ref0(100), None);
        assert_eq!(store.dbnum_by_ref0(2013286676), Some(17496));
        assert_eq!(store.ref0s_by_dbnum(17496), vec![2013286676]);

        // 同一 ref0 归到另一个 dbnum 是真冲突：整个事务回滚，原归属不变、新 dbnum 一条都不落。
        let conflict = store.replace_ref0_owners(17497, "aps250133_0001", &[7, 2013286676]);
        assert!(conflict.is_err(), "跨 dbnum 的 ref0 冲突必须报错");
        assert_eq!(store.dbnum_by_ref0(2013286676), Some(17496));
        assert_eq!(store.dbnum_by_ref0(7), None);
        assert!(store.ref0s_by_dbnum(17497).is_empty());
    }

    /// 工程目录里头部字节凑巧像库号的文本文件（`.bat` / `.xml` / 无扩展名配置）不是库，也不算错误。
    #[test]
    fn scan_ignores_text_files_without_errors() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("SCB");
        std::fs::create_dir_all(root.join("scbdflts")).unwrap();
        std::fs::write(root.join("custom_evars.bat"), "@echo off\r\nset SCB000=%~dp0scb000\r\n").unwrap();
        std::fs::write(
            root.join("scbdflts").join("TemplateSpecialPageConfig.xml"),
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<Config/>\n",
        )
        .unwrap();
        std::fs::write(root.join("scbdflts").join("baseEngineeringData"), "Engineering data\n").unwrap();
        std::fs::write(root.join("empty_0001"), b"").unwrap();

        let store = DbIndexStore::open(dir.path().join("relay.sqlite")).unwrap();
        let roots = vec![("SCB".to_string(), root)];
        let first = prescan_roots(&store, &roots, false);
        assert_eq!(first.db_files, 0);
        assert!(first.errors.is_empty(), "{:?}", first.errors);

        // 第二轮：指纹没变，全部按缓存跳过，依旧无错
        let second = prescan_roots(&store, &roots, false);
        assert_eq!((second.scanned, second.db_files), (0, 0));
        assert!(second.errors.is_empty(), "{:?}", second.errors);
    }

    #[test]
    fn relay_intermediate_files_are_inactive() {
        for name in [
            "scb6000_0001.bak.s33",
            "scb6000_0001.bak.1762500000",
            "scb6000_0001.bak",
            "scb6000_0001.incoming",
            "scb6000_0001.s33.cba",
            "scb6000_0001.cba.tmp",
            "scb6000_0001_old",
        ] {
            assert!(inactive_db_path(&Path::new("SCB").join("scb000").join(name)), "{name}");
        }
        assert!(inactive_db_path(Path::new("SCB/back/scb6000_0001")));
        assert!(!inactive_db_path(Path::new("SCB/scb000/scb6000_0001")));
    }

    #[test]
    fn local_file_index_merges_and_maps() {
        let record = |dbnum: u32, name: &str| DbFileRecord {
            dbnum,
            db_type: "DESI".to_string(),
            file_name: name.to_string(),
            file_path: format!("/p/scb000/{name}"),
            project: "SCB".to_string(),
            latest_sesno: 1,
            fingerprint: "1:1".to_string(),
        };
        let index = LocalFileIndex::from_records(&[record(6000, "scb6000_0001")]);
        assert_eq!(index.len(), 1);
        assert_eq!(index.path_of("scb6000_0001"), Some(PathBuf::from("/p/scb000/scb6000_0001")));
        assert_eq!(index.dbnum_of(Path::new("/p/scb000/scb6000_0001")), Some(6000));

        // 收包落下的新文件当场登记；合并不删已有项
        index.insert("scb6004_0001", Path::new("/p/scb000/scb6004_0001"), Some(6004));
        index.merge_records(&[record(6001, "scb6001_0001")]);
        assert_eq!(
            index.snapshot().keys().cloned().collect::<Vec<_>>(),
            vec!["scb6000_0001", "scb6001_0001", "scb6004_0001"]
        );
        assert_eq!(index.dbnum_of(Path::new("/p/scb000/scb6004_0001")), Some(6004));
        assert_eq!(index.path_of("nope"), None);
    }

    #[test]
    fn load_file_index_reads_the_relay_sqlite() {
        let dir = tempfile::tempdir().unwrap();
        let paths = super::super::paths::RelayPaths::under(dir.path());
        paths.ensure_dirs().unwrap();
        assert_eq!(load_file_index(&paths).unwrap().len(), 0);
        {
            let store = DbIndexStore::open(&paths.sqlite).unwrap();
            store
                .upsert_db_file(&DbFileRecord {
                    dbnum: 6000,
                    db_type: "DESI".into(),
                    file_name: "scb6000_0001".into(),
                    file_path: "/p/scb6000_0001".into(),
                    project: "SCB".into(),
                    latest_sesno: 4,
                    fingerprint: "9:9".into(),
                })
                .unwrap();
        }
        let index = load_file_index(&paths).unwrap();
        assert_eq!(index.len(), 1);
        assert_eq!(index.dbnum_of(Path::new("/p/scb6000_0001")), Some(6000));
    }
}
