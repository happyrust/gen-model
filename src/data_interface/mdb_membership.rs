//! Which databases an MDB declares, resolved from the SYS database file.
//!
//! An MDB's `CURD` is the authoritative list, and it reaches across projects:
//! `AvevaMarineSample /ALL` declares six Dictionary databases, four of which
//! live under `AvevaCatalogue` and `SCB`. Picking dictionaries by scanning a
//! project directory gets this wrong in both directions at once — the first
//! attempt at it here missed two that `/ALL` declares and included one it does
//! not — and neither mistake reports anything. A UDA whose dictionary was left
//! out reads exactly like a UDA with no value.
//!
//! A `CURD` entry is not always a `DB`: E3D lets it be a `DBSET`, which
//! `openMDB` unfolds through `DBL.DBF` / `DBSTL.DBSTF` before opening anything
//! (core.dll `CURRFU`). [`expand_curd_dbsets`] does the same here, so a set
//! declared in ADMIN is not read as one declaration with no `DBNO`.
//!
//! SYS PROJ is a character vector (ACP / SCB / APS), not an integer flag.
//! An empty vector selects the declaring project. Never substitute another
//! project merely because it contains a file with the same dbnum.
//!
//! For the configured MDB, [`crate::data_interface::update_scope::UpdateScope`]
//! reads the membership registered here (ADR-085): the execution scope and the
//! Dictionary set come from one SYS declaration. This reads the file, so it is
//! available during initialization — before anything has been synced — which is
//! the point at which the Dictionary set has to be known. The registered copy is
//! rebuilt only by [`rebind`]: at startup, after a SYST batch lands (the
//! declaration is re-read first), and after a share remount.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use aios_core::RefU64;
use aios_core::options::DbOption;
use aios_core::types::named_attvalue::NamedAttrValue;
use anyhow::Context;

/// The `STYP` a Dictionary database carries in the SYS record.
///
/// Not `aios_core`'s `DBType::DICT`, which is 6 and matches nothing in the AMS
/// SYS database: every dictionary `/ALL` declares reads 8. `DESI = 1` does
/// agree, which is why `UpdateScope` has never tripped over this — a query
/// asking for 6 would come back empty rather than wrong, and read as "this
/// MDB declares no dictionaries".
pub const DICT_STYP: i64 = 8;
pub const DESI_STYP: i64 = 1;
/// Isometric element database.  It participates in the source model exactly
/// like DESI; CATA remains catalogue-only and is deliberately excluded.
pub const ISOD_STYP: i64 = 6;
/// Catalogue database（`styp_name` 的 2）。
pub const CATA_STYP: i64 = 2;

/// SYST 库（dbno 8191）的 WORL：`24575/3`——`24575 = 8191 | 0x4000`，系统元素落在第 2 个 extent，
/// 不是元素库那种 `primary_extent_ref / 0`。E3D 2.1 + 3.1 全部 14 个 `*sys` 库实测同一位置（2026-09-12）。
pub const SYS_WORLD: e3d_io::RefNo = e3d_io::RefNo::new(24575, 3);
/// SYST 库的 MDB 世界 `MDBW`（名 `/*M`）：`24575/7`，owner 是 [`SYS_WORLD`]，每个 MDB 元素都是它的直接成员。
pub const SYS_MDB_WORLD: e3d_io::RefNo = e3d_io::RefNo::new(24575, 7);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdbDatabase {
    pub dbnum: u32,
    pub styp: i64,
    /// Legacy display field: length of PROJ, never a project identifier.
    pub proj: i64,
    /// Exact SYS PROJ character vector. None means the declaring project.
    pub declared_project_code: Option<String>,
    /// The SYS element's name, e.g. `*MASTER/DICT`.
    pub name: String,
    /// `None` when the declaration names a database with no file under any
    /// configured project directory. Kept rather than dropped: a declared
    /// database that is not on disk is a deployment problem worth seeing.
    pub path: Option<PathBuf>,
    /// Which project `path` came out of.
    pub project: Option<String>,
    /// The other files carrying this dbnum: layers this project's own
    /// extract family put underneath (ADR-028), plus whatever another project
    /// numbers the same. A dbnum is unique inside a project only, so losing
    /// these silently is how a declaration binds to a foreign file unnoticed.
    pub shadowed: Vec<PathBuf>,
}

impl MdbDatabase {
    /// Detect a declaration/path mismatch without reducing PROJ to a flag.
    pub fn off_declared_project(&self, declaring_project: &str) -> bool {
        let Some(project) = self.project.as_deref() else {
            return false;
        };
        match self.declared_project_code.as_deref() {
            None => !project
                .trim()
                .eq_ignore_ascii_case(declaring_project.trim()),
            Some(code) => !self
                .path
                .as_ref()
                .and_then(|path| path.file_name())
                .and_then(|name| name.to_str())
                .and_then(crate::data_interface::extract_family::parse_extract_file_name)
                .is_some_and(|file| file.prefix.eq_ignore_ascii_case(code)),
        }
    }
}

/// 一个 CURD 声明元素（SYS 侧 `TYPE=DB`）上取到的写权限证据。
///
/// E3D 声明面上没有显式「可写」位：`ACCESSDB` 只在收窄过访问的库上落值
/// （样本项目 AMS 的声明面上整列缺席是常态），`LREFO` 标 reference-only
/// 声明。裁决按会话默认——声明进 MDB 的库默认可写，除非证据收窄它；
/// 读不到声明面的库根本产不出 `DbAccess`，上游按不可读 fail-closed。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DbAccess {
    /// `ACCESSDB` 原文（`Read`/`Update`/`Multiwrite`，旧库可能 `Controlled`）。
    /// 缺席是常态——不等于只读。
    pub access: Option<String>,
    /// `LREFO`——reference-only 声明。
    pub reference_only: bool,
    /// `CLAI` 声明面 claim 模式原文。只留证据，不参与裁决——claim 是会话
    /// 动态状态，不是文件面事实。
    pub claim: Option<String>,
}

