//! 从与当前 MDB 同一份系统库声明读取设计库的团队授权。
//! 缓存键随 SYS/GLB 文件版本变化。权限源读不完整时不复用旧授权。
use super::{direct_store::DirectSchema, mdb_closure, mdb_membership};
use anyhow::{Context, Result, ensure};
use e3d_io::{
    db_element::{DbFilePin, DbSet},
    mdb::{MdbDeclaration, TemplateDir},
    refno::RefNo,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::SystemTime,
};

pub struct Grants {
    pub scope: BTreeSet<u32>,
    pub writable: BTreeSet<u32>,
}
#[derive(Default)]
struct Snapshot {
    scope: BTreeSet<u32>,
    teams: BTreeMap<u32, RefNo>,
    users: BTreeMap<String, BTreeSet<RefNo>>,
}
fn account(raw: &str) -> String {
    raw.trim()
        .strip_prefix('/')
        .unwrap_or(raw.trim())
        .to_ascii_uppercase()
}
impl Snapshot {
    fn for_user(&self, name: &str) -> Grants {
        let key = account(name);
        let mut writable = BTreeSet::new();
        if !key.is_empty()
            && let Some(teams) = self.users.get(&key)
        {
            writable.extend(
                self.teams
                    .iter()
                    .filter(|(_, team)| teams.contains(team))
                    .map(|(n, _)| *n),
            );
        }
        Grants {
            scope: self.scope.clone(),
            writable,
        }
    }
}

type Stamp = Vec<(PathBuf, u64, SystemTime)>;
fn stamp(sys: &Path) -> Result<Stamp> {
    let mut result = Vec::new();
    for file in std::fs::read_dir(sys.parent().context("缺少系统库目录")?)? {
        let file = file?;
        let name = file.file_name().to_string_lossy().to_ascii_lowercase();
        if file.path() == sys || name.ends_with("glb") || name.ends_with("glob") {
            let meta = file.metadata()?;
            if meta.is_file() {
                result.push((file.path(), meta.len(), meta.modified()?));
            }
        }
    }
    ensure!(result.iter().any(|(p, _, _)| p == sys), "系统库不可用");
    result.sort();
    Ok(result)
}

fn load(sys: &Path, mdb: &str, templates: &Path, files: &Stamp) -> Result<Snapshot> {
    let declared = MdbDeclaration::read(&TemplateDir(templates.to_owned()), sys, mdb)?
        .context("系统库找不到当前 MDB")?;
    ensure!(declared.complete(), "MDB 声明无法完整解析");
    let set = Arc::new(DbSet::with_attlib_file(templates.join("attlib.dat"))?);
    for (file, _, _) in files {
        let kind = if file == sys { "SYST" } else { "GLB" };
        let id = set.add_db(DbFilePin {
            file: file.clone(),
            template: templates.join(if file == sys {
                "sysvir.dat"
            } else {
                "glbvir.dat"
            }),
            db_type: Some(kind.into()),
            sesno: None,
        })?;
        if file == sys {
            ensure!(set.pinned_sesno(id) == declared.sys_sesno, "SYS 已换代");
        }
    }
    let mut result = Snapshot::default();
    for db in declared.databases {
        if !matches!(
            db.styp,
            Some(mdb_membership::DESI_STYP | mdb_membership::ISOD_STYP)
        ) {
            continue;
        }
        ensure!(result.scope.insert(db.dbno), "设计库号不唯一");
        if !db.access.writable()
            || db
                .access
                .access
                .as_deref()
                .is_some_and(|name| name.trim().eq_ignore_ascii_case("controlled"))
        {
            continue;
        }
        let object = set.element(db.element);
        let Some(list) = object.owner()? else {
            continue;
        };
        if list.element_type()? != "DBLI" {
            continue;
        }
        let Some(team) = list.owner()? else { continue };
        if team.element_type()? != "TEAM" {
            continue;
        }
        result.teams.insert(db.dbno, team.refno());
    }
    ensure!(!result.scope.is_empty(), "没有可核对的设计库");
    // SYS 的 WORL 不在设计库惯用的第 0 个元素上，沿当前 MDB 的主链读取。
    let world = set
        .element(declared.root)
        .owner()?
        .context("MDB 缺少 MDBW")?
        .owner()?
        .context("MDBW 缺少 WORL")?;
    ensure!(
        matches!(world.element_type()?.as_str(), "WORL" | "WORLD"),
        "SYS 缺少有效的 WORL"
    );
    let mut accounts = 0;
    for users in world.members_of_type("USWL")? {
        for user in users.members_of_type("USER")? {
            let Some(raw) = user.get_string("NAME")? else {
                continue;
            };
            let key = account(&raw);
            if key.is_empty() {
                continue;
            }
            let mut teams = BTreeSet::new();
            for list in user.members_of_type("TMLI")? {
                for link in list.members_of_type("LTEA")? {
                    if let Some(team) = link.get_ref("TEMF")? {
                        teams.insert(team);
                    }
                }
            }
            ensure!(
                result.users.insert(key, teams).is_none(),
                "系统库账号不唯一"
            );
            accounts += 1;
        }
    }
    ensure!(accounts > 0, "没有可核对的系统库用户");
    Ok(result)
}

