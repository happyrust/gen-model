//! `GET /v1/e3d/projects`、`GET /v1/e3d/mdbs`：创建站点时「工程名称」「MDB 名称」两个下拉框的选项。
//! 工程 = E3D 根目录下面、里头有 `xxx000\xxxsys`（E3D 的系统库）的文件夹；MDB = 那个系统库里的 MDB 元素名，
//! 读法和后端 `mdb_membership::read_mdb_candidate_names` 一样（e3d-io 的 Named 扫描）。
//! 只回这两样名字：不列别的子目录和文件，也不回大小。

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use deploy_dash_proto::E3dProject;

/// 根目录下最多看这么多项：根目录填成一个大盘的根也不至于一直扫下去。
const MAX_ENTRIES: usize = 4000;

/// `acw000` → `ACW`：三位字母或数字加 `000`。
fn code_of_000(name: &str) -> Option<String> {
    let b = name.as_bytes();
    (b.len() == 6 && b[..3].iter().all(u8::is_ascii_alphanumeric) && &b[3..] == b"000").then(|| name[..3].to_ascii_uppercase())
}

/// 工程文件夹里的系统库 `<代码>000\<代码>sys`（大小写不论）和代码。有几个 `xxx000` 时按名字排、取第一个有系统库的。
pub fn find_sys(project_dir: &Path) -> Option<(String, PathBuf)> {
    let mut dirs: Vec<(String, PathBuf)> = std::fs::read_dir(project_dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|e| Some((code_of_000(e.file_name().to_str()?)?, e.path())))
        .filter(|(_, p)| p.is_dir())
        .collect();
    dirs.sort();
    dirs.into_iter().find_map(|(code, dir)| {
        let want = format!("{code}sys");
        std::fs::read_dir(&dir)
            .ok()?
            .filter_map(Result::ok)
            .find(|e| e.file_name().to_str().is_some_and(|n| n.eq_ignore_ascii_case(&want)) && e.path().is_file())
            .map(|e| (code, e.path()))
    })
}

/// 根目录下认得出的工程，按名字排（不分大小写）。根目录读不了回原因。
pub fn list_projects(root: &Path) -> Result<Vec<E3dProject>, String> {
    let entries = std::fs::read_dir(root).map_err(|e| format!("读不了这个目录：{e}"))?;
    let mut out: Vec<E3dProject> = entries
        .filter_map(Result::ok)
        .take(MAX_ENTRIES)
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_string();
            let path = e.path();
            if !path.is_dir() {
                return None;
            }
            find_sys(&path).map(|(code, _)| E3dProject { name, code })
        })
        .collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

/// `project` 只能是根目录下的一段文件夹名字。
pub fn check_folder_name(project: &str) -> Result<(), String> {
    let p = project.trim();
    if p.is_empty() {
        return Err("project 不能是空的".into());
    }
    if p.len() > 260 || p == "." || p == ".." || p.chars().any(|c| c.is_control() || matches!(c, '\\' | '/' | ':')) {
        return Err("project 只能是一段文件夹名字（不带斜杠）".into());
    }
    Ok(())
}

/// 这个工程的系统库里的 MDB 名（不带前导 `/`，排好序）。
pub fn list_mdbs(root: &Path, project: &str) -> Result<Vec<String>, String> {
    check_folder_name(project)?;
    let (_, sys) = find_sys(&root.join(project.trim()))
        .ok_or_else(|| format!("{} 里没找到 E3D 系统库（xxx000\\xxxsys）", project.trim()))?;
    mdb_names(&sys)
}

/// 新建站点时核对所填的 MDB：这个工程的系统库读得出 MDB、里面却没有这个名字时，回一句说明。
///
/// 后端按名字找 MDB（不分大小写，前导 `/` 可有可无），找不到时房间参照模型建不起来，rs-server 也就不起，
/// 所以在建之前拦下。核对不了的不拦，回 `None`：没找到系统库、读不出来、一个 MDB 也没有。
pub fn mdb_missing(root: &Path, project: &str, mdb: &str) -> Option<String> {
    let names = list_mdbs(root, project).ok()?;
    missing_among(&names, project.trim(), mdb)
}

fn missing_among(names: &[String], project: &str, mdb: &str) -> Option<String> {
    /// 说明里最多列这么多个现有的名字。
    const SHOWN: usize = 12;
    let want = mdb.trim().trim_start_matches('/').trim();
    if names.is_empty() || names.iter().any(|n| n.to_uppercase() == want.to_uppercase()) {
        return None;
    }
    let mut have = names.iter().take(SHOWN).map(String::as_str).collect::<Vec<_>>().join("、");
    if names.len() > SHOWN {
        have.push_str(" 等");
    }
    Some(format!("{project} 的系统库里没有叫 {want} 的 MDB。那里有 {} 个：{have}", names.len()))
}