impl DbAccess {
    /// E3D 会话默认：声明进 MDB 的库可写，除非 `ACCESSDB=Read` 或 `LREFO`
    /// 收窄。`ACCESSDB` 其余枚举值（`Update`/`Multiwrite`/`Controlled`）均可写。
    pub fn writable(&self) -> bool {
        if self.reference_only {
            return false;
        }
        match self.access.as_deref().map(str::trim) {
            Some(access) => !access.eq_ignore_ascii_case("read"),
            None => true,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct MdbMembership {
    mdb: String,
    project: String,
    /// In `CURD` order. Order decides which definition wins a duplicated
    /// `UKEY`, so it is preserved rather than sorted.
    databases: Vec<MdbDatabase>,
    /// 各 CURD 声明元素上取到的写权限证据（dbnum → [`DbAccess`]）。
    /// 缺席键 = 声明面没留证据，消费方按会话默认可写。
    access: BTreeMap<u32, DbAccess>,
    /// `extra_element_dbnums` 补充成员（ADR-095），已绑到文件、STYP 按文件头定。与 `databases`
    /// 分开放：声明口径（预览、缺件告警、`UpdateScope::declared_desi`）只看 CURD，模型面才合并两者。
    extras: Vec<MdbDatabase>,
    /// Things that went wrong while resolving this list and that a person
    /// should see. They deliberately do not live only in `log::warn!`: the
    /// sandbox and plenty of deployments run `enable_log = false`, the logger
    /// is then never initialised, and not one of those lines ever appears.
    problems: Vec<String>,
    /// CURD 里**没能落成成员**的声明数：`DB` 元素不在索引里、属性读不出、`DBNO` 解不出，或者 DBSET 展开时
    /// 跳过了成员 / 可能少库（[`CurdExpansion::lost`]）。非零 = `databases` 不是 MDB 的全部成员，见
    /// [`Self::declaration_complete`]。
    undecoded: usize,
}

impl MdbMembership {
    #[cfg(test)]
    pub(crate) fn test_with_databases(
        project: &str,
        mdb: &str,
        databases: Vec<MdbDatabase>,
    ) -> Self {
        Self {
            mdb: mdb.into(),
            project: project.into(),
            databases,
            extras: Vec::new(),
            access: BTreeMap::new(),
            problems: Vec::new(),
            undecoded: 0,
        }
    }

    /// 测试用：声明里有 `undecoded` 条没能落成成员（清单不全）。
    #[cfg(test)]
    pub(crate) fn test_with_undecoded(mut self, undecoded: usize) -> Self {
        self.undecoded = undecoded;
        self
    }

    /// `databases` 是不是 MDB 声明的**全部**成员。
    ///
    /// `false` = 声明里有条目没能落成成员（那几条只在 `[SYS 解析]` 的日志行里点了名），清单可能少库。
    /// 这时「某个库号不在清单里」不等于「它不是 MDB 的成员」——拿不全的清单去判，会把读不出声明的库
    /// 误当成 MDB 之外。消费者：模型生成判断引用是不是指到了 MDB 之外
    /// （`e3d_model_service::mdb_member_dbnums`）。
    pub fn declaration_complete(&self) -> bool {
        self.undecoded == 0
    }

    pub fn mdb(&self) -> &str {
        &self.mdb
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    pub fn databases(&self) -> &[MdbDatabase] {
        &self.databases
    }

    pub fn problems(&self) -> &[String] {
        &self.problems
    }

    /// `extra_element_dbnums` 补充成员（ADR-095），按配置序。
    pub fn extra_databases(&self) -> &[MdbDatabase] {
        &self.extras
    }

    /// 模型面的成员：CURD 声明在前，补充成员在后。
    pub fn model_databases(&self) -> impl Iterator<Item = &MdbDatabase> {
        self.databases.iter().chain(self.extras.iter())
    }

    /// 该库 CURD 声明元素上的写权限证据。`None` = 声明面没留证据（或测试
    /// 构造没喂）——按 E3D 会话默认可写；要 fail-closed 的消费方自己裁决。
    pub fn access_of(&self, dbnum: u32) -> Option<&DbAccess> {
        self.access.get(&dbnum)
    }

    pub fn of_type(&self, styp: i64) -> impl Iterator<Item = &MdbDatabase> {
        self.databases.iter().filter(move |db| db.styp == styp)
    }

    pub fn element_databases(&self) -> impl Iterator<Item = &MdbDatabase> {
        self.databases
            .iter()
            .filter(|db| matches!(db.styp, DESI_STYP | ISOD_STYP))
    }

    /// Declared Dictionary databases that exist on disk, in `CURD` order —
    /// the list a UDA catalog should be built from.
    pub fn dictionary_paths(&self) -> Vec<PathBuf> {
        self.of_type(DICT_STYP)
            .filter_map(|db| db.path.clone())
            .collect()
    }

    pub fn counts_by_type(&self) -> BTreeMap<i64, usize> {
        let mut out = BTreeMap::new();
        for db in &self.databases {
            *out.entry(db.styp).or_default() += 1;
        }
        out
    }

    /// Declared databases with no file under any configured project directory.
    pub fn unresolved(&self) -> impl Iterator<Item = &MdbDatabase> {
        self.databases.iter().filter(|db| db.path.is_none())
    }

    /// MDB 声明了、搜索根里却没有文件的 DESI `(dbnum, 名字)`，按声明序。
    ///
    /// 一个缺席的文件里可能有房间或面板——它**不是**一个空库，所以要按号点名而不是当成
    /// 「声明为空」。消费者是常驻房间模型（ADR-073 D8）：按有的文件建、把这份清单带到
    /// `/health.room_build.resident.missing_dbnums` 与启动横幅、生命周期记 `Degraded`。
    /// 此前这里是 `require_design_files()`——缺一个就整份 Err，之后每个任务的全部根判死。
    pub(crate) fn missing_design_files(&self) -> Vec<(u32, String)> {
        self.unresolved()
            .filter(|db| db.styp == DESI_STYP)
            .map(|db| (db.dbnum, db.name.clone()))
            .collect()
    }
}

fn report_sys_info(message: &str) {
    log::info!("{message}");
    println!("{message}");
}

fn report_sys_error(message: &str) {
    log::error!("{message}");
    eprintln!("{message}");
}

/// e3d-io 探针读到的版本证据，压成 `{field=… raw_value=… raw_text=… session_page=…}`。
///
/// 探针不给版本结论——目前没有任何库字段被证明能分开 2.1 与 3.1（e3d-io
/// docs/evidence/2026-09-11-e3d-database-version.md）。SYS 库本身不是 COMM，
/// 通常只会给到 `field=none` 与会话页号：这一行的价值在于「e3d-io 能按已知页身份
/// 打开它」，读不出来才是异常。
fn sys_version_evidence_summary(evidence: &e3d_io::DatabaseVersionEvidence) -> String {
    format!(
        "{{field={} raw_value={:?} raw_text={:?} session_page={:?}}}",
        evidence.source.field_name(),
        evidence.raw_value,
        evidence.raw_text,
        evidence.session_page
    )
}

fn sys_basic_info_message(
    sys: &Path,
    header: &crate::data_interface::db_file_header::DbFileHeader,
    selected_schema: &str,
    version_evidence: &str,
) -> String {
    let saved_at = header
        .latest_session
        .rfc3339()
        .unwrap_or_else(|| "unknown".to_string());
    format!(
        "[SYS 解析] 基本信息: file={} bytes={} dbnum={} db_type={} latest_sesno={} \
         latest_ses_pgno={} session_pgno={} previous_session_pgno={:?} end_pgno={} \
         index_root_pgno={} saved_at={} user={:?} comment={:?} selected_schema={} \
         version_evidence={}",
        sys.display(),
        header.file_size,
        header.dbnum,
        header.db_type,
        header.latest_sesno(),
        header.latest_ses_pgno,
        header.latest_session.pgno,
        header.latest_session.previous_pgno,
        header.latest_session.end_pgno,
        header.latest_session.index_root_pgno,
        saved_at,
        header.latest_session.user,
        header.latest_session.comment,
        selected_schema,
        version_evidence
    )
}

/// SYS 文件头与版本证据拼成的「基本信息」行。读不出只记 stderr、给 `None`：声明读不读得出以 e3d-io 为准，
/// 这一行只是诊断。
fn sys_basic_info_line(sys: &Path, selected_schema: &str) -> Option<String> {
    let header = match crate::data_interface::db_file_header::DbFileHeader::read(sys) {
        Ok(header) => header,
        Err(error) => {
            report_sys_error(&format!(
                "[SYS 解析] 基本信息读取失败（仅诊断，不影响解析）: file={} reason={error:#}",
                sys.display()
            ));
            return None;
        }
    };
    let version_evidence = match e3d_io::database_version_evidence(sys) {
        Ok(evidence) => sys_version_evidence_summary(&evidence),
        Err(error) => {
            report_sys_error(&format!(
                "[SYS 解析] 二进制版本证据读取失败（仅诊断，不影响解析）: file={} reason={error}",
                sys.display()
            ));
            "unavailable".to_string()
        }
    };
    Some(sys_basic_info_message(
        sys,
        &header,
        selected_schema,
        &version_evidence,
    ))
}

fn sys_metadata_index_message(sys: &Path, files: &[e3d_io::mdb::MetadataFile]) -> String {
    let inventory = files
        .iter()
        .map(|file| format!("{}:{}@{}", file.dbno, file.db_type, file.file.display()))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "[SYS 解析] 同目录元数据库索引: source={} entries={} files=[{inventory}]",
        sys.display(),
        files.len()
    )
}

fn mdb_lookup_message(sys: &Path, mdb: &str, named_matches: usize) -> String {
    format!(
        "[SYS 解析] MDB 查找完成: file={} mdb={mdb} named_matches={named_matches}",
        sys.display()
    )
}

fn mdb_candidate_message(sys: &Path, mdb: &str, root: RefU64, curd_entries: usize) -> String {
    format!(
        "[SYS 解析] MDB 候选读取成功: file={} mdb={mdb} root={}/{} curd_entries={curd_entries}",
        sys.display(),
        root.get_0(),
        root.get_1()
    )
}

fn mdb_parse_summary_message(
    sys: &Path,
    mdb: &str,
    root: RefU64,
    curd_entries: usize,
    decoded_databases: usize,
    skipped_databases: usize,
    counts_by_styp: &BTreeMap<i64, usize>,
) -> String {
    format!(
        "[SYS 解析] MDB 解析成功: file={} mdb={} root={}/{} curd_entries={} \
         decoded_databases={} skipped_databases={} styp={counts_by_styp:?}",
        sys.display(),
        mdb,
        root.get_0(),
        root.get_1(),
        curd_entries,
        decoded_databases,
        skipped_databases
    )
}

fn named_attr_value_kind(value: &NamedAttrValue) -> &'static str {
    match value {
        NamedAttrValue::InvalidType => "InvalidType",
        NamedAttrValue::IntegerType(_) => "IntegerType",
        NamedAttrValue::StringType(_) => "StringType",
        NamedAttrValue::F32Type(_) => "F32Type",
        NamedAttrValue::F32VecType(_) => "F32VecType",
        NamedAttrValue::Vec3Type(_) => "Vec3Type",
        NamedAttrValue::StringArrayType(_) => "StringArrayType",
        NamedAttrValue::BoolArrayType(_) => "BoolArrayType",
        NamedAttrValue::IntArrayType(_) => "IntArrayType",
        NamedAttrValue::BoolType(_) => "BoolType",
        NamedAttrValue::ElementType(_) => "ElementType",
        NamedAttrValue::WordType(_) => "WordType",
        NamedAttrValue::RefU64Type(_) => "RefU64Type",
        NamedAttrValue::RefU64Array(_) => "RefU64Array",
        NamedAttrValue::LongType(_) => "LongType",
        NamedAttrValue::RefnoEnumType(_) => "RefnoEnumType",
    }
}

/// Read `<project>`'s SYS database and resolve `mdb`'s declaration.
///
/// Which projects the declared files may come from is the MDB closure
/// (ADR-078): the declaration is read once (cached by
/// [`crate::data_interface::mdb_closure::declaration`]), every declared
/// project code is located in the configured search roots, and only then is
/// each declaration bound to a file inside its own project's directories.
pub fn resolve(db_option: &DbOption, project: &str, mdb: &str) -> anyhow::Result<MdbMembership> {
    // 绑定前的远程 IO 各打边界：闭包定位（搜索根重扫 + 主项目 SYS 首读，见
    // `mdb_closure::resolve`/`reload_declaration` 内的行）与后面的目录枚举。
    // 远程盘上这三段每一段都能卡——只给 bind_declared 打行的话，
    // 前一段静默照旧看不出停在哪（2026-10-15 JEU 现场的教训）。
    let closure_started = Instant::now();
    report_sys_info(&format!(
        "[mdb-bind] 闭包定位开始: project={project} mdb={mdb}"
    ));
    let closure = crate::data_interface::mdb_closure::resolve_for(db_option);
    let plan = closure.watch_dir_plan();
    report_sys_info(&format!(
        "[mdb-bind] 闭包定位完成: project={project} mdb={mdb} projects={} dirs={} elapsed_ms={}",
        plan.projects.len(),
        plan.dirs().len(),
        closure_started.elapsed().as_millis()
    ));
    let own_dirs = own_db_dirs(&plan, project)?;
    // Kept per project rather than flattened into one directory list: a dbnum
    // is unique inside a project only, so "which file" cannot be answered
    // before "which project".
    let projects: Vec<(String, Vec<PathBuf>)> = plan
        .projects
        .iter()
        .filter(|entry| !entry.db_dirs.is_empty())
        .map(|entry| (entry.project.clone(), entry.db_dirs.clone()))
        .collect();
    let declaration = crate::data_interface::mdb_closure::declaration(&own_dirs, project, mdb)?;
    let extra = if aios_core::helper::to_e3d_name(mdb)
        == aios_core::helper::to_e3d_name(&db_option.mdb_name)
    {
        crate::options::extra_element_dbnums()
    } else {
        Vec::new()
    };
    // 补充成员与声明一起绑：目录只枚举一遍，选主规则也是同一套。
    let declared_len = declaration.databases.len();
    let mut to_bind = declaration.databases.clone();
    to_bind.extend(extra_member_declarations(&declaration.databases, &extra));
    let bound = bind_declared_files(&to_bind, &declaration.file_numbers, &projects, project)?;
    let mut databases = bound.databases;
    let (extras, extra_problems) = admit_extra_members(databases.split_off(declared_len), |path| {
        crate::data_interface::db_file_header::DbFileHeader::read(path)
            .map(|header| (header.dbnum, header.db_type))
    });
    let mut problems = declaration.problems.clone();
    problems.extend(bound.problems);
    problems.extend(extra_problems);
    for db in databases.iter().filter(|db| db.path.is_none()) {
        let reason = db
            .declared_project_code
            .as_deref()
            .and_then(|code| {
                closure
                    .unresolved
                    .iter()
                    .find(|unresolved| unresolved.code.eq_ignore_ascii_case(code))
                    .map(|unresolved| unresolved.reason.clone())
            })
            .unwrap_or_else(|| "项目目录已定位，但里面没有这个 dbnum 的文件".to_string());
        problems.push(format!(
            "MDB {}: dbnum={} ({}) 属于项目 {}，没有绑定到文件：{reason}；不拿别的项目里同号的文件顶替",
            declaration.mdb,
            db.dbnum,
            db.name,
            db.declared_project_code.as_deref().unwrap_or(project)
        ));
    }
    Ok(MdbMembership {
        mdb: declaration.mdb.clone(),
        project: project.to_string(),
        databases,
        extras,
        access: declaration.access.clone(),
        problems,
        undecoded: declaration.undecoded,
    })
}

/// `extra_element_dbnums` 里 CURD 没声明的库，做成待绑定的声明：项目码留空（= 声明项目），
/// STYP 暂记 0，绑定后由 [`admit_extra_members`] 按文件头定。已声明的号跳过——只增不减。
fn extra_member_declarations(declared: &[MdbDatabase], extra: &[u32]) -> Vec<MdbDatabase> {
    extra
        .iter()
        .filter(|dbnum| !declared.iter().any(|db| db.dbnum == **dbnum))
        .map(|&dbnum| MdbDatabase {
            dbnum,
            styp: 0,
            proj: 0,
            declared_project_code: None,
            name: format!("extra_element_dbnums/{dbnum}"),
            path: None,
            project: None,
            shadowed: Vec::new(),
        })
        .collect()
}

/// 绑定后的补充成员按文件头收下：收 DESI / ISOD，以及它们引用、MDB 却没声明的 CATA
///（251095 的管件 SPRE 指向 251049 /SP_LO），库号必须对得上。没文件、读不动、类型不对的
/// 各记一条问题，不进成员——补充名单写错了要能被看见，而不是静默少一个库。
fn admit_extra_members(
    bound: Vec<MdbDatabase>,
    mut header: impl FnMut(&Path) -> anyhow::Result<(i32, String)>,
) -> (Vec<MdbDatabase>, Vec<String>) {
    let mut admitted = Vec::new();
    let mut problems = Vec::new();
    for mut db in bound {
        let Some(path) = db.path.clone() else {
            problems.push(format!(
                "extra_element_dbnums 的 dbnum {} 在声明项目的库目录里没有文件，不进成员",
                db.dbnum
            ));
            continue;
        };
        match header(&path) {
            Ok((dbnum, db_type)) if dbnum == db.dbnum as i32 => {
                db.styp = match db_type.to_ascii_uppercase().as_str() {
                    "DESI" => DESI_STYP,
                    "ISOD" => ISOD_STYP,
                    "CATA" => CATA_STYP,
                    other => {
                        problems.push(format!(
                            "extra_element_dbnums 的 dbnum {} 是 {other} 库（{}），只收 DESI / ISOD / CATA，不进成员",
                            db.dbnum,
                            path.display()
                        ));
                        continue;
                    }
                };
                admitted.push(db);
            }
            Ok((dbnum, _)) => problems.push(format!(
                "extra_element_dbnums 的 dbnum {} 绑到的 {} 文件头写的是 dbnum {dbnum}，不进成员",
                db.dbnum,
                path.display()
            )),
            Err(error) => problems.push(format!(
                "extra_element_dbnums 的 dbnum {} 读不动文件头（{}）：{error:#}，不进成员",
                db.dbnum,
                path.display()
            )),
        }
    }
    (admitted, problems)
}

/// `project`'s own database directories in `plan` — where its SYS file lives.
/// Empty is an error rather than an empty answer: there is no SYS to read.
fn own_db_dirs(
    plan: &crate::data_interface::project_paths::WatchDirPlan,
    project: &str,
) -> anyhow::Result<Vec<PathBuf>> {
    let own_dirs: Vec<PathBuf> = plan
        .projects
        .iter()
        .filter(|entry| entry.project == project)
        .flat_map(|entry| entry.db_dirs.iter().cloned())
        .collect();
    if own_dirs.is_empty() {
        anyhow::bail!(
            "项目 {project} 没有解析出任何库目录，无从读取它的 SYS 库；监控目录解析：{}",
            plan.problems().join(" / ")
        );
    }
    Ok(own_dirs)
}

/// A declaration read from SYS with nothing bound yet: every entry's `path` /
/// `project` / `shadowed` is empty. The MDB closure only needs the project
/// codes; binding happens in [`resolve`] once the closure has located the
/// project directories.
pub struct UnboundDeclaration {
    pub sys: PathBuf,
    pub databases: Vec<MdbDatabase>,
    /// 各声明元素上取到的写权限证据（dbnum → [`DbAccess`]），随声明一起走
    /// 到 [`MdbMembership::access_of`]。绑定只换文件归属，不换声明语义。
    pub access: BTreeMap<u32, DbAccess>,
    pub problems: Vec<String>,
    /// CURD 里没能落成 `databases` 一员的声明数：解不出库号的 `DB`，加上 DBSET 展开时跳过的成员 /
    /// 可能少的库。随声明一路带到 [`MdbMembership::declaration_complete`]。
    pub undecoded: usize,
    /// 文件号与库号不同的库：库号 → 文件号（`FINO`）。库文件名里的数是文件号，绑定用它。
    pub file_numbers: BTreeMap<u32, u32>,
}

/// Find the SYS file among `own_dirs` that declares `mdb` and read the
/// declaration without binding files. The error on a miss lists every MDB
/// name the SYS files do declare, so a misspelled `mdb_name` is diagnosable.
pub(crate) fn read_unbound_declaration(
    own_dirs: &[PathBuf],
    project: &str,
    mdb: &str,
) -> anyhow::Result<UnboundDeclaration> {
    let wanted = format!("/{}", mdb.trim_start_matches('/'));
    let mut tried = Vec::new();
    let mut candidate_names = BTreeSet::new();
    let mut candidate_scan_errors = Vec::new();
    let mut declaration_errors = Vec::new();
    let mut problems = Vec::new();
    for sys in sys_candidates(own_dirs) {
        tried.push(sys.display().to_string());
        match read_declaration(&sys, project, &wanted) {
            Ok(Some((databases, expansion_problems, access, undecoded, file_numbers))) => {
                problems.extend(expansion_problems);
                return Ok(UnboundDeclaration {
                    sys,
                    databases,
                    access,
                    problems,
                    undecoded,
                    file_numbers,
                });
            }
            Ok(None) => {
                match read_mdb_candidate_names(&sys) {
                    Ok(names) => candidate_names.extend(names),
                    Err(error) => {
                        candidate_scan_errors.push(format!("{}：{error:#}", sys.display()))
                    }
                }
                continue;
            }
            Err(error) => {
                let detail = format!(
                    "[SYS 解析] 解析失败: file={} project={} mdb={} reason={error:#}",
                    sys.display(),
                    project,
                    wanted
                );
                report_sys_error(&detail);
                log::warn!("读取 {} 失败，继续找下一个：{error:#}", sys.display());
                problems.push(format!("读取 {} 失败，已跳过：{error:#}", sys.display()));
                declaration_errors.push(format!("{}：{error:#}", sys.display()));
            }
        }
    }
    let candidates = if candidate_names.is_empty() {
        "（没有解析到任何 MDB 名称）".to_string()
    } else {
        candidate_names
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("、")
    };
    let scan_errors = if candidate_scan_errors.is_empty() {
        String::new()
    } else {
        format!("\n候选名称扫描失败：{}", candidate_scan_errors.join(" / "))
    };
    let parse_errors = if declaration_errors.is_empty() {
        String::new()
    } else {
        format!("\nSYS 解析失败：{}", declaration_errors.join(" / "))
    };
    let message = format!(
        "在项目 {project} 的 SYS 库里找不到名为 {wanted} 的 MDB。\n\
         MDB 候选名称（{} 个）：{candidates}\n\
         已尝试 SYS 库：{}{}{}",
        candidate_names.len(),
        if tried.is_empty() {
            "（没有找到任何 SYS 库文件）".to_string()
        } else {
            tried.join(" / ")
        },
        scan_errors,
        parse_errors
    );
    println!("[warn] {message}");
    anyhow::bail!(message)
}

/// `bind_declared` 的产物：绑定完的清单 + 目录枚举期的问题。
///
/// 目录枚举失败不走错误返回——那个目录缺席而已，其余目录照常绑定；但「读不动」
/// 与「里面没有」在下游都长成「声明了没文件」，所以失败必须以 problems 的形式进
/// membership，跟声明解析问题同一个出口。
pub(crate) struct BindOutcome {
    pub databases: Vec<MdbDatabase>,
    pub problems: Vec<String>,
    /// 实际枚举过的目录数（`DirInventory` 全程的磁盘触点）：「每目录一次」的
    /// 结构性断言钉在它上面。
    pub dirs_scanned: usize,
    /// 收到的文件条目总数，进完成行的体量证据。
    pub entries: usize,
}

/// Bind an unbound declaration to files: each entry is looked up only inside
/// the project its `PROJ` names (`None` = `declaring`), through
/// [`locate_declared`]. Entries whose project has no directory in `projects`
/// stay unbound (`path: None`) and are reported by the caller; a same-numbered
/// file in another project is never substituted.
///
/// 磁盘触点集中在开头的 `DirInventory::from_dirs`：每个项目目录各枚举**一次**，
/// 之后几百条声明全部在内存索引上定位。曾经这里是逐声明 `read_dir` + 逐文件
/// `is_file()`——共享盘上是几百次全枚举加几十万次 stat 往返，SMB 半死时单次调用
/// 无超时可无限阻塞（2026-10-15 现场：JEU /ALL 480 库，UNC 根，启动静默于此）。
pub(crate) fn bind_declared(
    databases: &[MdbDatabase],
    projects: &[(String, Vec<PathBuf>)],
    declaring: &str,
) -> anyhow::Result<BindOutcome> {
    bind_declared_files(databases, &BTreeMap::new(), projects, declaring)
}

/// [`bind_declared`]，另给文件号与库号不同的那些库（[`UnboundDeclaration::file_numbers`]）。
///
/// 绑定在 e3d-io 里做（[`e3d_io::mdb::MdbBinding::bind_located`]）：每个库目录限时枚举一次；文件名里的数按
/// 文件号认；候选文件的页 0 自报的库号不是声明的库号就不绑，只进影子。
pub(crate) fn bind_declared_files(
    databases: &[MdbDatabase],
    file_numbers: &BTreeMap<u32, u32>,
    projects: &[(String, Vec<PathBuf>)],
    declaring: &str,
) -> anyhow::Result<BindOutcome> {
    let started = Instant::now();
    report_sys_info(&format!(
        "[mdb-bind] 成员绑定开始: declaring={declaring} declarations={} projects={} dirs={}",
        databases.len(),
        projects.len(),
        projects.iter().map(|(_, dirs)| dirs.len()).sum::<usize>()
    ));
    let declared: Vec<e3d_io::mdb::DeclaredDb> = databases
        .iter()
        .enumerate()
        .map(|(curd_index, db)| e3d_io::mdb::DeclaredDb {
            curd_index,
            element: e3d_io::RefNo::new(0, 0),
            via: None,
            dbno: db.dbnum,
            file_number: file_numbers.get(&db.dbnum).copied().unwrap_or(db.dbnum),
            styp: Some(db.styp),
            project_code: db.declared_project_code.clone(),
            name: db.name.clone(),
            access: e3d_io::mdb::DbAccess::default(),
        })
        .collect();
    let located: Vec<e3d_io::mdb::BoundProject> = projects
        .iter()
        .map(|(project, dirs)| e3d_io::mdb::BoundProject {
            code: project.clone(),
            db_dirs: dirs.clone(),
        })
        .collect();
    // 逐目录先打「开始」、再打结论：远程盘上 `read_dir` 真卡死时，只有开始没有完成的那一行指着卡在哪个目录。
    let binding = e3d_io::mdb::MdbBinding::bind_located_observed(
        &declared,
        declaring,
        located,
        true,
        &mut |event| match event {
            e3d_io::mdb::DirScanEvent::Started { project, dir } => report_sys_info(&format!(
                "[mdb-bind] 目录枚举开始: project={project} dir={}",
                dir.display()
            )),
            e3d_io::mdb::DirScanEvent::Finished {
                project,
                dir,
                entries,
                db_files,
                elapsed,
            } => report_sys_info(&format!(
                "[mdb-bind] 目录枚举完成: project={project} dir={} entries={entries} db_files={db_files} elapsed_ms={}",
                dir.display(),
                elapsed.as_millis()
            )),
            e3d_io::mdb::DirScanEvent::Failed {
                project,
                dir,
                reason,
            } => report_sys_error(&format!(
                "[mdb-bind] 库目录 {}（项目 {project}）枚举失败：{reason}",
                dir.display()
            )),
        },
    )
    .with_context(|| format!("绑定项目 {declaring} 的 MDB 声明"))?;
    let bound: Vec<MdbDatabase> = databases
        .iter()
        .zip(&binding.databases)
        .map(|(db, found)| MdbDatabase {
            path: found.path.clone(),
            project: found.project.clone(),
            shadowed: found.shadowed.clone(),
            ..db.clone()
        })
        .collect();
    let unbound = bound.iter().filter(|db| db.path.is_none()).count();
    report_sys_info(&format!(
        "[mdb-bind] 成员绑定完成: declaring={declaring} declarations={} bound={} unbound={unbound} \
         dirs_scanned={} entries={} elapsed_ms={}",
        databases.len(),
        bound.len() - unbound,
        binding.dirs_scanned,
        binding.entries,
        started.elapsed().as_millis()
    ));
    Ok(BindOutcome {
        databases: bound,
        problems: binding.problems,
        dirs_scanned: binding.dirs_scanned,
        entries: binding.entries,
    })
}

/// Files whose name ends in `sys`, which is how E3D names the SYSTEM database
/// (`amssys`, `acpsys`). Sibling `*mis` / `*com` / `*glb` files are not MDB
/// roots; [`SysMetadataResolver`] still indexes them for cross-database refs.
fn sys_candidates(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.to_ascii_lowercase().ends_with("sys"))
            {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Best-effort diagnostic for a misspelled `mdb_name`.
///
/// The normal lookup above asks e3d-io for one exact stored `NAME`. On a miss,
/// scan the same SYS file's Named tier and show every element whose noun is
/// `MDB`, so the error tells the operator what can actually be configured.
/// This deliberately runs only on the error path: a Named scan parses every
/// record in the SYS database.
fn read_mdb_candidate_names(sys: &Path) -> anyhow::Result<Vec<String>> {
    let mut engine = e3d_io::ReadOnlyEngine::open(sys)
        .map_err(|error| anyhow::anyhow!("打开 SYS 库扫描 MDB 候选失败：{error}"))?;
    let rows = engine
        .scan_elements(e3d_io::ScanTier::Named)
        .map_err(|error| anyhow::anyhow!("扫描 SYS 库 Named 档失败：{error}"))?;
    let mdb_noun = e3d_attlib::db1_hash("MDB");
    let mut names = BTreeSet::new();
    let mut skipped = Vec::new();
    for row in rows {
        match row {
            Ok(row) if row.noun_hash == mdb_noun => {
                if let Some(name) = row.name {
                    let name = name.trim();
                    if !name.is_empty() {
                        names.insert(format!("/{}", name.trim_start_matches('/')));
                    }
                }
            }
            Ok(_) => {}
            Err(error) => skipped.push(error.to_string()),
        }
    }
    anyhow::ensure!(
        !names.is_empty() || skipped.is_empty(),
        "扫描中有 {} 条记录无法读取，且未解析出 MDB 名称；首条错误：{}",
        skipped.len(),
        skipped.first().map(String::as_str).unwrap_or_default()
    );
    if !skipped.is_empty() {
        log::warn!(
            "扫描 {} 的 MDB 候选时跳过 {} 条损坏记录；已保留其余候选",
            sys.display(),
            skipped.len()
        );
    }
    Ok(names.into_iter().collect())
}

/// `read_declaration` 的结果：声明的库（都还没绑文件）、要给人看的问题、写权限证据、没能落成成员的声明数，
/// 以及文件号与库号不同的那些库（库号 → 文件号）。
type ReadDeclaration = (
    Vec<MdbDatabase>,
    Vec<String>,
    BTreeMap<u32, DbAccess>,
    usize,
    BTreeMap<u32, u32>,
);

/// 读一个 SYS 库里名为 `wanted` 的 MDB 的声明。实现在 e3d-io（[`e3d_io::mdb::MdbDeclaration`]）：经 `MDBW`
/// 成员表找 MDB、同名取 `CURD` 最长、DBSET 按 `CURRFU` 展开、`PROJ` 读成项目代号。`Ok(None)`：这个 SYS 里
/// 没有这个 MDB，调用方接着试下一个候选。
///
/// 库文件名里的数是文件号（`FINO`，为 0 时等于库号），绑定要用它：TEST 项目 `/工艺` 的 54 个库里有 15 个两者不同。
fn read_declaration(
    sys: &Path,
    project: &str,
    wanted: &str,
) -> anyhow::Result<Option<ReadDeclaration>> {
    let schema = crate::data_interface::direct_store::DirectSchema::shared()
        .with_context(|| format!("为 SYS {} 加载 schema", sys.display()))?;
    let selected_schema = schema
        .version()
        .map(|version| version.id)
        .unwrap_or("explicit-directory");
    let basic_info = sys_basic_info_line(sys, selected_schema);
    let report_basic_info = || {
        if let Some(line) = &basic_info {
            report_sys_info(line);
        }
    };
    let templates = e3d_io::mdb::TemplateDir(schema.template_dir().to_path_buf());
    let read = e3d_io::mdb::MdbDeclaration::read(&templates, sys, wanted).with_context(|| {
        format!(
            "读 SYS {} 里 MDB {wanted} 的声明（项目 {project}）",
            sys.display()
        )
    });
    // 读不出声明也打基本信息：现场靠它看读到的是哪一版 SYS。
    let declaration = match read {
        Ok(Some(declaration)) => declaration,
        Ok(None) => {
            report_basic_info();
            report_sys_info(&mdb_lookup_message(sys, wanted, 0));
            return Ok(None);
        }
        Err(error) => {
            report_basic_info();
            return Err(error);
        }
    };
    let root = RefU64::from_two_nums(declaration.root.word0, declaration.root.word1);
    report_sys_info(&sys_metadata_index_message(
        sys,
        &declaration.metadata_files,
    ));
    report_basic_info();
    report_sys_info(&mdb_lookup_message(sys, wanted, declaration.named_matches));
    report_sys_info(&mdb_candidate_message(
        sys,
        wanted,
        root,
        declaration.curd_entries,
    ));
    let problems: Vec<String> = declaration
        .problems
        .iter()
        .map(|problem| format!("[SYS 解析] file={} mdb={wanted}: {problem}", sys.display()))
        .collect();
    for problem in &problems {
        report_sys_error(problem);
    }
    let mut access = BTreeMap::new();
    let mut file_numbers = BTreeMap::new();
    let mut counts_by_styp: BTreeMap<i64, usize> = BTreeMap::new();
    let mut databases = Vec::with_capacity(declaration.databases.len());
    for declared in &declaration.databases {
        let styp = declared.styp.unwrap_or(-1);
        *counts_by_styp.entry(styp).or_default() += 1;
        if declared.file_number != declared.dbno {
            file_numbers.insert(declared.dbno, declared.file_number);
        }
        access.insert(
            declared.dbno,
            DbAccess {
                access: declared.access.access.clone(),
                reference_only: declared.access.reference_only,
                claim: declared.access.claim.clone(),
            },
        );
        databases.push(MdbDatabase {
            dbnum: declared.dbno,
            styp,
            proj: declared
                .project_code
                .as_ref()
                .map_or(0, |code| code.len() as i64),
            declared_project_code: declared.project_code.clone(),
            name: declared.name.clone(),
            path: None,
            project: None,
            shadowed: Vec::new(),
        });
    }
    report_sys_info(&mdb_parse_summary_message(
        sys,
        wanted,
        root,
        declaration.curd_entries,
        databases.len(),
        declaration.undecoded,
        &counts_by_styp,
    ));
    Ok(Some((
        databases,
        problems,
        access,
        declaration.undecoded,
        file_numbers,
    )))
}

type Cache = Vec<(String, String, Arc<MdbMembership>)>;

fn registry() -> &'static RwLock<Cache> {
    static REGISTRY: std::sync::OnceLock<RwLock<Cache>> = std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(Vec::new()))
}

/// Publish a resolved declaration so callers that are nowhere near
/// initialization can read it. Replaces any earlier entry for the same pair.
pub fn install(membership: MdbMembership) -> Arc<MdbMembership> {
    let shared = Arc::new(membership);
    if let Ok(mut cache) = registry().write() {
        let key = (shared.project.clone(), shared.mdb.clone());
        cache.retain(|(project, mdb, _)| (project.clone(), mdb.clone()) != key);
        cache.push((key.0, key.1, shared.clone()));
    }
    shared
}

/// The membership last bound for this pair — by [`rebind`] at startup, after a
/// SYST batch landed, or after a remount — or `None` if none has been. Deliberately
/// not a lazy resolve: reading a SYS database is not something that should happen
/// behind an innocent-looking getter.
pub fn get(project: &str, mdb: &str) -> Option<Arc<MdbMembership>> {
    let wanted = format!("/{}", mdb.trim_start_matches('/'));
    let cache = registry().read().ok()?;
    cache
        .iter()
        .find(|(known_project, known_mdb, _)| known_project == project && *known_mdb == wanted)
        .map(|(_, _, membership)| membership.clone())
}

/// 这一次为什么要重做**成员绑定**——打在 `mdb_scope` 阶段行的 `reason=` 上（ADR-085 D5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebindReason {
    /// 启动时 `init_mdb` 那一次。
    Startup,
    /// SYST 批次落库后重读了声明（ADR-085 D2）。
    SystRefresh,
    /// 共享盘重挂轮补上了目录（ADR-085 D3）。
    Remount,
    /// 取范围时登记表里没有（`init_mdb` 失败过），现做一次（ADR-085 D1）。
    Fallback,
}

