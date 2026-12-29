//! DuckDB 1.5.2 C API. Keep the library loaded until all owned handles are closed.
use anyhow::{Context, Result, bail, ensure};
use libloading::Library;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;
use std::ptr::null_mut;

type Handle = *mut c_void;
#[repr(C)]
#[derive(Default)]
struct RawResult {
    columns: u64,
    rows: u64,
    changed: u64,
    data: Handle,
    error: *mut c_char,
    internal: Handle,
}

struct Api {
    open: unsafe extern "C" fn(*const c_char, *mut Handle) -> u32,
    close: unsafe extern "C" fn(*mut Handle),
    connect: unsafe extern "C" fn(Handle, *mut Handle) -> u32,
    disconnect: unsafe extern "C" fn(*mut Handle),
    query: unsafe extern "C" fn(Handle, *const c_char, *mut RawResult) -> u32,
    count: unsafe extern "C" fn(*mut RawResult) -> u64,
    error: unsafe extern "C" fn(*mut RawResult) -> *const c_char,
    value: unsafe extern "C" fn(*mut RawResult, u64, u64) -> *mut c_char,
    free: unsafe extern "C" fn(Handle),
    destroy: unsafe extern "C" fn(*mut RawResult),
    _lib: std::sync::Arc<Library>,
}

impl Api {
    fn load(dir: &Path) -> Result<Self> {
        let name = libloading::library_filename("duckdb");
        let file = dir
            .join(name)
            .canonicalize()
            .context("找不到本机 DuckDB 动态库")?;
        ensure!(file.parent() == Some(dir), "运行库必须位于指定目录内");
        // SAFETY: this is an operator-supplied local runtime, never a path from HTTP.
        // Symbols below match the published duckdb.h of the pinned release.
        unsafe {
            let lib = std::sync::Arc::new(Library::new(&file)?);
            let version =
                lib.get::<unsafe extern "C" fn() -> *const c_char>(b"duckdb_library_version")?;
            ensure!(
                CStr::from_ptr(version()).to_bytes() == b"v1.5.2",
                "历史归档要求 DuckDB 1.5.2"
            );
            // DuckLake installs native Windows TLS destructors that call back
            // into duckdb.dll *after* the last connection has been closed.
            // Keep a single verified module resident, never a database, writer
            // lock or connection. Reject runtime swaps within a running process.
            #[cfg(windows)]
            {
                static RUNTIME: std::sync::OnceLock<(std::path::PathBuf, std::sync::Arc<Library>)> =
                    std::sync::OnceLock::new();
                let (installed, _) = RUNTIME.get_or_init(|| (file.clone(), lib.clone()));
                ensure!(installed == &file, "切换 DuckDB 运行库前请重启服务");
            }
            Ok(Self {
                open: *lib.get(b"duckdb_open")?,
                close: *lib.get(b"duckdb_close")?,
                connect: *lib.get(b"duckdb_connect")?,
                disconnect: *lib.get(b"duckdb_disconnect")?,
                query: *lib.get(b"duckdb_query")?,
                count: *lib.get(b"duckdb_row_count")?,
                error: *lib.get(b"duckdb_result_error")?,
                value: *lib.get(b"duckdb_value_varchar")?,
                free: *lib.get(b"duckdb_free")?,
                destroy: *lib.get(b"duckdb_destroy_result")?,
                _lib: lib,
            })
        }
    }
}

struct Output<'a>(&'a Api, RawResult);
impl Drop for Output<'_> {
    fn drop(&mut self) {
        // SAFETY: duckdb_query initializes a result even on failure.
        unsafe { (self.0.destroy)(&mut self.1) }
    }
}

pub(super) struct Engine {
    api: Api,
    db: Handle,
    conn: Handle,
}
// SAFETY: the connection is exclusively owned and accessed via &mut self.
// The archive serializes operations, including destruction, under one mutex.
unsafe impl Send for Engine {}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: handles are created here, closed once, in dependency order.
        unsafe {
            if !self.conn.is_null() {
                (self.api.disconnect)(&mut self.conn);
            }
            if !self.db.is_null() {
                (self.api.close)(&mut self.db);
            }
        }
    }
}