/// 测试用：不解真的系统库，直接说这个工程的系统库里有哪些 MDB（系统库文件要先建好）。
#[cfg(test)]
pub(crate) fn seed_mdb_names(root: &Path, project: &str, names: &[&str]) {
    let (_, sys) = find_sys(&root.join(project)).expect("工程文件夹里要先建好 xxx000\\xxxsys");
    let meta = std::fs::metadata(&sys).unwrap();
    let listed = names.iter().map(|n| n.to_string()).collect();
    cache().lock().unwrap_or_else(|p| p.into_inner()).insert(sys, ((meta.len(), meta.modified().ok()), listed));
}

type Stamp = (u64, Option<SystemTime>);

fn cache() -> &'static Mutex<HashMap<PathBuf, (Stamp, Vec<String>)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Stamp, Vec<String>)>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// 一个系统库里的 MDB 名。按「文件大小 + 修改时间」留一份：Named 扫描要解整个库，大工程的系统库几十 MB。
pub fn mdb_names(sys: &Path) -> Result<Vec<String>, String> {
    let meta = std::fs::metadata(sys).map_err(|e| format!("读不了系统库 {}：{e}", sys.display()))?;
    let stamp = (meta.len(), meta.modified().ok());
    if let Some((s, names)) = cache().lock().unwrap_or_else(|p| p.into_inner()).get(sys)
        && *s == stamp
    {
        return Ok(names.clone());
    }
    let names = scan_mdb_names(sys)?;
    cache().lock().unwrap_or_else(|p| p.into_inner()).insert(sys.to_path_buf(), (stamp, names.clone()));
    Ok(names)
}

fn scan_mdb_names(sys: &Path) -> Result<Vec<String>, String> {
    let mut engine = e3d_io::ReadOnlyEngine::open(sys).map_err(|e| format!("打开系统库 {} 失败：{e}", sys.display()))?;
    let rows = engine.scan_elements(e3d_io::ScanTier::Named).map_err(|e| format!("扫描系统库 {} 失败：{e}", sys.display()))?;
    let mdb_noun = e3d_attlib::db1_hash("MDB");
    let mut names = BTreeSet::new();
    let mut bad = 0usize;
    let mut first_bad = None;
    for row in rows {
        match row {
            Ok(row) if row.noun_hash == mdb_noun => {
                if let Some(name) = row.name.as_deref().map(|n| n.trim().trim_start_matches('/').trim()).filter(|n| configurable(n)) {
                    names.insert(name.to_string());
                }
            }
            Ok(_) => {}
            Err(e) => {
                bad += 1;
                first_bad.get_or_insert_with(|| e.to_string());
            }
        }
    }
    if names.is_empty() && bad > 0 {
        return Err(format!("系统库 {} 有 {bad} 条记录读不出来，没读到 MDB：{}", sys.display(), first_bad.unwrap_or_default()));
    }
    Ok(names.into_iter().collect())
}