impl RebindReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::SystRefresh => "syst-refresh",
            Self::Remount => "remount",
            Self::Fallback => "fallback",
        }
    }
}

/// 重做一次**成员绑定**并登记（ADR-085）：[`resolve`] → [`install`]，打一行 `mdb_scope` 阶段行。
///
/// 全仓只有这里打那一行：取范围（`UpdateScope::fetch`）只读登记表、不经过这里，所以稳态下它一行不出——
/// 2026-09-29 现场那种「每取一次范围就重扫一遍盘、打一行」正是取范围直接调 [`resolve`] 的结果。
/// 声明本身取 `mdb_closure` 的缓存，这里不重读 SYS；要换声明先走 [`reload_declaration_and_rebind`]。
///
/// 同步 I/O（重扫搜索根、逐库 `read_dir`），async 侧必须放进 `spawn_blocking`。
pub fn rebind(
    db_option: &DbOption,
    project: &str,
    mdb: &str,
    reason: RebindReason,
) -> anyhow::Result<Arc<MdbMembership>> {
    let started = std::time::Instant::now();
    let previous = get(project, mdb);
    let membership = install(resolve(db_option, project, mdb)?);
    println!(
        "{}",
        rebind_phase_line(
            &membership,
            previous.as_deref(),
            reason,
            started.elapsed().as_millis()
        )
    );
    if reason == RebindReason::SystRefresh
        && let Some(notice) =
            retired_element_dbnums_notice(&removed_element_dbnums(&membership, previous.as_deref()))
    {
        println!("{notice}");
    }
    Ok(membership)
}

