//! One read-only Design session per attempt, in a disposable project.
//! The real MDB is never passed to the launcher. Even a login can write DBMDAT.
use super::*;
use aios_rvm_check::check::{self, RunInput, RunSpec};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use session::anchor;
use session::{SessionSeal, snapshot};
use std::fs;

#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Object {
    #[serde(default)]
    pub rotation: Option<[f64; 4]>,
    pub name: String,
    pub noun: String,
    pub values: Map<String>,
    pub unavailable: Map<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lists: Option<PublicLists>,
    #[serde(default, skip_serializing_if = "Set::is_empty")]
    pub rejected_udas: Set,
    pub missing: bool,
}
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Truth {
    #[serde(default)]
    pub deletions: Set,
    pub objects: Map<Object>,
    pub rvm: Map<String>,
    pub gaps: Map<String>,
    pub att: String,
    pub source: String,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct PublicLists {
    pub attlist: Set,
    pub udalis: Set,
    pub exact: Map<String>,
}

fn env(key: &str) -> String {
    std::env::var(key).unwrap_or_default()
}
fn spec(project: &str, mdb: &str) -> Result<RunSpec, &'static str> {
    if !cfg!(feature = "rvm_verify") {
        return Err("服务未编译 rvm_verify");
    }
    if !cfg!(windows) {
        return Err("E3D Design TTY 需要 Windows 执行环境");
    }
    let install_dir = env("L3_E3D_INSTALL_DIR");
    let password = env("RVM_CHECK_PASSWORD");
    let username = env("RVM_CHECK_USERNAME");
    if install_dir.is_empty() || username.is_empty() || password.is_empty() {
        return Err("未配置 E3D 安装目录或 TTY 服务账号");
    }
    let projects_dir = env("RVM_INCREMENT_TEMPLATE_DIR");
    if projects_dir.is_empty() {
        return Err("需要配置独立项目模板目录 RVM_INCREMENT_TEMPLATE_DIR");
    }
    let input = RunInput {
        install_dir,
        projects_dir,
        project_name: project.into(),
        e3d_project: env("L3_E3D_PROJECT"),
        username,
        password,
        e3d_mdb: mdb.into(),
        refno: String::new(),
        baseline_dir: None,
    };
    let s = check::prepare_preflight(&input).map_err(|_| "E3D 项目、MDB 或运行参数无效")?;
    if !s.tools.launcher.is_file()
        || !s.install_dir.join("des.exe").is_file()
        || !s.install_dir.join("evars.bat").is_file()
        || (s.tools.launcher.ends_with("run_ams_c_entrymacro.bat")
            && !s
                .tools
                .launcher
                .with_file_name("launch_detached.ps1")
                .is_file())
    {
        return Err("缺少 E3D 启动脚本、des.exe 或 evars.bat");
    }
    if !s.project_dir.join(format!("{}000", s.e3d_project)).is_dir()
        || !s.projects_dir.join(".private-copy.json").is_file()
    {
        return Err("独立项目模板未就绪，缺少项目目录或私有副本标记");
    }
    template_root(&s).map_err(|_| "模板标记、项目名或项目码不一致，或含有外部链接")?;
    Ok(s)
}
pub(super) fn readiness(project: &str, mdb: &str) -> Result<(), &'static str> {
    spec(project, mdb).map(drop)
}

fn plain_entry(p: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(p)?;
    ensure!(!meta.is_symlink(), "模板包含外部链接");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(meta.file_attributes() & 0x400 == 0, "模板包含重解析点");
    }
    Ok(())
}
fn template_root(s: &RunSpec) -> Result<PathBuf> {
    ensure!(
        !s.project_name.is_empty()
            && s.project_name != "."
            && s.project_name != ".."
            && !s.project_name.ends_with(['.', ' '])
            && !s.project_name.contains([
                '"', '%', '!', '&', '^', '|', '<', '>', '\r', '\n', '/', '\\', ':'
            ]),
        "项目目录名无效"
    );
    plain_entry(&s.projects_dir)?;
    plain_entry(&s.project_dir)?;
    let path = s.projects_dir.join(".private-copy.json");
    plain_entry(&path)?;
    let bytes = fs::read(path)?;
    let marker: Value =
        serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))?;
    let original = fs::canonicalize(&s.projects_dir)?;
    ensure!(
        fs::canonicalize(marker["root"].as_str().context("模板未标记")?)? == original
            && marker["project_name"] == s.project_name
            && marker["project_code"]
                .as_str()
                .is_some_and(|x| x.eq_ignore_ascii_case(&s.e3d_project)),
        "模板标记不一致"
    );
    Ok(original)
}

const SPACE: &str = "制作 TTY 副本时临时磁盘空间不足";
const SOURCE: &str = "提交会话、依赖库版本或生成规则已变化，无法准备同版副本";
const TEMPLATE: &str = "项目模板标记无效、路径不独立或包含链接";
const MEMBERS: &str = "MDB 声明或库文件不完整，无法准备同版副本";
const MISSING: &str = "模板未覆盖所有 MDB 库，请核对项目目录和库文件名";
const BINDING: &str = "临时项目目录变量无效、重复或未绑定";
const SNAPSHOT: &str = "无法生成或复核同版会话快照，请检查会话页、索引和文件权限";

fn stage_note(error: &anyhow::Error) -> &'static str {
    if let Some(io) = error.downcast_ref::<std::io::Error>() {
        match io.kind() {
            std::io::ErrorKind::StorageFull => return SPACE,
            std::io::ErrorKind::PermissionDenied => return "制作 TTY 副本时没有文件读写权限",
            _ => {}
        }
    }
    [SPACE, SOURCE, TEMPLATE, MEMBERS, MISSING, BINDING, SNAPSHOT]
        .into_iter()
        .find(|s| *s == error.to_string())
        .unwrap_or("无法制作 TTY 副本，请检查模板文件和临时目录")
}

fn set_dir(evars: &mut String, name: &str, dir: &Path) -> Result<()> {
    let name = name.to_ascii_uppercase();
    let path = dir.to_str().context(BINDING)?;
    ensure!(
        !path.contains(['"', '%', '!', '&', '^', '|', '<', '>', '\r', '\n', '$'])
            && !evars.contains(&format!("set \"{name}=")),
        "{BINDING}"
    );
    evars.push_str(&format!("set \"{name}={path}\\\"\r\n"));
    Ok(())
}