pub(super) fn literal(v: &str) -> String {
    format!("'{}'", v.replace('\'', "''"))
}
/// Windows canonicalize produces a verbatim path, whereas the DuckLake
/// connection string and file reader require a filesystem path.
pub(super) fn native_path(p: &Path) -> Result<String> {
    let s = p.to_str().context("路径不是 UTF-8")?;
    #[cfg(windows)]
    {
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return Ok(format!("//{}", rest.replace('\\', "/")));
        }
        Ok(s.strip_prefix(r"\\?\").unwrap_or(s).replace('\\', "/"))
    }
    #[cfg(not(windows))]
    {
        Ok(s.to_string())
    }
}
pub(super) fn file_sql(p: &Path) -> Result<String> {
    Ok(literal(&native_path(p)?))
}

impl Engine {
    pub(super) fn open(dir: &Path, root: &Path, read_only: bool) -> Result<Self> {
        let dir = dir.canonicalize()?;
        let ext = dir
            .join("ducklake.duckdb_extension")
            .canonicalize()
            .context("找不到离线 DuckLake 扩展")?;
        ensure!(
            ext.parent() == Some(dir.as_path()),
            "扩展必须位于运行库目录内"
        );
        let mut eng = Self {
            api: Api::load(&dir)?,
            db: null_mut(),
            conn: null_mut(),
        };
        // SAFETY: null path requests a private in-memory DuckDB. The attached
        // DuckLake metadata is separate. On error Drop closes initialized handles.
        unsafe {
            ensure!(
                (eng.api.open)(std::ptr::null(), &mut eng.db) == 0,
                "DuckDB 启动失败"
            );
            ensure!(
                (eng.api.connect)(eng.db, &mut eng.conn) == 0,
                "DuckDB 连接失败"
            );
        }
        let db = root.join("history.ducklake");
        if read_only {
            ensure!(db.is_file(), "历史目录不存在");
        }
        let uri = format!("ducklake:{}", native_path(&db)?);
        let spill = std::env::temp_dir()
            .canonicalize()
            .context("临时目录不可用")?;
        eng.exec(&format!(
            "SET temp_directory={}",
            file_sql(&spill.join(format!("aios-history-{}", super::store::unique())))?
        ))?;
        eng.exec("SET autoinstall_known_extensions=false; SET autoload_known_extensions=false; SET threads=1; SET memory_limit='768MB'; SET preserve_insertion_order=false;")?;
        eng.exec(&format!(
            "LOAD {}; ATTACH {} AS hist {};",
            file_sql(&ext)?,
            literal(&uri),
            if read_only { "(READ_ONLY)" } else { "" }
        ))?;
        Ok(eng)
    }
    fn execute(&mut self, sql: &str, read: bool) -> Result<Vec<String>> {
        let sql = CString::new(sql)?;
        let mut out = Output(&self.api, RawResult::default());
        let f = &self.api;
        // SAFETY: result lifetime and the strings returned by value_varchar
        // follow the DuckDB C API. Only single-column SELECTs use read=true.
        unsafe {
            if (f.query)(self.conn, sql.as_ptr(), &mut out.1) != 0 {
                let p = (f.error)(&mut out.1);
                let message = if p.is_null() {
                    String::from("unknown error")
                } else {
                    CStr::from_ptr(p).to_string_lossy().into_owned()
                };
                bail!(
                    "DuckLake: {}",
                    message.chars().take(400).collect::<String>()
                );
            }
            let mut rows = Vec::new();
            if read {
                for i in 0..(f.count)(&mut out.1) {
                    let p = (f.value)(&mut out.1, 0, i);
                    ensure!(!p.is_null(), "归档查询返回空值");
                    let bytes = CStr::from_ptr(p).to_bytes().to_vec();
                    (f.free)(p.cast());
                    rows.push(String::from_utf8(bytes)?);
                }
            }
            Ok(rows)
        }
    }
    pub(super) fn exec(&mut self, sql: &str) -> Result<()> {
        self.execute(sql, false).map(drop)
    }
    pub(super) fn rows(&mut self, sql: &str) -> Result<Vec<String>> {
        self.execute(sql, true)
    }
    pub(super) fn transaction(&mut self, f: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        self.exec("BEGIN TRANSACTION;")?;
        let r = f(self).and_then(|()| self.exec("COMMIT;"));
        if r.is_err() {
            let _ = self.exec("ROLLBACK;");
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn literals_and_path_quoting() {
        assert_eq!(literal("a'b"), "'a''b'");
        assert_eq!(file_sql(Path::new("ab/c'd")).unwrap(), "'ab/c''d'");
    }
    #[test]
    #[ignore = "requires AIOS_DUCKDB_DIR containing the signed local runtime"]
    fn catalog_commit_rollback_and_reopen() -> Result<()> {
        let runtime = std::env::var_os("AIOS_DUCKDB_DIR").context("AIOS_DUCKDB_DIR")?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test's storage");
        std::fs::create_dir(&path)?;
        {
            let mut e = Engine::open(Path::new(&runtime), &path, false)?;
            e.exec("CREATE TABLE hist.sample (x VARCHAR);")?;
            e.transaction(|db| db.exec("INSERT INTO hist.sample VALUES ('one');"))?;
            assert!(
                e.transaction(|db| {
                    db.exec("INSERT INTO hist.sample VALUES ('two');")?;
                    bail!("test abort")
                })
                .is_err()
            );
        }
        let mut e = Engine::open(Path::new(&runtime), &path, true)?;
        assert_eq!(e.rows("SELECT x FROM hist.sample;")?, ["one"]);
        assert!(e.exec("DELETE FROM hist.sample").is_err());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "AIOS_DUCKDB_DIR"]
    fn ducklake_exits_cleanly_with_process_diagnostics() -> Result<()> {
        const CHILD: &str = "AIOS_TEST_DUCKLAKE_EXIT";
        if std::env::var_os(CHILD).is_some() {
            aios_database::process_diagnostics::install_panic_hook();
            aios_database::process_diagnostics::install_crash_handlers();
            let root = std::env::current_dir()?;
            let bin = super::super::store::runtime()?;
            let mut db = Engine::open(&bin, &root, false)?;
            db.exec(
                "CREATE TABLE hist.exit_probe(i INTEGER); INSERT INTO hist.exit_probe VALUES (1)",
            )?;
            drop(db);
            let mut reopened = Engine::open(&bin, &root, true)?;
            assert_eq!(reopened.rows("SELECT i FROM hist.exit_probe")?, ["1"]);
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let status = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--ignored",
                "ducklake_exits_cleanly_with_process_diagnostics",
                "--test-threads=1",
            ])
            .current_dir(dir.path())
            .env(CHILD, "1")
            .status()?;
        ensure!(status.success(), "DuckLake 子进程退出异常: {status}");
        Ok(())
    }
}