/// 新声明比旧声明少了的元素库（DESI / ISOD），升序。没有旧登记（首次绑定）时为空。
fn removed_element_dbnums(
    membership: &MdbMembership,
    previous: Option<&MdbMembership>,
) -> Vec<u32> {
    let Some(previous) = previous else {
        return Vec::new();
    };
    let now: BTreeSet<u32> = membership
        .element_databases()
        .map(|database| database.dbnum)
        .collect();
    previous
        .element_databases()
        .map(|database| database.dbnum)
        .filter(|dbnum| !now.contains(dbnum))
        .collect::<BTreeSet<u32>>()
        .into_iter()
        .collect()
}

/// SYST 刷新移出了元素库时的那一行（GitHub #41，ADR-078 追记 2026-09-30）：它们离开本期执行范围，库里的
/// 数据 / 模型面状态与水位行**不自动清**；下次启动在 `/health.startup.reconcile.retired_from_mdb` 点名，
/// 人工出口是整库快删。空列表不出声。
fn retired_element_dbnums_notice(removed: &[u32]) -> Option<String> {
    (!removed.is_empty()).then(|| {
        format!(
            "[mdb-scope] 移出 MDB 的元素库 {removed:?}：离开本期执行范围，库里的数据 / 模型面状态与水位行不自动清\
             （GitHub #41）；下次启动在 /health.startup.reconcile.retired_from_mdb 点名，确认不再需要时先暂停队列，\
             再逐库 DELETE /api/v1/dbnums/{{dbnum}}/data"
        )
    })
}