fn private_env(root: &Path) -> Result<String> {
    let mut vars = String::from("@echo off\r\n");
    set_dir(&mut vars, "projects_dir", root)?;
    for (name, folder) in [("AVEVA_DESIGN_USER", "user"), ("AVEVA_DESIGN_WORK", "work")] {
        let dir = root.parent().context(BINDING)?.join(folder);
        fs::create_dir(&dir)?;
        set_dir(&mut vars, name, &dir)?;
        set_dir(
            &mut vars,
            if folder == "user" {
                "PDMSUSER"
            } else {
                "PDMSWK"
            },
            &dir,
        )?;
    }
    Ok(vars)
}

fn bind_database_dir(evars: &mut String, name: &str, dest: &Path) -> Result<()> {
    let Some(code) = name.strip_suffix("000") else {
        return set_dir(evars, name, dest);
    };
    let home = dest.parent().context(BINDING)?;
    set_dir(evars, name, dest)?;
    for key in [
        "PIC", "MAC", "ISO", "MAR", "DWG", "DRG", "DIA", "STE", "TPL", "GCD", "DFLTS", "INFO",
        "PSI", "DATA", "REPORTS",
    ] {
        let folder = match key {
            "DATA" => home.join(format!("{code}dflts")).join("data"),
            "REPORTS" => home.join(format!("{code}info")).join("REPORTS").join(code),
            _ => home.join(format!("{code}{key}")),
        };
        fs::create_dir_all(&folder)?;
        set_dir(evars, &format!("{code}{key}"), &folder)?;
    }
    Ok(())
}

fn template_key(p: &Path) -> Result<Option<String>> {
    let ext = p
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    if matches!(
        ext.as_str(),
        "bat" | "exe" | "cmd" | "ps1" | "lock" | "lck" | "dll" | "mac" | "pml" | "pmlfnc"
    ) {
        return Ok(None);
    }
    let dir = p
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .context(TEMPLATE)?;
    let name = p.file_name().and_then(|s| s.to_str()).context(TEMPLATE)?;
    Ok(Some(format!("{dir}/{name}").to_ascii_lowercase()))
}

type Inputs = Map<(FrozenSource, SessionSeal)>;

// Check the *replacement* sizes, even for templates containing empty MDB
// placeholders. Reject missing and duplicate members before copying gigabytes.
fn project_bytes(template: &Path, inputs: &Inputs) -> Result<u64> {
    let mut matched = Set::new();
    let mut bytes = 0_u64;
    for item in walkdir::WalkDir::new(template)
        .min_depth(1)
        .follow_links(false)
    {
        let item = item.context(TEMPLATE)?;
        plain_entry(item.path()).context(TEMPLATE)?;
        if item.depth() == 1 || !item.file_type().is_file() {
            continue;
        }
        let Some(key) = template_key(item.path())? else {
            continue;
        };
        let size = if let Some((_, seal)) = inputs.get(&key) {
            ensure!(matched.insert(key), "{TEMPLATE}");
            seal.snapshot_len()
        } else {
            item.metadata()?.len()
        };
        bytes = bytes.checked_add(size).context(SPACE)?;
    }
    ensure!(matched.len() == inputs.len(), "{MISSING}");
    Ok(bytes)
}

fn check_space(available: Option<u64>, required: u64) -> Result<()> {
    // Allow room for the driver's work files and the exported RVM. Some UNC
    // shares don't report free space. Handle actual I/O errors there too.
    if let Some(free) = available {
        ensure!(
            free.saturating_sub(required) >= 128 * 1024 * 1024,
            "{SPACE}"
        );
    }
    Ok(())
}

pub(super) fn available_space(path: &Path) -> Option<u64> {
    use sysinfo::{DiskRefreshKind, Disks};
    let disks = Disks::new_with_refreshed_list_specifics(DiskRefreshKind::nothing().with_storage());
    let path = fs::canonicalize(path).ok()?;
    disks
        .list()
        .iter()
        .filter_map(|disk| {
            let mount = fs::canonicalize(disk.mount_point()).ok()?;
            path.starts_with(&mount)
                .then_some((mount.components().count(), disk.available_space()))
        })
        .max_by_key(|(depth, _)| *depth)
        .map(|(_, free)| free)
}

fn copy_template(
    src: &Path,
    dst: &Path,
    inputs: &mut Inputs,
    pins: &mut Vec<(FrozenSource, SessionSeal)>,
    evars: &mut String,
) -> Result<()> {
    plain_entry(src)?;
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let p = entry.path();
        plain_entry(&p)?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("项目目录名无效"))?;
        let dest = dst.join(&name);
        if entry.file_type()?.is_dir() {
            if name.len() > 3
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && name.as_bytes().iter().rev().take(3).all(u8::is_ascii_digit)
            {
                bind_database_dir(evars, &name, &dest)?;
            }
            copy_template(&p, &dest, inputs, pins, evars)?;
        } else if entry.file_type()?.is_file() {
            // Only data/support files. We generate a private evars file, never
            // execute an evars script supplied by a template.
            let Some(key) = template_key(&p)? else {
                continue;
            };
            if let Some((input, seal)) = inputs.remove(&key) {
                snapshot(&input, &dest, Some(&seal)).context(SNAPSHOT)?;
                let copy = FrozenSource::capture(&dest).context(SNAPSHOT)?;
                let seal = SessionSeal::capture(&copy).context(SNAPSHOT)?;
                pins.push((copy, seal));
            } else {
                fs::copy(&p, &dest)?;
            }
        }
    }
    Ok(())
}

fn stage(t: &Ticket, s: &mut RunSpec, root: &Path) -> Result<Vec<(FrozenSource, SessionSeal)>> {
    capture::verify_source(t).context(SOURCE)?;
    let main = FrozenSource::from_commit_token_json(&t.source_token).context(SOURCE)?;
    let original = template_root(s).context(TEMPLATE)?;
    ensure!(
        !fs::canonicalize(main.path())?.starts_with(&original)
            && !fs::canonicalize(root)?.starts_with(&original),
        "{TEMPLATE}"
    );
    let (pins, _, _, _, mdb) =
        crate::model::source_inputs::build_base_mdb_sources(aios_core::get_db_option())
            .context(MEMBERS)?;
    ensure!(
        mdb.declaration_complete() && mdb.model_databases().all(|d| d.path.is_some()),
        "{MEMBERS}"
    );
    let mut inputs = Map::new();
    for file in pins
        .into_iter()
        .map(|p| p.file)
        .chain(mdb.dictionary_paths())
    {
        ensure!(
            !fs::canonicalize(&file)?.starts_with(&original),
            "{TEMPLATE}"
        );
        let key = template_key(&file)?.context(MISSING)?;
        let (input, seal) = if main.matches_path(&file) {
            (main.clone(), t.session_seal.clone())
        } else {
            (capture::pinned_dependency(t, &file).context(SOURCE)?, None)
        };
        let seal = match seal {
            Some(s) => s,
            None => SessionSeal::capture(&input).context(SNAPSHOT)?,
        };
        let entry = (input, seal);
        if let Some((prev, _)) = inputs.insert(key, entry) {
            ensure!(prev.matches_path(&file), "模板库路径有歧义");
        }
    }
    check_space(available_space(root), project_bytes(&original, &inputs)?)?;
    let mut copied = Vec::new();
    let mut evars = private_env(root)?;
    for item in fs::read_dir(&original)? {
        let item = item?;
        plain_entry(&item.path())?;
        if item.file_type()?.is_dir() {
            copy_template(
                &item.path(),
                &root.join(item.file_name()),
                &mut inputs,
                &mut copied,
                &mut evars,
            )?;
        }
    }
    ensure!(
        inputs.is_empty() && copied.iter().any(|(p, _)| p.dbnum() == t.dbnum as i32),
        "{MISSING}"
    );
    ensure!(
        evars
            .to_ascii_uppercase()
            .contains(&format!("\"{}000=", s.e3d_project.to_uppercase())),
        "{BINDING}"
    );
    s.projects_dir = root.to_owned();
    s.project_dir = root.join(&s.project_name);
    s.project_evar = s.project_dir.join(format!("evars{}.bat", s.project_name));
    fs::write(&s.project_evar, evars)?;
    capture::verify_source(t).context(SOURCE)?;
    Ok(copied)
}