/// 配得进 `[project] mdb` 的名字（`stackcfg::check_project` 不收斜杠、引号和控制字符）。
fn configurable(name: &str) -> bool {
    !name.is_empty() && name.len() <= 260 && !name.chars().any(|c| c.is_control() || matches!(c, '"' | '\\' | '/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("deploy-agent-e3d-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn code_is_three_alphanumerics_then_000() {
        assert_eq!(code_of_000("acw000").as_deref(), Some("ACW"));
        assert_eq!(code_of_000("TES000").as_deref(), Some("TES"));
        assert_eq!(code_of_000("a1b000").as_deref(), Some("A1B"));
        for no in ["ab000", "abcd000", "acw001", "ac-000", "acwmac", "工程000"] {
            assert_eq!(code_of_000(no), None, "{no}");
        }
    }

    #[test]
    fn lists_only_folders_with_a_system_database() {
        let root = temp_root("projects");
        for (dir, file) in [("Zeta/ZDJ000", Some("zdjsys")), ("alpha/TES000", Some("TESsys")), ("示例 工程/acw000", Some("acwsys"))] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            if let Some(f) = file {
                std::fs::write(root.join(dir).join(f), b"x").unwrap();
            }
        }
        std::fs::create_dir_all(root.join("Stage")).unwrap();
        std::fs::write(root.join("Stage/AvevaPlantSample2.1.0.exe"), b"x").unwrap();
        std::fs::create_dir_all(root.join("NoSys/abc000")).unwrap();
        std::fs::create_dir_all(root.join("WrongName/abc000")).unwrap();
        std::fs::write(root.join("WrongName/abc000/xyzsys"), b"x").unwrap();
        std::fs::create_dir_all(root.join("DirNotFile/abc000/abcsys")).unwrap();
        std::fs::write(root.join("custom_evars.bat"), b"x").unwrap();

        let got: Vec<(String, String)> = list_projects(&root).unwrap().into_iter().map(|p| (p.name, p.code)).collect();
        assert_eq!(
            got,
            vec![("alpha".into(), "TES".into()), ("Zeta".into(), "ZDJ".into()), ("示例 工程".into(), "ACW".into())]
        );
        assert!(list_projects(&root.join("没有这个目录")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mdbs_need_one_folder_name_and_a_system_database() {
        let root = temp_root("mdbs");
        std::fs::create_dir_all(root.join("Empty")).unwrap();
        for bad in ["", "..", "a\\b", "a/b", "C:x"] {
            assert!(list_mdbs(&root, bad).is_err(), "{bad:?}");
        }
        let e = list_mdbs(&root, "Empty").unwrap_err();
        assert!(e.contains("没找到 E3D 系统库"), "{e}");
        std::fs::create_dir_all(root.join("Junk/abc000")).unwrap();
        std::fs::write(root.join("Junk/abc000/abcsys"), b"not an e3d database").unwrap();
        assert!(list_mdbs(&root, "Junk").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_configurable_names_are_offered() {
        assert!(configurable("ALL") && configurable("SLYK-01") && configurable("房间 A"));
        for no in ["", "A/B", "A\\B", "A\"B", "A\nB"] {
            assert!(!configurable(no), "{no:?}");
        }
    }

    #[test]
    fn a_name_is_missing_only_when_the_list_is_known_and_lacks_it() {
        let names: Vec<String> = ["BUILDING", "MASTER", "房间 A"].iter().map(|n| n.to_string()).collect();
        // 在清单里：不分大小写，前导斜杠和两头的空格不算
        for ok in ["MASTER", "master", "/Master", " /MASTER ", "房间 a"] {
            assert_eq!(missing_among(&names, "ZDJ", ok), None, "{ok:?}");
        }
        let why = missing_among(&names, "ZDJ", "/ALL").unwrap();
        assert_eq!(why, "ZDJ 的系统库里没有叫 ALL 的 MDB。那里有 3 个：BUILDING、MASTER、房间 A");
        // 一个 MDB 也没有：核对不了，不拦
        assert_eq!(missing_among(&[], "ZDJ", "ALL"), None);
        // 名字多的只列前 12 个
        let many: Vec<String> = (1..=14).map(|i| format!("M{i:02}")).collect();
        let why = missing_among(&many, "大工程", "ALL").unwrap();
        assert!(why.contains("那里有 14 个：M01、") && why.ends_with("M12 等"), "{why}");
    }

    #[test]
    fn mdb_is_checked_against_the_system_database_of_that_project() {
        let root = temp_root("missing");
        std::fs::create_dir_all(root.join("Zeta/zdj000")).unwrap();
        std::fs::write(root.join("Zeta/zdj000/zdjsys"), b"x").unwrap();
        seed_mdb_names(&root, "Zeta", &["MASTER", "PIPE"]);
        assert_eq!(mdb_missing(&root, "Zeta", "master"), None);
        let why = mdb_missing(&root, " Zeta ", "ALL").unwrap();
        assert_eq!(why, "Zeta 的系统库里没有叫 ALL 的 MDB。那里有 2 个：MASTER、PIPE");
        // 核对不了的都不拦：没有这个工程、文件夹名不合规矩、系统库解不开
        assert_eq!(mdb_missing(&root, "没有这个工程", "ALL"), None);
        assert_eq!(mdb_missing(&root, "a/b", "ALL"), None);
        std::fs::create_dir_all(root.join("Junk/abc000")).unwrap();
        std::fs::write(root.join("Junk/abc000/abcsys"), b"not an e3d database").unwrap();
        assert_eq!(mdb_missing(&root, "Junk", "ALL"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 本机有真实的 E3D 根目录时手动跑：`cargo test -p deploy-agent e3d_list -- --ignored --nocapture`。
    #[test]
    #[ignore]
    fn lists_a_real_e3d_root() {
        let root = std::env::var("E3D_ROOT").unwrap_or_else(|_| r"D:\AVEVA\Projects\E3D3.1".into());
        let root = Path::new(&root);
        if !root.is_dir() {
            return;
        }
        for p in list_projects(root).unwrap() {
            let t = std::time::Instant::now();
            let mdbs = list_mdbs(root, &p.name);
            let first = t.elapsed();
            let t = std::time::Instant::now();
            let again = list_mdbs(root, &p.name);
            println!("{} ({}): {:?} 第一次 {first:?}，再读 {:?}", p.name, p.code, mdbs, t.elapsed());
            assert_eq!(mdbs, again);
        }
    }
}