/// SYST 批次落库后的声明刷新（ADR-085 D2）：先从主项目库目录重读 SYS 里 `mdb` 的声明
/// （[`crate::data_interface::mdb_closure::reload_declaration`]，读成功才替换），再按新声明重做
/// 成员绑定并登记。任何一步失败都原样返回，旧声明与旧登记表不动——调用方把原因写进那一批的回执。
///
/// 同步 I/O，async 侧放进 `spawn_blocking`。
pub fn reload_declaration_and_rebind(
    db_option: &DbOption,
    project: &str,
    mdb: &str,
) -> anyhow::Result<Arc<MdbMembership>> {
    let plan = crate::data_interface::mdb_closure::resolve_for(db_option).watch_dir_plan();
    let own_dirs = own_db_dirs(&plan, project)?;
    let reload_started = Instant::now();
    crate::data_interface::mdb_closure::reload_declaration(&own_dirs, project, mdb)?;
    // 重读与重绑分开报（GitHub #69）：重绑那段的 `[ams-phase]` 阶段行自带 `elapsed_ms=`（[`rebind_phase_line`]），
    // 重读 43 MB 的 SYS 文件这一段此前没有数。
    println!(
        "[SYS 解析] SYST 刷新重读声明 project={project} mdb={mdb} reload_ms={}",
        reload_started.elapsed().as_millis()
    );
    rebind(db_option, project, mdb, RebindReason::SystRefresh)
}