fn valid_uda(key: &str) -> bool {
    key.strip_prefix(':').is_some_and(|s| {
        !s.is_empty()
            && s.len() < 128
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    })
}
// Only these literal system attribute names may enter supplemental Q commands.
// An explicit field can be absent from the noun's public ATTLIST.
const SYSTEM_PROBES: &[&str] = &[
    "TYPEX", "NAPP", "UNIPAR", "CACHID", "HDSHAP", "TDSHAP",
];

fn system_probes(body: &mut String, e: &Element) {
    for &key in SYSTEM_PROBES {
        if e.fields.contains_key(key) {
            body.push_str(&format!("$P VERIFY-SYSTEM {key}\n"));
            match key {
                "TYPEX" | "NAPP" => {
                    let expr = if key == "TYPEX" { "TYPEX[1]" } else { "NAPP" };
                    body.push_str(&format!("VAR !vscalar ({expr})\nhandle any\n$P SCALAR-FAILED\nelsehandle none\n$P {key} $!vscalar\nendhandle\n"));
                }
                _ => body.push_str(&format!("Q {key}\n")),
            }
        }
    }
}

fn macro_body(ev: &Evidence, work: &Path) -> Result<(String, Vec<(String, PathBuf)>)> {
    let mut body = String::from("onerror continue\n");
    for (idx, id) in ev
        .delete_witnesses
        .values()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .enumerate()
    {
        let r = aios_rvm_check::e3d_query::validate_refno(id)?;
        body.push_str(&format!(
            "$P WITNESS-{idx}-BEGIN\n={r}\nQ REF\n$P WITNESS-{idx}-END\n"
        ));
    }
    for (idx, (id, e)) in ev.elements.iter().enumerate() {
        let r = aios_rvm_check::e3d_query::validate_refno(id)?;
        body.push_str(&format!("$P VERIFY-{idx}-BEGIN\n!selected = TRUE\n={r}\nhandle any\n!selected = FALSE\n$P VERIFY-UNSELECTED\nelsehandle none\nendhandle\nif (!selected) then\nQ CE\nQ REF\nQ TYPE\n"));
        if !e.deleted {
            if e.fields.contains_key("ORI") {
                body.push_str("$P VERIFY-ROTATION-BEGIN\nQ ORI WRT /*\n$P VERIFY-ROTATION-END\n");
            }
            body.push_str("$P NOUN-ATTLIST-BEGIN\nVAR !attl ATTLIST\nhandle any\n$P ATTLIST-FAILED\nelsehandle none\nDO !a VALUES !attl\n$P ZZA $!a\nQ $!a\nENDDO\nendhandle\n$P NOUN-ATTLIST-END\n");
            if ev.uda_names.get(&e.noun).is_some_and(|names| !names.is_empty()) {
                body.push_str("$P PUBLIC-BEGIN\nQ REF\n!acount = !attl.size()\n$P ATT-COUNT $!acount\nVAR !vul UDALIS\nhandle any\n$P UDAS-FAILED\nelsehandle none\n!ucount = !vul.size()\n$P UDA-COUNT $!ucount\nDO !u VALUES !vul\n$P UDA-NAME $!u\nENDDO\nendhandle\n$P EXACT-BEGIN\nQ ATT\n$P EXACT-END\nQ REF\n$P PUBLIC-END\n");
            }
            system_probes(&mut body, e);
            if let Some(udas) = ev.uda_names.get(&e.noun) {
                for key in udas.iter().filter(|s| valid_uda(s)) {
                    body.push_str(&format!("$P VERIFY-UDA {key}\nQ {key}\n"));
                }
            }
        }
        body.push_str(&format!("endif\n$P VERIFY-{idx}-END\n"));
    }
    let exports: Vec<_> = ev
        .roots
        .iter()
        .filter(|r| ev.elements.get(*r).is_some_and(|e| !e.deleted))
        .enumerate()
        .map(|(idx, id)| (id.clone(), work.join(format!("root-{idx}.rvm"))))
        .collect();
    if !exports.is_empty() {
        body.push_str(&check::export_batch_body(&exports)?)
    }
    Ok((body, exports))
}

fn segment<'a>(log: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let (before, tail) = log.split_once(start)?;
    let (part, after) = tail.split_once(end)?;
    if before.contains(end) || part.contains(start) || after.contains(start) || after.contains(end)
    {
        return None;
    }
    Some(part)
}
fn failed(raw: &str) -> bool {
    let s = raw.trim().to_ascii_lowercase();
    s.contains("error") && s.contains("**")
        || s.starts_with("!!")
        || s.starts_with("(2,")
        || s.starts_with("(46,")
        || s.contains("not valid for")
        || s.contains("not a valid attribute")
}
// Restrict identity checks to the Q CE / REF / TYPE header. ATTLIST can
// legitimately report another Type or Ref field later in the object.
fn unique_ref(header: &str) -> Option<String> {
    let mut lines = header
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("Ref "));
    let value = check::parse_reported_ref(lines.next()?)?;
    if lines.next().is_some() || header.lines().any(failed) {
        return None;
    }
    canonical_ref(&value)
}