struct Cached {
    project: String,
    mdb: String,
    stamp: Stamp,
    index: Arc<Snapshot>,
}
pub fn grants(project: &str, mdb: &str, user: &str) -> Result<Grants> {
    static CACHE: OnceLock<Mutex<Option<Cached>>> = OnceLock::new();
    let declaration = mdb_closure::cached_declaration(project, mdb).context("MDB 尚未初始化")?;
    let membership = mdb_membership::get(project, mdb).context("设计库绑定尚未就绪")?;
    let sys = &declaration.sys;
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| anyhow::anyhow!("授权缓存不可用"))?;
    let version = stamp(sys)?;
    let index = if let Some(hit) = cache
        .as_ref()
        .filter(|c| c.project == project && c.mdb == mdb && c.stamp == version)
    {
        hit.index.clone()
    } else {
        let index = Arc::new(load(
            sys,
            mdb,
            DirectSchema::shared()?.template_dir(),
            &version,
        )?);
        ensure!(stamp(sys)? == version, "读取期间系统库发生变化");
        *cache = Some(Cached {
            project: project.into(),
            mdb: mdb.into(),
            stamp: version,
            index: index.clone(),
        });
        index
    };
    let mut grants = index.for_user(user);
    let bound: BTreeSet<_> = membership
        .element_databases()
        .filter(|d| d.path.is_some() && !d.off_declared_project(project))
        .map(|d| d.dbnum)
        .collect();
    grants.scope.extend(
        membership
            .element_databases()
            .chain(membership.extra_databases())
            .map(|db| db.dbnum),
    );
    grants
        .writable
        .retain(|n| bound.contains(n) && membership.access_of(*n).is_some_and(|a| a.writable()));
    Ok(grants)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn membership_requires_a_writable_db_and_an_exact_account() {
        let mut map = Snapshot::default();
        let a = RefNo::new(24575, 81);
        let b = RefNo::new(24575, 82);
        map.scope.extend([101, 102, 103]);
        map.teams.insert(101, a);
        map.teams.insert(102, b);
        map.users.insert("LEE".into(), BTreeSet::from([a, b]));
        map.users.insert("CHEN".into(), BTreeSet::from([b]));
        assert_eq!(map.for_user(" /lee ").writable, BTreeSet::from([101, 102]));
        assert_eq!(map.for_user("Chen").writable, BTreeSet::from([102]));
        for name in ["", "/", "LE", "LEE2", "SYSTEM"] {
            assert!(map.for_user(name).writable.is_empty());
        }
    }
    #[test]
    #[ignore = "需要解压的 PortableBlank 系统库和配套 E3D 模板"]
    fn read_portable_system_library() {
        let sys = std::env::var_os("PLANT_TEST_SYS_FILE").expect("需要解压的 PortableBlank 系统库");
        let file = PathBuf::from(sys);
        let template = PathBuf::from(std::env::var_os("PLANT_TEST_SYS_TEMPLATES").unwrap());
        let snapshot = load(&file, "/ALL", &template, &stamp(&file).unwrap()).unwrap();
        let covered = snapshot
            .users
            .values()
            .filter(|teams| snapshot.teams.values().any(|team| teams.contains(team)))
            .count();
        println!(
            "design={} writable={} users={} matched={covered}",
            snapshot.scope.len(),
            snapshot.teams.len(),
            snapshot.users.len()
        );
        assert!(snapshot.teams.contains_key(&101));
        // 空白工程 101 库所属团队没有分配任何 USER。
        assert_eq!(covered, 0);
        assert_eq!(snapshot.users.len(), 27);
        assert!(
            snapshot
                .users
                .keys()
                .all(|n| snapshot.for_user(n).writable.is_empty())
        );
    }

    #[test]
    #[ignore = "需要解压的 AMS 系统库和配套 E3D 模板"]
    fn read_ams_system_library() {
        let file = PathBuf::from(std::env::var_os("PLANT_TEST_AMS_SYS_FILE").unwrap());
        let template = PathBuf::from(std::env::var_os("PLANT_TEST_SYS_TEMPLATES").unwrap());
        let snapshot = load(&file, "/ALL", &template, &stamp(&file).unwrap()).unwrap();
        let members: Vec<_> = snapshot
            .users
            .keys()
            .map(|n| snapshot.for_user(n))
            .collect();
        let active = members.iter().filter(|m| !m.writable.is_empty()).count();
        println!(
            "design={} users={} matched={active}",
            snapshot.scope.len(),
            snapshot.users.len()
        );
        assert_eq!(snapshot.scope.len(), 29);
        assert_eq!(snapshot.users.len(), 38);
        assert!(active > 0 && active < snapshot.users.len());
        for db in [7997, 8000] {
            assert_eq!(
                members.iter().filter(|m| m.writable.contains(&db)).count(),
                2
            );
        }
    }
}