/// `mdb_scope` 阶段行本身（纯函数，单测直接比字符串）。`dbnums` / `unbound` 只数元素库（DESI / ISOD）
/// ——与本期执行范围同一口径；新增 / 移除只在 SYST 刷新时带，别的时刻声明没换，比了也是空。
fn rebind_phase_line(
    membership: &MdbMembership,
    previous: Option<&MdbMembership>,
    reason: RebindReason,
    elapsed_ms: u128,
) -> String {
    let dbnums: BTreeSet<u32> = membership
        .element_databases()
        .map(|database| database.dbnum)
        .collect();
    let unbound = membership
        .element_databases()
        .filter(|database| database.path.is_none())
        .count();
    let mut line = format!(
        "[ams-phase] phase=mdb_scope project={} mdb={} source=sys-file reason={} dbnums={} unbound={unbound}",
        membership.project(),
        membership.mdb(),
        reason.as_str(),
        dbnums.len()
    );
    if reason == RebindReason::SystRefresh {
        let before: BTreeSet<u32> = previous
            .map(|previous| {
                previous
                    .element_databases()
                    .map(|database| database.dbnum)
                    .collect()
            })
            .unwrap_or_default();
        let added: Vec<u32> = dbnums.difference(&before).copied().collect();
        // 与 GitHub #41 那一行点名同一份口径：阶段行的 `removed=` 与「移出 MDB 的元素库」不许各算各的。
        let removed = removed_element_dbnums(membership, previous);
        line.push_str(&format!(" added={added:?} removed={removed:?}"));
    }
    line.push_str(&format!(" elapsed_ms={elapsed_ms}"));
    line
}

/// 读写登记表的用例串成一条跑：登记表是进程级单例，并行的用例会互相覆盖对方装进去的那一份。
#[cfg(test)]
pub(crate) static REGISTRY_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 从登记表里拿掉 `(project, mdb)`——只给用例还原现场用；生产路径只换不删。
#[cfg(test)]
pub(crate) fn uninstall(project: &str, mdb: &str) {
    let wanted = format!("/{}", mdb.trim_start_matches('/'));
    if let Ok(mut cache) = registry().write() {
        cache.retain(|(known_project, known_mdb, _)| {
            !(known_project == project && *known_mdb == wanted)
        });
    }
}

/// 用例结束（含 panic）时把登记表里的 `(project, mdb)` 恢复成用例开始前的样子。
#[cfg(test)]
pub(crate) struct RegistryRestore {
    project: String,
    mdb: String,
    previous: Option<Arc<MdbMembership>>,
}

#[cfg(test)]
impl RegistryRestore {
    pub(crate) fn capture(project: &str, mdb: &str) -> Self {
        Self {
            project: project.to_string(),
            mdb: mdb.to_string(),
            previous: get(project, mdb),
        }
    }
}

#[cfg(test)]
impl Drop for RegistryRestore {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(previous) => {
                install((*previous).clone());
            }
            None => uninstall(&self.project, &self.mdb),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sys_basic_info_log_names_header_and_version_evidence() {
        let header = crate::data_interface::db_file_header::DbFileHeader {
            dbnum: 8191,
            db_type: "SYST".to_string(),
            latest_ses_pgno: 42,
            latest_session: crate::data_interface::db_file_header::SessionStamp {
                sesno: 37,
                pgno: 42,
                previous_pgno: Some(40),
                end_pgno: 43,
                index_root_pgno: 41,
                stamp_words: [0; 5],
                user: "SITE-A".to_string(),
                comment: "SAVEWORK".to_string(),
            },
            file_size: 123_456,
        };

        let evidence = sys_version_evidence_summary(&e3d_io::DatabaseVersionEvidence {
            version: None,
            source: e3d_io::VersionEvidenceSource::Unknown,
            raw_value: None,
            raw_text: None,
            session_page: Some(42),
            database: std::path::PathBuf::from(r"D:\release\9001\project\JEU\JEU000\jeusys"),
        });
        let line = sys_basic_info_message(
            Path::new(r"D:\release\9001\project\JEU\JEU000\jeusys"),
            &header,
            "e3d210",
            &evidence,
        );
        for required in [
            "[SYS 解析] 基本信息",
            r"file=D:\release\9001\project\JEU\JEU000\jeusys",
            "bytes=123456",
            "dbnum=8191",
            "db_type=SYST",
            "latest_sesno=37",
            "latest_ses_pgno=42",
            "session_pgno=42",
            "index_root_pgno=41",
            "selected_schema=e3d210",
            "version_evidence={field=none raw_value=None raw_text=None session_page=Some(42)}",
            "user=\"SITE-A\"",
            "comment=\"SAVEWORK\"",
        ] {
            assert!(line.contains(required), "基本信息缺 {required}: {line}");
        }
        // 探针从不给版本结论，这一行也不得再拿一条已被推翻的规则去比「版本不匹配」。
        let source = include_str!("mdb_membership.rs");
        assert!(
            !source.contains(concat!("e3d_io::", "detect_database_version(")),
            "SYS 解析不得再调 detect_*：e3d-io 2c6f11d 起它一律失败，只会在 stderr 留一行噪音"
        );
        assert!(
            !source.contains(concat!("[SYS 解析] ", "版本不匹配")),
            "「版本不匹配」比的是已被推翻的识别规则，不得再打"
        );
    }

    #[test]
    fn mdb_parse_summary_separates_raw_decoded_and_skipped_members() {
        let line = mdb_parse_summary_message(
            Path::new(r"D:\project\JEU000\jeusys"),
            "/ALL",
            RefU64::from_two_nums(24575, 1308),
            71,
            68,
            3,
            &BTreeMap::from([(DESI_STYP, 29), (DICT_STYP, 6)]),
        );
        for required in [
            "[SYS 解析] MDB 解析成功",
            "mdb=/ALL",
            "root=24575/1308",
            "curd_entries=71",
            "decoded_databases=68",
            "skipped_databases=3",
            "styp={1: 29, 8: 6}",
        ] {
            assert!(line.contains(required), "解析摘要缺 {required}: {line}");
        }
    }