// Missing rows, stale arrays and a changed CE cannot establish absence.
fn public_lists(block: &str, id: &str, attlist: Set, rows: usize) -> Option<PublicLists> {
    let (head, rest) = block.split_once("EXACT-BEGIN")?;
    let (att, end) = rest.split_once("EXACT-END")?;
    if rows != attlist.len() || block.lines().any(failed)
        || unique_ref(head).as_deref() != Some(id) || unique_ref(end).as_deref() != Some(id)
        || end.trim().lines().count() != 1 || att.trim().is_empty()
        || att.contains("EXACT-BEGIN") || att.contains("PUBLIC-BEGIN")
    {
        return None;
    }
    let mut lines = head.lines().map(str::trim).filter(|l| !l.is_empty());
    lines.next()?.strip_prefix("Ref ")?;
    if lines.next()?.strip_prefix("ATT-COUNT ")?.trim().parse::<usize>().ok()? != rows {
        return None;
    }
    let count = lines.next()?.strip_prefix("UDA-COUNT ")?.trim().parse::<usize>().ok()?;
    let mut udalis = Set::new();
    for line in lines {
        let name = line.strip_prefix("UDA-NAME ")?.trim().to_ascii_uppercase();
        if !valid_uda(&name) || !udalis.insert(name) {
            return None;
        }
    }
    if count != udalis.len() {
        return None;
    }
    let mut exact = Map::new();
    for line in att.lines().map(str::trim).filter(|l| l.starts_with(':')) {
        let (name, value) = line.split_once(char::is_whitespace)?;
        let key = name.to_ascii_uppercase();
        if !valid_uda(&key) || value.trim().is_empty() || exact.insert(key, value.trim().into()).is_some() {
            return None;
        }
    }
    Some(PublicLists { attlist, udalis, exact })
}

fn object(part: &str, id: &str, deleted: bool) -> Result<Object> {
    let mut out = Object::default();
    let header = part
        .split_once("NOUN-ATTLIST-BEGIN")
        .map_or(part, |(h, _)| h);
    let header = header
        .split_once("VERIFY-ROTATION-BEGIN")
        .map_or(header, |(h, _)| h);
    if header.lines().any(|l| l.trim() == "VERIFY-UNSELECTED") {
        // A handled selection error is not independently proof of absence.
        // The caller additionally verifies the frozen T index and a successful
        // selection within the same DB, or returns an evidence gap.
        ensure!(
            deleted && part.trim() == "VERIFY-UNSELECTED",
            "对象选择结果不唯一"
        );
        out.missing = true;
        return Ok(out);
    }
    ensure!(unique_ref(header).as_deref() == Some(id), "Q REF 身份错误");
    let mut lines = header.lines().map(str::trim).filter(|l| !l.is_empty());
    let ce = lines.next().context("缺少 Q CE")?;
    out.name = if ce.starts_with('/') || ce.contains(" of ") {
        ce.to_string()
    } else {
        ce.split_once(char::is_whitespace)
            .map_or(ce, |(_, name)| name.trim())
            .to_string()
    };
    ensure!(
        !out.name.is_empty() && !out.name.contains(['\r', '\n']) && !failed(ce),
        "无效的 Q CE"
    );
    let mut types = lines.filter_map(|l| l.strip_prefix("Type "));
    out.noun = types.next().context("缺少 Q TYPE")?.trim().to_uppercase();
    ensure!(
        !out.noun.is_empty() && types.next().is_none(),
        "Q TYPE 无效或不唯一"
    );
    if deleted {
        return Ok(out);
    }
    out.rotation = segment(part, "VERIFY-ROTATION-BEGIN", "VERIFY-ROTATION-END")
        .and_then(compare::world_rotation);
    segment(part, "NOUN-ATTLIST-BEGIN", "NOUN-ATTLIST-END").context("ATTLIST 标记不唯一")?;
    let rows = e3d_io::tty::parse_attlist_capture(part).map_err(anyhow::Error::msg)?;
    let tail = part.split_once("NOUN-ATTLIST-END").context("缺少 ATTLIST 结束标记")?.1.trim_start();
    let tail = if let Some(rest) = tail.strip_prefix("PUBLIC-BEGIN") {
        let (block, probes) = rest.split_once("PUBLIC-END").context("公开属性清单截断")?;
        let names = rows.iter().map(|r| r.name.trim().to_ascii_uppercase()).collect();
        out.lists = Some(public_lists(block, id, names, rows.len()).context("公开属性清单不完整")?);
        probes
    } else {
        tail
    };
    for row in rows {
        let key = row.name.trim().to_ascii_uppercase();
        if failed(&row.rendered_value) {
            out.unavailable
                .insert(key, "Design 未能查询 ATTLIST 属性".into());
        } else if out.values.insert(key.clone(), row.rendered_value).is_some() {
            out.unavailable.insert(key, "ATTLIST 返回重复字段".into());
        }
    }
    let mut queried = Set::new();
    let mut blocks = tail.lines().peekable();
    while let Some(marker) = blocks.next() {
        if marker.trim().is_empty() {
            continue;
        }
        let marker = marker
            .trim()
            .strip_prefix("VERIFY-")
            .context("属性补查标记缺失")?;
        let mut block = format!("{marker}\n");
        while blocks
            .peek()
            .is_some_and(|line| !line.trim_start().starts_with("VERIFY-"))
        {
            block.push_str(blocks.next().unwrap());
            block.push('\n');
        }
        let (system, block) = if let Some(block) = block.strip_prefix("SYSTEM ") {
            (true, block)
        } else if let Some(block) = block.strip_prefix("UDA ") {
            (false, block)
        } else {
            anyhow::bail!("未知的属性补查标记");
        };
        let (name, raw) = block.split_once('\n').context("UDA 截断")?;
        let name = name.trim().to_ascii_uppercase();
        let raw = raw.trim();
        if system {
            ensure!(SYSTEM_PROBES.contains(&name.as_str()), "无效的系统属性补查");
            if !queried.insert(name.clone()) {
                out.unavailable
                    .insert(name, "TTY 重复返回系统属性查询段".into());
                continue;
            }
            // Never override a failed/ambiguous ATTLIST row. A redundant Q
            // may be unsupported even if ATTLIST already supplied a value.
            if out.unavailable.contains_key(&name) {
                continue;
            }
            let answer = raw
                .split_once(char::is_whitespace)
                .filter(|(label, value)| {
                    label.eq_ignore_ascii_case(&name)
                        && !value.trim().is_empty()
                        && !raw.lines().any(failed)
                        && !value.contains(['\r', '\n'])
                })
                .map(|(_, value)| value.trim());
            match (out.values.get(&name), answer) {
                (None, Some(value)) => {
                    out.values.insert(name, value.to_owned());
                }
                (Some(old), Some(value)) if old != value => {
                    out.unavailable
                        .insert(name, "ATTLIST 与系统属性补查值不一致".into());
                }
                (None, None) => {
                    let reason = if raw.lines().any(failed) {
                        "Design 拒绝系统属性补查"
                    } else {
                        "系统属性补查未返回唯一同名值"
                    };
                    out.unavailable.insert(name, reason.into());
                }
                _ => {}
            }
            continue;
        }
        ensure!(valid_uda(&name), "无效的 UDA 补查");
        if !queried.insert(name.clone()) {
            out.rejected_udas.remove(&name);
            out.unavailable
                .insert(name, "TTY 重复返回 UDA 查询段".into());
            continue;
        }
        if raw.lines().any(failed) {
            // Do not copy driver diagnostics or project data into the report.
            let diagnostic = raw
                .lines()
                .next()
                .unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_uppercase();
            let expected = format!("(2,204) USER DEFINED ATTRIBUTE {name} NOT VALID FOR ELEMENT");
            let explicit = raw.lines().count() == 1 && (diagnostic == expected
                || diagnostic == format!("{expected} {}", out.noun)
                || diagnostic == format!("{expected} ={id}")
                || diagnostic == format!("{expected} {}", out.name.to_ascii_uppercase()));
            if explicit && !out.values.contains_key(&name) && !out.unavailable.contains_key(&name) {
                out.rejected_udas.insert(name.clone());
            }
            let why = if explicit {
                "Design 明确报告 UDA 不适用于当前对象 (2,204)，请核对 ELEL 和 MDB 字典顺序"
            } else if raw.starts_with("(2,204)") {
                "Design 拒绝 UDA 查询 (2,204)，请核对字典和适用类型"
            } else {
                "Design 未能查询 UDA，请核对字典和读取权限"
            };
            out.unavailable.insert(name, why.into());
            continue;
        }
        let Some((label, value)) = raw.split_once(char::is_whitespace) else {
            out.unavailable.insert(name, "TTY 未返回完整 UDA 值".into());
            continue;
        };
        if value.lines().skip(1).any(|line| line.trim_start().starts_with(':')) {
            out.unavailable.insert(name, "TTY 返回多个 UDA 标签".into());
            continue;
        }
        let value = value.lines().map(str::trim).collect::<Vec<_>>().join(" ");
        // Q :Room can resolve to :Roomfloor even inside the ATTLIST loop.
        let exact = out.lists.as_ref().and_then(|l| l.exact.get(&name));
        let alias = |s: &str| s.split_once(char::is_whitespace).is_some_and(|(label, value)| {
            valid_uda(label) && label.len() > name.len()
                && label.to_ascii_uppercase().starts_with(&name)
                && !value.trim().is_empty() && !value.contains(['\r','\n'])
        });
        if let Some(exact) = exact
            && out.lists.as_ref().is_some_and(|l| l.attlist.contains(&name) && l.udalis.contains(&name))
            && let Some(listed) = out.values.get(&name)
            && (alias(raw) || alias(listed))
            && (!alias(raw) || !alias(listed) || raw.eq_ignore_ascii_case(listed))
            && (alias(raw) || (label.eq_ignore_ascii_case(&name) && value == *exact))
            && (alias(listed) || listed == exact)
            && !out.unavailable.contains_key(&name)
        {
            out.values.insert(name, exact.clone());
        } else if !label.eq_ignore_ascii_case(&name) {
            out.unavailable
                .insert(name, "TTY 返回的 UDA 名称与查询不符".into());
        } else if exact.is_some_and(|v| v != &value) {
            out.unavailable.insert(name, "Q ATT 与 UDA 补查值不一致".into());
        } else if out.values.get(&name).is_some_and(|a| a != &value) {
            out.unavailable
                .insert(name, "ATTLIST 与 UDA 补查值不一致".into());
        } else {
            out.values.insert(name, value);
        }
    }
    Ok(out)
}