    #[test]
    fn sys_parse_detail_lines_keep_their_format() {
        let sys = Path::new(r"D:\project\JEU000\jeusys");
        let files = [
            e3d_io::mdb::MetadataFile {
                dbno: 8189,
                db_type: "MISC".to_string(),
                file: PathBuf::from(r"D:\project\JEU000\jeumis"),
            },
            e3d_io::mdb::MetadataFile {
                dbno: 8191,
                db_type: "SYST".to_string(),
                file: sys.to_path_buf(),
            },
        ];
        assert_eq!(
            sys_metadata_index_message(sys, &files),
            r"[SYS 解析] 同目录元数据库索引: source=D:\project\JEU000\jeusys entries=2 files=[8189:MISC@D:\project\JEU000\jeumis, 8191:SYST@D:\project\JEU000\jeusys]"
        );
        assert_eq!(
            mdb_lookup_message(sys, "/ALL", 2),
            r"[SYS 解析] MDB 查找完成: file=D:\project\JEU000\jeusys mdb=/ALL named_matches=2"
        );
        assert_eq!(
            mdb_candidate_message(sys, "/ALL", RefU64::from_two_nums(24575, 1308), 71),
            r"[SYS 解析] MDB 候选读取成功: file=D:\project\JEU000\jeusys mdb=/ALL root=24575/1308 curd_entries=71"
        );

        // P4（#493）把 SYS 读取搬进 e3d-io 时，这几行跟旧代码一起没了：读声明要照旧打出来。
        let source = include_str!("mdb_membership.rs");
        let start = source
            .find("\nfn read_declaration(")
            .expect("read_declaration");
        let body = &source[start..];
        let body = &body[..body.find("\n}\n").expect("end of read_declaration")];
        for call in [
            "sys_metadata_index_message(",
            "sys_basic_info_line(",
            "mdb_lookup_message(",
            "mdb_candidate_message(",
            "mdb_parse_summary_message(",
        ] {
            assert!(body.contains(call), "read_declaration 不再调 {call}");
        }
    }

    #[test]
    fn sys_member_parse_failures_keep_the_stage_and_reason() {
        let source = include_str!("mdb_membership.rs");
        assert!(
            !source.contains(concat!(".exists()", ".ok()?"))
                && !source.contains(concat!(".extraction()", ".ok()?")),
            "exists/extraction/conversion 错误不能再被 Option 吞掉"
        );
        for required in [
            "stage=element_lookup",
            "stage=attribute_extract",
            "stage=curd_decode",
            "stage=dbno_decode",
            "reason={error:#}",
            "SYS 关键属性未解码",
            "curd_entries=",
            "skipped_databases=",
        ] {
            assert!(source.contains(required), "SYS 解析失败日志缺少 {required}");
        }
    }

    // ---- extra_element_dbnums 补充成员（ADR-095）----

    #[test]
    fn extra_members_skip_declared_dbnums() {
        let declared = vec![db(8000, DESI_STYP, "*AMS/DESIGN", true)];
        let extra = extra_member_declarations(&declared, &[8000, 251095]);
        assert_eq!(
            extra.iter().map(|db| db.dbnum).collect::<Vec<_>>(),
            vec![251095]
        );
        assert!(extra[0].path.is_none() && extra[0].declared_project_code.is_none());
    }

    #[test]
    fn extra_members_are_typed_by_file_header_and_only_design_or_catalogue_pass() {
        let bound = vec![
            db(251095, 0, "extra", true),
            db(251137, 0, "extra", true),
            db(7000, 0, "extra", true),
            db(5200, 0, "extra", true),
            db(9, 0, "extra", false),
            db(10, 0, "extra", true),
        ];
        let (admitted, problems) = admit_extra_members(bound, |path| {
            let name = path.to_string_lossy();
            Ok(if name.contains("x251095") {
                (251095, "DESI".to_string())
            } else if name.contains("x251137") {
                (251137, "isod".to_string())
            } else if name.contains("x7000") {
                (7000, "CATA".to_string())
            } else if name.contains("x5200") {
                (5200, "PROP".to_string())
            } else {
                (11, "DESI".to_string())
            })
        });
        assert_eq!(
            admitted
                .iter()
                .map(|db| (db.dbnum, db.styp))
                .collect::<Vec<_>>(),
            vec![(251095, DESI_STYP), (251137, ISOD_STYP), (7000, CATA_STYP)]
        );
        assert_eq!(problems.len(), 3, "{problems:#?}");
        assert!(problems.iter().all(|p| p.contains("extra_element_dbnums")));
    }

    #[test]
    fn model_databases_append_extras_after_the_declaration() {
        let mut membership = membership();
        membership.extras = vec![db(251095, DESI_STYP, "extra", true)];
        assert_eq!(membership.databases().len(), 4, "声明口径不含补充成员");
        let dbnums: Vec<u32> = membership.model_databases().map(|db| db.dbnum).collect();
        assert_eq!(dbnums, vec![6002, 8000, 5100, 7323, 251095]);
    }

    fn db(dbnum: u32, styp: i64, name: &str, on_disk: bool) -> MdbDatabase {
        MdbDatabase {
            dbnum,
            styp,
            proj: 0,
            declared_project_code: None,
            name: name.into(),
            path: on_disk.then(|| PathBuf::from(format!("/somewhere/x{dbnum}_0001"))),
            project: on_disk.then(|| "AvevaMarineSample".to_string()),
            shadowed: Vec::new(),
        }
    }

    fn membership() -> MdbMembership {
        MdbMembership {
            mdb: "/ALL".into(),
            project: "AvevaMarineSample".into(),
            databases: vec![
                db(6002, DICT_STYP, "*MASTER/SCBDICT", true),
                db(8000, DESI_STYP, "*AMS/DESIGN", true),
                db(5100, DICT_STYP, "*CNPESTD/DICT", true),
                db(7323, DICT_STYP, "*MASTER/MDSDICT", false),
            ],
            extras: Vec::new(),
            access: BTreeMap::new(),
            problems: Vec::new(),
            undecoded: 0,
        }
    }

    /// 清单全不全只看「有没有声明没能落成成员」：声明了没绑到文件的库（`7323`）照样在清单里，不影响；
    /// 有一条解不出来就不全了——这时不能拿「不在清单里」当「不是 MDB 的成员」。
    #[test]
    fn a_declaration_with_an_undecoded_entry_is_not_complete() {
        let membership = membership();
        assert!(membership.unresolved().any(|db| db.dbnum == 7323));
        assert!(membership.declaration_complete());
        assert!(!membership.test_with_undecoded(1).declaration_complete());
    }

    /// `mdb_scope` 阶段行只数元素库：字典库既不进 `dbnums` 也不进 `unbound`（与本期执行范围同一口径）；
    /// 新增 / 移除只在 SYST 刷新时带（ADR-085 D5）。
    #[test]
    fn the_rebind_line_counts_element_databases_and_diffs_only_on_syst_refresh() {
        let before = MdbMembership::test_with_databases(
            "AvevaMarineSample",
            "/ALL",
            vec![
                db(8000, DESI_STYP, "*AMS/DESIGN", true),
                db(7999, DESI_STYP, "*AMS/OLD", true),
                db(6002, DICT_STYP, "*MASTER/SCBDICT", false),
            ],
        );
        let after = MdbMembership::test_with_databases(
            "AvevaMarineSample",
            "/ALL",
            vec![
                db(8000, DESI_STYP, "*AMS/DESIGN", true),
                db(9001, ISOD_STYP, "*AMS/ISO", false),
                db(6002, DICT_STYP, "*MASTER/SCBDICT", false),
            ],
        );

        let refreshed = rebind_phase_line(&after, Some(&before), RebindReason::SystRefresh, 4120);
        // 拆开写：下一条用例全仓数这一行的字面量，只许生产代码那一处。
        assert_eq!(
            refreshed,
            concat!(
                "[ams-phase] phase=",
                "mdb_scope project=AvevaMarineSample mdb=/ALL source=sys-file ",
                "reason=syst-refresh dbnums=2 unbound=1 added=[9001] removed=[7999] elapsed_ms=4120"
            )
        );

        let remounted = rebind_phase_line(&after, Some(&before), RebindReason::Remount, 7);
        assert!(
            remounted.contains("reason=remount dbnums=2 unbound=1 elapsed_ms=7"),
            "声明没换的时刻不带新增 / 移除: {remounted}"
        );
        let started = rebind_phase_line(&after, None, RebindReason::Startup, 1);
        assert!(
            started.contains("reason=startup") && !started.contains("added="),
            "{started}"
        );
    }

    /// GitHub #41：SYST 刷新把元素库移出声明时单独点名一行、**不自动清**。只数元素库（DESI / ISOD）——字典库
    /// 移出不算；首次绑定（没有旧登记）与声明没少时不出声。
    #[test]
    fn a_syst_refresh_that_drops_element_databases_names_them_and_cleans_nothing() {
        let before = MdbMembership::test_with_databases(
            "AvevaMarineSample",
            "/ALL",
            vec![
                db(8000, DESI_STYP, "*AMS/DESIGN", true),
                db(7999, DESI_STYP, "*AMS/OLD", true),
                db(9002, ISOD_STYP, "*AMS/ISO-OLD", true),
                db(6002, DICT_STYP, "*MASTER/SCBDICT", true),
            ],
        );
        let after = MdbMembership::test_with_databases(
            "AvevaMarineSample",
            "/ALL",
            vec![
                db(8000, DESI_STYP, "*AMS/DESIGN", true),
                db(9001, ISOD_STYP, "*AMS/ISO", false),
            ],
        );

        let removed = removed_element_dbnums(&after, Some(&before));
        assert_eq!(removed, vec![7999, 9002], "字典库 6002 移出不算元素库");
        let notice = retired_element_dbnums_notice(&removed).expect("移出了元素库要出声");
        assert!(
            notice.contains("[7999, 9002]")
                && notice.contains("不自动清")
                && notice.contains("retired_from_mdb")
                && notice.contains("DELETE /api/v1/dbnums/{dbnum}/data"),
            "{notice}"
        );
        let refreshed = rebind_phase_line(&after, Some(&before), RebindReason::SystRefresh, 1);
        assert!(
            refreshed.contains("removed=[7999, 9002]"),
            "阶段行与点名同一份口径: {refreshed}"
        );

        assert!(
            removed_element_dbnums(&after, None).is_empty(),
            "首次绑定没有旧登记，谈不上移出"
        );
        assert!(removed_element_dbnums(&before, Some(&before)).is_empty());
        assert!(retired_element_dbnums_notice(&[]).is_none(), "空列表不出声");
    }