pub(super) fn parse(log: &str, ev: &Evidence) -> Truth {
    let mut truth = Truth::default();
    let mut names = Map::<Vec<String>>::new();
    for (idx, (id, e)) in ev.elements.iter().enumerate() {
        let result = segment(
            log,
            &format!("VERIFY-{idx}-BEGIN"),
            &format!("VERIFY-{idx}-END"),
        )
        .and_then(|part| object(part, id, e.deleted).ok());
        if let Some(obj) = result {
            if !obj.missing {
                names.entry(obj.name.clone()).or_default().push(id.clone())
            }
            truth.objects.insert(id.clone(), obj);
        } else {
            truth
                .gaps
                .insert(id.clone(), "TTY 对象段缺失、截断或 RefNo 不匹配".into());
        }
    }
    for (name, ids) in names {
        if ids.len() != 1 {
            for id in ids {
                truth.gaps.insert(id, "ATT 同名对象身份不唯一".into());
            }
        } else {
            let noun = &truth.objects[&ids[0]].noun;
            if !noun.is_empty()
                && noun
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':'))
            {
                truth.att.push_str(&format!(
                    "NEW {name}\nNAME:= ={} &end& TYPE:= {noun}\nEND\n",
                    ids[0]
                ));
            } else {
                truth.gaps.insert(ids[0].clone(), "ATT 对象类型无效".into());
            }
        }
    }
    truth
}

fn verify_deletions(
    log: &str,
    ev: &Evidence,
    truth: &mut Truth,
    source: &FrozenSource,
) -> Result<()> {
    if ev.delete_witnesses.is_empty() {
        return Ok(());
    }
    let mut index = source.open_engine_at_target()?;
    let mut live = Set::new();
    for (idx, id) in ev
        .delete_witnesses
        .values()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .enumerate()
    {
        let reported = segment(
            log,
            &format!("WITNESS-{idx}-BEGIN"),
            &format!("WITNESS-{idx}-END"),
        )
        .and_then(unique_ref);
        if reported.as_ref() == Some(id)
            && index
                .search_index(parse_ref(id).context("祖先标识无效")?)?
                .is_some()
        {
            live.insert(id.clone());
        }
    }
    for (id, witness) in &ev.delete_witnesses {
        if live.contains(witness)
            && truth.objects.get(id).is_some_and(|obj| obj.missing)
            && index
                .search_index(parse_ref(id).context("删除对象标识无效")?)?
                .is_none()
        {
            truth.deletions.insert(id.clone());
        }
    }
    Ok(())
}