    /// ADR-085 D5：`mdb_scope` 阶段行只记真实的成员绑定，全仓只许 [`rebind_phase_line`] 一处拼它。
    /// 取范围那条路（`UpdateScope::fetch`）再打一次，2026-09-29 那种稳态刷屏就回来了。
    #[test]
    fn the_mdb_scope_phase_line_is_built_only_by_rebind() {
        fn collect(dir: &Path, needle: &str, hits: &mut Vec<PathBuf>) {
            let entries = std::fs::read_dir(dir).expect("read src dir");
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, needle, hits);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap_or_default();
                    hits.extend(text.matches(needle).map(|_| path.clone()));
                }
            }
        }
        // 拆开写：这条用例自己的字面量不许算一处。
        let needle = concat!("phase=", "mdb_scope");
        let mut hits = Vec::new();
        collect(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            needle,
            &mut hits,
        );
        assert_eq!(hits.len(), 1, "只许一处: {hits:?}");
        assert!(
            hits[0].ends_with("mdb_membership.rs"),
            "唯一那一处必须在成员绑定入口里: {hits:?}"
        );
    }

    /// CURD order decides which definition wins a duplicated UKEY, so the
    /// dictionary list must come back in it rather than sorted by number.
    #[test]
    fn dictionary_paths_keep_curd_order_and_skip_what_is_not_on_disk() {
        let paths = membership().dictionary_paths();
        assert_eq!(paths.len(), 2);
        assert!(paths[0].ends_with("x6002_0001"));
        assert!(paths[1].ends_with("x5100_0001"));
    }

    /// A declared database with no file is a deployment problem; dropping it
    /// silently is how it stays one.
    #[test]
    fn a_declared_database_with_no_file_is_reported_not_dropped() {
        let membership = membership();
        let missing: Vec<u32> = membership.unresolved().map(|db| db.dbnum).collect();
        assert_eq!(missing, vec![7323]);
        assert_eq!(membership.databases().len(), 4);
    }

    /// ADR-073 D8：缺文件的 DESI 按号点名给常驻房间模型降级用，不再是一句整份 Err；
    /// 缺字典是另一项检查，权威的空声明也不算缺文件。
    #[test]
    fn missing_design_files_are_named_for_degradation_not_thrown() {
        let mut declaration = membership();
        assert!(
            declaration.missing_design_files().is_empty(),
            "missing dictionary is a separate check"
        );
        declaration
            .databases
            .push(db(9999, DESI_STYP, "*MASTER/MISSING", false));
        assert_eq!(
            declaration.missing_design_files(),
            vec![(9999, "*MASTER/MISSING".to_string())]
        );
        declaration.databases.clear();
        assert!(
            declaration.missing_design_files().is_empty(),
            "authoritative empty declaration differs from a missing file"
        );
    }

    #[test]
    fn counts_are_grouped_by_styp() {
        assert_eq!(
            membership().counts_by_type(),
            BTreeMap::from([(DESI_STYP, 1), (DICT_STYP, 3)])
        );
    }

    #[test]
    fn lookups_normalise_the_leading_slash() {
        install(membership());
        assert!(get("AvevaMarineSample", "ALL").is_some());
        assert!(get("AvevaMarineSample", "/ALL").is_some());
        assert!(get("AvevaMarineSample", "/NOPE").is_none());
        assert!(get("OtherProject", "/ALL").is_none());
    }

    fn dir_with(names: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for name in names {
            std::fs::write(dir.path().join(name), b"").expect("touch");
        }
        dir
    }

    /// 结构性约束：一个项目的库目录在整轮绑定里只枚举一次，声明再多也不重扫。
    /// 2026-10-15 现场：480 个声明 × 每次一整遍 UNC 枚举 + 逐文件 `is_file()`
    /// stat，把 `init_mdb` 拖成几十分钟静默直至假死。
    #[test]
    fn each_directory_is_enumerated_once_for_all_declarations() {
        let own = dir_with(&["ams7000_0001", "ams7355_0001"]);
        let other = dir_with(&["acp7000_0001"]);
        let projects = vec![
            ("Main".to_string(), vec![own.path().to_path_buf()]),
            ("Catalogue".to_string(), vec![other.path().to_path_buf()]),
        ];
        let declared: Vec<MdbDatabase> = (7000..7480)
            .map(|dbnum| MdbDatabase {
                dbnum,
                styp: DESI_STYP,
                proj: 0,
                declared_project_code: None,
                name: format!("*DB{dbnum}"),
                path: None,
                project: None,
                shadowed: Vec::new(),
            })
            .collect();

        let outcome = bind_declared(&declared, &projects, "Main").unwrap();

        assert_eq!(outcome.dirs_scanned, 2, "每个项目目录只枚举一次");
        assert_eq!(outcome.entries, 3, "枚举条目数是目录内容、不是声明数");
        assert_eq!(outcome.databases.len(), 480);
        let bound7000 = &outcome.databases[0];
        assert_eq!(
            bound7000.path.as_deref(),
            Some(own.path().join("ams7000_0001").as_path()),
            "无 PROJ 的声明绑主项目的文件"
        );
        assert_eq!(
            bound7000.shadowed,
            vec![other.path().join("acp7000_0001")],
            "别项目同号文件进 shadowed，不顶替"
        );
        assert!(
            outcome.databases[100].path.is_none(),
            "声明了没文件的库照旧 unbound"
        );
    }

    /// 目录枚举不动不连累其余目录，也不静默：进 `problems`，与「声明了没文件」区分
    /// ——两者在下游都长成「库里没值」，修法完全不同。
    #[test]
    fn an_unreadable_directory_surfaces_as_a_problem_and_the_rest_still_bind() {
        let own = dir_with(&["ams7000_0001"]);
        let missing = tempfile::tempdir()
            .expect("tempdir")
            .path()
            .join("no-such-dir");
        let projects = vec![
            ("Main".to_string(), vec![own.path().to_path_buf()]),
            ("Gone".to_string(), vec![missing.clone()]),
        ];
        let declared = vec![
            MdbDatabase {
                dbnum: 7000,
                styp: DESI_STYP,
                proj: 0,
                declared_project_code: None,
                name: "*MAIN/DESIGN".into(),
                path: None,
                project: None,
                shadowed: Vec::new(),
            },
            MdbDatabase {
                dbnum: 7001,
                styp: DESI_STYP,
                proj: 3,
                declared_project_code: Some("GON".into()),
                name: "*GONE/DESIGN".into(),
                path: None,
                project: None,
                shadowed: Vec::new(),
            },
        ];

        let outcome = bind_declared(&declared, &projects, "Main").unwrap();

        assert_eq!(outcome.dirs_scanned, 1, "只枚举通了主项目目录");
        assert_eq!(outcome.problems.len(), 1, "读不动的目录要留痕");
        assert!(
            outcome.problems[0].contains("no-such-dir"),
            "{:?}",
            outcome.problems
        );
        assert_eq!(
            outcome.databases[0].path.as_deref(),
            Some(own.path().join("ams7000_0001").as_path())
        );
        assert!(
            outcome.databases[1].path.is_none(),
            "目录缺席的项目的声明保持 unbound"
        );
    }

    /// 源码钉：定位层（`locate_declared` + `pick_within_project`）不得再出现任何
    /// 文件系统调用——目录枚举集中在 `DirInventory::from_dirs`/`scan_db_dir` 一处，
    /// 定位只查内存索引。
    #[test]
    fn declaration_locating_never_touches_the_disk() {
        let source = include_str!("mdb_membership.rs");
        let body = source
            .split_once("fn locate_declared(")
            .expect("locate_declared 还在")
            .1
            .split_once("type Cache")
            .expect("定位层收尾在 Cache 之前")
            .0;
        // 只禁调用形态——注释里提到 `read_dir` 字样不算触盘。
        for banned in ["std::fs::", "read_dir(", "is_file(", "is_dir(", "metadata("] {
            assert!(!body.contains(banned), "定位层不得触盘: {banned}");
        }
    }

    fn r(n: u32) -> RefU64 {
        RefU64::from_two_nums(24575, n)
    }

}

/// `extra_element_dbnums` 补充成员的真库门（ADR-095）：只在装了 AMS 的机器上手动跑。
#[cfg(test)]
#[path = "mdb_membership_extra_live_tests.rs"]
mod extra_live_tests;