// Login can rewrite the existing DBMDAT checksum record. Prove this for
// every appended session, including intermediate sessions whose edits might
// cancel out at the end. Reject structural or unreadable changes.
/// Check each intervening Design session, without modifying the source database.
pub fn login_only(path: &Path, from: u32, to: u32) -> Result<bool> {
    use e3d_io::{
        record::element::ParsedElement,
        session::{ChangeKind, DbView},
    };
    if from >= to {
        return Ok(from == to);
    }
    let mut view = DbView::open(path)?;
    let steps = view.diff_steps(from, to)?;
    ensure!(!steps.is_empty(), "无法确认追加会话");
    for diff in &steps {
        for change in view.changed_elements(diff) {
            let change = change?;
            if !matches!(change.kind, ChangeKind::Modified { .. }) {
                return Ok(false);
            }
            for record in [change.before, change.after] {
                let record = record.context("缺少登录会话记录")?;
                let parsed = ParsedElement::parse(&record.raw_bytes).map_err(anyhow::Error::msg)?;
                if parsed.noun_hash != e3d_attlib::db1_hash("DBMDAT") {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

pub(super) fn export(t: &Ticket, ev: &Evidence) -> Result<Truth, &'static str> {
    let mut spec = spec(&t.project, &t.mdb)?;
    let _guard = check::pipeline_lock();
    let work = tempfile::Builder::new()
        .prefix("rvm-verify-")
        .tempdir()
        .map_err(|_| "TTY 临时目录不可用")?;
    let outcome = export_private(t, ev, &mut spec, work.path());
    // Windows can keep a driver log or a just-closed database open briefly
    // after the Design process exits. TempDir's default drop hides that error.
    if !close_workspace(work) {
        log::warn!("RVM 校核临时副本清理失败，请检查服务临时目录的占用与权限");
    }
    outcome
}

fn close_workspace(work: tempfile::TempDir) -> bool {
    for delay in [0, 100, 300, 900] {
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        match fs::remove_dir_all(work.path()) {
            Ok(()) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => {}
        }
    }
    work.close().is_ok()
}

fn export_private(
    t: &Ticket,
    ev: &Evidence,
    spec: &mut RunSpec,
    work: &Path,
) -> Result<Truth, &'static str> {
    let projects = work.join("projects");
    fs::create_dir(&projects).map_err(|_| "TTY 无法创建独立项目目录")?;
    let pins = stage(t, spec, &projects).map_err(|e| stage_note(&e))?;
    let (body, roots) = macro_body(ev, work).map_err(|_| "生成 TTY 查询失败，存在无效标识")?;
    let proc = check::driver_for(spec)
        .run_source_evidence(work, "increment-verify", &body)
        .map_err(|_| "TTY 启动或运行失败，请检查运行环境和许可证")?;
    if !proc.completed() {
        return Err(if proc.timed_out {
            "TTY 导出超时"
        } else {
            "TTY 登录或导出未完成"
        });
    }
    let launched = proc
        .driver_log
        .lines()
        .find_map(|s| s.trim().strip_prefix("E3D project root:"));
    if !launched.is_some_and(|p| {
        fs::canonicalize(p.trim())
            .ok()
            .is_some_and(|path| fs::canonicalize(&spec.project_dir).ok().as_ref() == Some(&path))
    }) {
        return Err("TTY 打开的项目目录无法核实");
    }
    // A TTY login may append bookkeeping sessions. Check the original anchor
    // and each appended session before accepting the exported geometry.
    let (pin, _) = pins
        .iter()
        .find(|(p, _)| p.dbnum() == t.dbnum as i32 && p.db_type().eq_ignore_ascii_case("DESI"))
        .ok_or("导出设计库缺失")?;
    for (pin, seal) in &pins {
        session::reopen(pin, Some(seal)).map_err(|_| "TTY 取证期间设计版本已变化")?;
        let latest = aios_e3d_record::db_file_header::latest_sesno(pin.path())
            .map_err(|_| "无法读取导出后的会话")?;
        if latest != pin.target_sesno()
            && !login_only(pin.path(), pin.target_sesno(), latest).unwrap_or(false)
        {
            return Err("TTY 取证期间元素或依赖发生变化");
        }
    }
    let log = proc
        .scenario_log
        .as_deref()
        .and_then(|s| segment(s, "MCP-BEGIN", "MCP-END"))
        .ok_or("TTY 日志不完整")?;
    let mut truth = parse(log, ev);
    verify_deletions(log, ev, &mut truth, pin).map_err(|_| "不能复核临时设计库删除索引")?;
    truth.source = digest(&t.source_token);
    let path = store::dir(&t.key).map_err(|_| "证据目录无效")?;
    for (id, file) in roots {
        let bytes = fs::read(file).ok().filter(|b| b.len() > 32);
        if let Some(b) =
            bytes.filter(|_| check::export_done_for(log, &id) && truth.objects.contains_key(&id))
        {
            let hash = digest(&b);
            store::save(&path.join(format!("{hash}.rvm")), &b).map_err(|_| "无法持久化 RVM")?;
            truth.rvm.insert(id, hash);
        } else {
            truth.gaps.insert(id, "RVM 导出未完成或根身份未确认".into());
        }
    }
    Ok(truth)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_bindings_never_reuse_the_template_scripts_or_shared_directories() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let template = dir.path().join("template");
        let root = dir.path().join("projects");
        let source = template.join("Sample");
        let dest = root.join("Sample");
        fs::create_dir_all(source.join("ams000"))?;
        fs::write(source.join("ams000/amscom"), b"copy")?;
        fs::write(source.join("evarsSample.bat"), b"untrusted")?;
        let mut vars = private_env(&root)?;
        copy_template(&source, &dest, &mut Map::new(), &mut vec![], &mut vars)?;
        assert!(!dest.join("evarsSample.bat").exists());
        assert_eq!(fs::read(dest.join("ams000/amscom"))?, b"copy");
        for name in [
            "PROJECTS_DIR",
            "AMS000",
            "AMSDATA",
            "AMSREPORTS",
            "AVEVA_DESIGN_USER",
            "AVEVA_DESIGN_WORK",
            "PDMSWK",
        ] {
            let line = vars
                .lines()
                .find(|l| l.starts_with(&format!("set \"{name}=")))
                .unwrap();
            assert!(line.contains(&*dir.path().to_string_lossy()));
            assert!(!line.contains(&*template.to_string_lossy()));
        }
        assert!(bind_database_dir(&mut vars, "AMS000", &dest.join("AMS000")).is_err());
        assert!(set_dir(&mut vars, "OTHER", Path::new("projects%PATH%")).is_err());
        let path = dir.path().to_path_buf();
        assert!(close_workspace(dir));
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn stage_errors_are_actionable_without_exposing_paths_or_credentials() {
        let error = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::StorageFull))
            .context(SNAPSHOT);
        assert!(stage_note(&error).contains("空间不足"));
        assert_eq!(stage_note(&anyhow::anyhow!(MISSING)), MISSING);
        assert!(!stage_note(&anyhow::anyhow!("private-path")).contains("private-path"));
    }

    #[test]
    fn committed_session_is_exported_without_using_the_newer_head() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("ams8000_0001");
        let zip = fs::File::open(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/sessions/ams8000-equi-move-chain/db8000-sesno725-731.zip"),
        )?;
        let mut archive = zip::ZipArchive::new(zip)?;
        let mut file = archive.by_name("final/ams8000_0001")?;
        std::io::copy(&mut file, &mut fs::File::create(&source)?)?;
        let latest = FrozenSource::capture(&source)?;
        assert_eq!(latest.target_sesno(), 731);
        let template = dir.path().join("template");
        let folder = template.join("Sample/ams000");
        fs::create_dir_all(&folder)?;
        let seal = SessionSeal::capture(&latest)?;
        let len = seal.snapshot_len();
        let inputs = Map::from([("ams000/ams8000_0001".into(), (latest.clone(), seal))]);
        assert_eq!(
            stage_note(&project_bytes(&template, &inputs).unwrap_err()),
            MISSING
        );
        fs::write(folder.join("ams8000_0001"), [])?;
        fs::write(folder.join("amscom"), [1; 5])?;
        fs::write(folder.join("evars.bat"), [2; 7])?;
        assert_eq!(project_bytes(&template, &inputs)?, len + 5);
        assert_eq!(
            stage_note(&check_space(Some(len), len + 5).unwrap_err()),
            SPACE
        );
        assert!(check_space(Some(len + 5 + 128 * 1024 * 1024), len + 5).is_ok());
        assert!(check_space(None, len).is_ok());
        let duplicate = template.join("Other/AMS000");
        fs::create_dir_all(&duplicate)?;
        fs::write(duplicate.join("AMS8000_0001"), [])?;
        assert_eq!(
            stage_note(&project_bytes(&template, &inputs).unwrap_err()),
            TEMPLATE
        );
        assert!(login_only(&source, 727, 729)?);
        assert!(login_only(&source, 730, 731)?);
        assert!(!login_only(&source, 727, 730)?);
        assert!(!login_only(&source, 725, 731)?);
        assert!(!login_only(&source, 729, 727)?);
        let cut = latest.reopen_verified_at(727)?;
        assert_ne!(anchor(&cut)?, anchor(&latest)?);
        let dest = dir.path().join("frozen");
        snapshot(&cut, &dest, None)?;
        let copy = FrozenSource::capture(&dest)?;
        assert_eq!(copy.target_sesno(), 727);
        assert_eq!(anchor(&copy)?, anchor(&cut)?);
        let mut ev = Evidence::default();
        ev.delete_witnesses
            .insert("24384/999999999".into(), "24384/24776".into());
        let mut truth = Truth::default();
        truth.objects.insert(
            "24384/999999999".into(),
            Object {
                missing: true,
                ..Default::default()
            },
        );
        verify_deletions(
            "WITNESS-0-BEGIN\nRef =24384/99999\nWITNESS-0-END",
            &ev,
            &mut truth,
            &copy,
        )?;
        assert!(truth.deletions.is_empty());
        verify_deletions(
            "WITNESS-0-BEGIN\nRef =24384/24776\nWITNESS-0-END",
            &ev,
            &mut truth,
            &copy,
        )?;
        assert!(truth.deletions.contains("24384/999999999"));
        assert!(snapshot(&latest, &dest, None).is_err());
        assert!(copy.reopen_verified_at(728).is_err());
        assert_eq!(FrozenSource::capture(&source)?.target_sesno(), 731);

        // Replay an authentic append: on 727→731 the earlier session page
        // changed two bookkeeping words, while its index remained identical.
        let manifest: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/sessions/ams8000-equi-move-chain/manifest.json"
        ))?;
        let spec = manifest["session_snapshots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["sesno"] == 727)
            .unwrap();
        let mut raw = fs::read(&source)?;
        raw.truncate(spec["bytes"].as_u64().unwrap() as usize);
        raw[40..44].copy_from_slice(&cut.latest_ses_pgno().to_be_bytes());
        for patch in spec["patches"].as_array().unwrap() {
            let pos = (patch["page"].as_u64().unwrap() * 2048 + patch["offset"].as_u64().unwrap())
                as usize;
            raw[pos] = u8::from_str_radix(patch["real_hex"].as_str().unwrap(), 16)?;
        }
        assert_eq!(digest(&raw), spec["sha256"]);
        let replay = dir.path().join("working");
        fs::write(&replay, &raw)?;
        let committed = FrozenSource::capture(&replay)?;
        let seal = SessionSeal::capture(&committed)?;
        // Pin the target index before the append. The normal ingestion reader must
        // reject the old anchor even when the independent export seal still verifies it.
        let root = committed
            .session_chain()?
            .into_iter()
            .find(|s| s.sesno == 727)
            .unwrap()
            .index_root_pgno;
        let mut later = fs::read(&source)?;
        fs::write(&replay, &later)?;
        assert!(committed.reopen_verified().is_err());
        assert!(committed.session_chain().is_err());
        let verified = session::reopen(&committed, Some(&seal))?;
        assert_eq!(verified.target_sesno(), 727);
        let restored = dir.path().join("restored");
        snapshot(&committed, &restored, Some(&seal))?;
        assert_eq!(digest(fs::read(&restored)?), spec["sha256"]);
        let page = committed.latest_ses_pgno() as usize * 2048;
        later[page + 1024] ^= 1;
        fs::write(&replay, &later)?;
        assert!(session::reopen(&committed, Some(&seal)).is_err());
        let bad_page = dir.path().join("modified-page");
        assert!(snapshot(&committed, &bad_page, Some(&seal)).is_err());
        assert!(!bad_page.exists());
        later[page + 1024] ^= 1;
        later[root as usize * 2048 + 1024] ^= 1;
        fs::write(&replay, &later)?;
        assert!(session::reopen(&committed, Some(&seal)).is_err());
        let bad_index = dir.path().join("modified-index");
        assert!(snapshot(&committed, &bad_index, Some(&seal)).is_err());
        assert!(!bad_index.exists());
        assert_eq!(fs::read(&replay)?, later);
        Ok(())
    }
    #[test]
    fn attlist_joins_by_verified_ref_and_does_not_accept_ambiguous_or_wrong_names() {
        let part = "EQUIPMENT /A\nRef =24384/24776\nType EQUI\nNOUN-ATTLIST-BEGIN\nZZA Name\nName /A\nZZA :LOAD\n:LOAD 4\nNOUN-ATTLIST-END\nVERIFY-UDA :LOAD\n:LOAD 4\n";
        for (label, explicit) in [(":LOAD", true), (":OTHER", false)] {
            let response =
                format!("(2,204) User  defined attribute {label}  not valid for element");
            let input = part.replace(
                "VERIFY-UDA :LOAD\n:LOAD 4",
                &format!("VERIFY-UDA :LOAD\n{response}"),
            );
            let result = object(&input, "24384/24776", false).unwrap();
            assert_eq!(result.unavailable[":LOAD"].contains("明确"), explicit);
        }
        let obj = object(part, "24384/24776", false).unwrap();
        assert_eq!(obj.values[":LOAD"], "4");
        assert!(object(part, "24384/24775", false).is_err());
        assert!(object("VERIFY-UNSELECTED", "24384/24776", false).is_err());
        assert!(object(&part.replace("NOUN-ATTLIST-END", ""), "24384/24776", false).is_err());
        assert!(!valid_uda(":USER\nSAVEWORK"));
        assert!(valid_uda(":H-PIPE_SIZE"));
        for (from, to) in [
            ("Type EQUI", "Type EQUI\nType BOX"),
            ("Ref =24384/24776", "Ref =24384/24776\nRef =24384/99"),
            ("Ref =24384/24776", "(2,204) Query failed\nRef =24384/24776"),
            ("NOUN-ATTLIST-END", "NOUN-ATTLIST-END\nNOUN-ATTLIST-END"),
        ] {
            assert!(object(&part.replace(from, to), "24384/24776", false).is_err());
        }
        let twice = object(
            &format!("{part}VERIFY-UDA :LOAD\n:LOAD 4\n"),
            "24384/24776",
            false,
        )
        .unwrap();
        assert_eq!(twice.unavailable[":LOAD"], "TTY 重复返回 UDA 查询段");
        for (answer, cause) in [
            (":LOAD2 4", "TTY 返回的 UDA 名称与查询不符"),
            (":LOAD 5", "ATTLIST 与 UDA 补查值不一致"),
            (":LOAD", "TTY 未返回完整 UDA 值"),
        ] {
            let altered = part.replace(
                "VERIFY-UDA :LOAD\n:LOAD 4",
                &format!("VERIFY-UDA :LOAD\n{answer}"),
            );
            assert_eq!(
                object(&altered, "24384/24776", false).unwrap().unavailable[":LOAD"],
                cause
            );
        }
        let text = object(&part.replace(":LOAD 4", ":LOAD A  B"), "24384/24776", false).unwrap();
        assert_eq!(text.values[":LOAD"], "A  B");
        assert!(object("VERIFY-UNSELECTED\nRef =24384/24776", "24384/24776", true).is_err());
        assert!(unique_ref("Ref =24384/24776\nRef =24384/24776").is_none());
    }
    #[test]
    fn supplemental_macro_is_scoped_to_the_selected_object() {
        let mut ev = Evidence::default();
        let mut e = Element { noun: "EQUI".into(), ..Default::default() };
        for name in ["TYPEX", "NAPP", "UNUSED", "SPAMAP"] {
            e.fields.insert(name.into(), Field::default());
        }
        ev.elements.insert("24382/87".into(), e);
        ev.uda_names.insert("EQUI".into(), [":ROOM".into(), ":INST".into(), ":BAD\nSAVEWORK".into()].into());
        let (body, _) = macro_body(&ev, Path::new(".")).unwrap();
        assert!(body.contains("VAR !vscalar (TYPEX[1])"));
        assert!(body.contains("VAR !vscalar (NAPP)"));
        assert!(body.contains("VAR !vul UDALIS"));
        assert!(body.contains("EXACT-BEGIN\nQ ATT\n$P EXACT-END\nQ REF"));
        assert!(!body.contains("SAVEWORK") && !body.contains("Q UNUSED") && !body.contains("Q SPAMAP"));
        assert_eq!(body.matches("VERIFY-UDA ").count(), 2);
    }

    #[test]
    fn system_queries_are_literal_scoped_and_fail_closed() {
        let mut e = Element::default();
        for field in ["CACHID", "CACHID\nSAVEWORK", ":ROOM", "UNKNOWN"] {
            e.fields.insert(field.into(), Field::default());
        }
        let mut body = String::new();
        system_probes(&mut body, &e);
        assert_eq!(body, "$P VERIFY-SYSTEM CACHID\nQ CACHID\n");
        let header = "EQUIPMENT /A\nRef =24384/9\nType EQUI\nNOUN-ATTLIST-BEGIN\nZZA Name\nName /A\nNOUN-ATTLIST-END\n";
        let parse_answer = |answer: &str| {
            object(
                &format!("{header}VERIFY-SYSTEM CACHID\n{answer}\nVERIFY-UDA :ROOM\n:Room 4\n"),
                "24384/9",
                false,
            )
            .unwrap()
        };
        let good = parse_answer("Cachid 1");
        assert_eq!(good.values["CACHID"], "1");
        assert_eq!(good.values[":ROOM"], "4");
        for answer in [
            "",
            "Cachid",
            "Cachid2 1",
            "(2,204) error",
            "Cachid 1\nCachid 2",
            "Cachid 1\nVERIFY-SYSTEM CACHID\nCachid 1",
        ] {
            assert!(parse_answer(answer).unavailable.contains_key("CACHID"));
        }
        let listed = header.replace("NOUN-ATTLIST-END", "ZZA Cachid\nCachid 1\nNOUN-ATTLIST-END");
        let conflict = object(
            &format!("{listed}VERIFY-SYSTEM CACHID\nCachid 2\n"),
            "24384/9",
            false,
        )
        .unwrap();
        assert!(conflict.unavailable.contains_key("CACHID"));
        assert!(
            object(
                &format!("{header}VERIFY-SYSTEM NAME\nName /A\n"),
                "24384/9",
                false
            )
            .is_err()
        );
    }
    #[test]
    fn anonymous_name_rotation_and_direct_att_survive_the_tty_markers() {
        let id = "24383/73931";
        let mut ev = Evidence::default();
        ev.elements.insert(
            id.into(),
            Element {
                noun: "WELD".into(),
                ..Default::default()
            },
        );
        let part = "VERIFY-0-BEGIN\nWELD 1 of BRANCH /B\nRef =24383/73931\nType WELD\nVERIFY-ROTATION-BEGIN\nOrientation Y is W and Z is U\nVERIFY-ROTATION-END\nNOUN-ATTLIST-BEGIN\nZZA Name\nName WELD 1 of BRANCH /B\nZZA Owner\nOwner /B\nNOUN-ATTLIST-END\nVERIFY-0-END";
        let truth = parse(part, &ev);
        assert_eq!(truth.objects[id].name, "WELD 1 of BRANCH /B");
        assert!(truth.objects[id].rotation.is_some());
        assert!(truth.att.contains("NAME:= =24383/73931 &end& TYPE:= WELD"));
        assert!(parse(&format!("{part}\n{part}"), &ev).gaps.contains_key(id));
    }
}
