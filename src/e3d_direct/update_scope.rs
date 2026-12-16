//! 本期执行范围：当前 MDB 声明的 DESI 库。
//! 范围过去与 MDB 无关——「项目目录里认得出的库」× 类型白名单 ×
//! 手写的 `manual_db_nums`。AvevaMarineSample 目录里躺着 287 个 DESI，
//! 而人真正打开的 MDB `/ALL` 只声明了 29 个，界面就照 287 个列。
//! 反过来，手写名单收窄时又会把 MDB 里的库悄悄挡掉：issue #10 的 7999 就这么在
//! 「每 30 秒发现一次增量、每次跳过」里躺了几周。所以那几个配置项已经从增量判定
//! `query_mdb_db_nums` 是后者，模型树用它）：MDB 列了却从没导入过的库正是
//! `initialization_required` 那一档，该出现在范围里等人确认；用交集口径它们

use aios_surreal_compat::TakeSerde;
use std::collections::BTreeSet;

use aios_core::{DBType, SUL_DB};

use aios_increment::sesno_plan::COLD_START_DB_TYPES;

/// 同名多条 MDB 取 CURD 最长的那条。设计库与目录库的 SYS 同时解析时，同名
/// `/ALL` 会并存，而目录侧那条的 CURD 往往只有一项甚至为空——`limit 1` 会在
/// 两条之间随机挑，挑中目录侧范围就只剩一两个库。rs-core 的 `MDB_DESI_DBNOS`
/// 是模型树在同一个坑上踩出来的，这里同源。
const MDB_DBNOS: &str = r#"(select dbnos, array::len(dbnos) as n
    from (select (select value DBNO from CURD.refno
                 where type::string(STYP) IN $element_db_types) as dbnos
          from MDB where NAME = $mdb)
    order by n desc limit 1)[0].dbnos ?? []"#;

/// 一次扫描的执行范围。
#[derive(Debug, Clone)]
pub struct UpdateScope {
    mdb: String,
    /// MDB 的 CURD 里 STYP=DESI 的那些库号，升序去重。
    desi: BTreeSet<u32>,
    /// `extra_element_dbnums` 补充成员（ADR-095）：只在请求的就是配置的 MDB 时才有。
    /// 只进 [`UpdateScope::admits`]，不进 [`UpdateScope::declared_desi`] / [`UpdateScope::declares`]
    /// ——那两个回答的是「MDB 亲口声明了什么」，预览的 `not_in_project` 与缺件告警靠它。
    extra: BTreeSet<u32>,
    unrestricted: bool,
    /// 范围没解出名单时那句要说给人听的话。调用方必须把它放进自己的 warnings，
    warning: Option<String>,
}

/// 这个 MDB 声明的 DESI / ISOD 库号，取自 **SYS 库文件**那一份——进程内登记的
/// [`super::mdb_membership`]（**MDB 声明** + 成员绑定），没登记过就是 `None`。
/// 只服务库侧那条路（请求的不是配置里的 MDB）：全新命名空间上 `MDB` 表是空的，而这个 MDB
/// `element_databases()` 过滤 `DESI_STYP | ISOD_STYP`，库侧 [`MDB_DBNOS`] 绑的
/// `element_db_types` 正是这两个值。配置的 MDB 不走这里，[`UpdateScope::fetch`] 直接读登记表。
/// 逐库重找文件（ADR-085：成员绑定只在启动、SYST 刷新、重挂补目录三个时刻重做）。
/// 拿不到就回 `None`，由调用方维持退化行为。
/// `get` 按 `(project, mdb)` 精确匹配，所以「请求带的 MDB 名与登记的不是同一个」自然
/// 回 `None`。这一档必须落空：拿一个 MDB 的名单去服务另一个 MDB 的请求，正是
fn file_side_declared(name: &str) -> Option<Vec<u32>> {
    let project = aios_core::get_db_option().project_name.clone();
    let membership = super::mdb_membership::get(&project, name)?;
    Some(
        membership
            .element_databases()
            .map(|database| database.dbnum)
            .collect(),
    )
}

/// 配置里的 MDB 名；空值提前显式失败，避免下游给出模糊错误。
pub fn configured_mdb_name(db_option: &aios_core::options::DbOption) -> anyhow::Result<&str> {
    match db_option.mdb_name.trim() {
        "" => anyhow::bail!(
            "DbOption 里的 mdb_name 是空的，本期执行范围无从谈起。\
             它决定哪些设计库参与更新（手动与自动两条路径都读它），请先填上"
        ),
        mdb => Ok(mdb),
    }
}

/// 按显式 `mdb` 或配置回退解析执行范围。
pub async fn resolve_configured_update_scope(
    db_option: &aios_core::options::DbOption,
    mdb: Option<&str>,
) -> anyhow::Result<UpdateScope> {
    let mdb = match mdb.map(str::trim) {
        Some("") => anyhow::bail!(
            "请求带了空的 mdb：发起方尚未确定当前 MDB。\
             本期执行范围由 MDB 定，宁可这次不跑，也不能悄悄回落到服务端配置里的另一个 MDB"
        ),
        Some(mdb) => mdb,
        None => configured_mdb_name(db_option)?,
    };
    UpdateScope::resolve(mdb).await
}

impl UpdateScope {
    /// 解出 `mdb` 声明的 DESI 库号。
    /// 空名单**不报错**，这是有意的：范围名单存在 SYS meta 库（`amssys`）里，而
    /// SYS 库要跑一次更新才会被解析——一上来就 bail 的话，新项目、或者刚换过
    pub async fn resolve(mdb: &str) -> anyhow::Result<Self> {
        let name = aios_core::helper::to_e3d_name(mdb).into_owned();
        let fetched = Self::fetch(&name).await;
        Self::finish(name, fetched)
    }

    /// 配置的 MDB：读进程内登记的 **MDB 声明**（主项目 SYS 文件，ADR-085 D1），与房间参照、
    /// 路由目录同一份——**只读登记表**，不重做成员绑定、不读盘。登记表只在启动（`init_mdb`）、
    /// SYST 批次落库（重读声明，D2）、共享盘重挂补上目录（D3）时重做；这里拿不到（`init_mdb`
    /// 失败过）才现做一次并登记（`reason=fallback`）。
    /// 重扫搜索根与逐库重找文件上，范围一个库号都不会变，每轮重扫与每次 `/dbnums` 却都要付一遍、
    async fn fetch(name: &str) -> anyhow::Result<(Vec<String>, Vec<u32>)> {
        let option = aios_core::get_db_option();
        if name == aios_core::helper::to_e3d_name(&option.mdb_name).as_ref() {
            let membership = match super::mdb_membership::get(&option.project_name, name) {
                Some(registered) => registered,
                None => {
                    let mdb = name.to_owned();
                    tokio::task::spawn_blocking(move || {
                        super::mdb_membership::rebind(
                            option,
                            &option.project_name,
                            &mdb,
                            super::mdb_membership::RebindReason::Fallback,
                        )
                    })
                    .await
                    .map_err(|error| anyhow::anyhow!("成员绑定线程异常退出: {error}"))??
                }
            };
            // 保留所有声明成员，包括缺件库；缺件是初始化阻断，不是缩小范围的依据。
            let dbnos = membership
                .element_databases()
                .map(|database| database.dbnum)
                .collect::<Vec<_>>();
            return Ok((vec![name.to_owned()], dbnos));
        }
        let mut response = SUL_DB
            .query(format!(
                "RETURN array::distinct(SELECT VALUE NAME FROM MDB);\nRETURN {MDB_DBNOS};"
            ))
            .bind(("mdb", name.to_owned()))
            .bind((
                "element_db_types",
                vec![
                    u8::from(DBType::DESI).to_string(),
                    super::mdb_membership::ISOD_STYP.to_string(),
                ],
            ))
            .await?;
        let known: Vec<String> = response.take_serde(0)?;
        let dbnos: Vec<u32> = response.take_serde(1)?;
        Ok((known, dbnos))
    }

    /// 把查询结果解释成范围（纯函数部分）。唯一的错误出口是「库里有 MDB、
    fn interpret(
        name: String,
        known: Vec<String>,
        dbnos: Vec<u32>,
        from_files: impl FnOnce() -> Option<Vec<u32>>,
    ) -> anyhow::Result<Self> {
        let mut desi: BTreeSet<u32> = dbnos.into_iter().collect();

        let warning = if !desi.is_empty() {
            None
        } else if known.is_empty() {
            // 空表不算回答：`init_mdb` 跑过但这个 MDB 一个设计库都没声明时，退化那句话
            // 仍然是对的，而「取自文件、0 个设计库」只会让人以为文件侧也答不出来。
            match from_files().filter(|declared| !declared.is_empty()) {
                Some(declared) => {
                    desi = declared.into_iter().collect();
                    Some(format!(
                        "库侧 MDB 表还是空的（SYS meta 尚未摄入），本轮执行范围改取自 SYS 库文件里 \
                         {name} 的声明：{} 个设计库。SYS meta 一落库即自动切回库侧名单",
                        desi.len()
                    ))
                }
                None => Some(format!(
                    "库里还没有任何 MDB——存放 MDB/CURD 的 SYS meta 库尚未解析，\
                     文件侧也没有 {name} 的已登记声明可用。\
                     本期只解析 SYS meta 把成员名单建起来，设计库一个都不跑；\
                     完成后再跑一次即可拿到真正的执行范围"
                )),
            }
        } else if !known.iter().any(|n| n == &name) {
            let mut sample = known.clone();
            sample.sort();
            sample.truncate(10);
            anyhow::bail!(
                "库里没有名为 {name} 的 MDB，本期执行范围无从谈起。已解析出的 MDB：{}{}",
                sample.join(" / "),
                if known.len() > sample.len() {
                    format!("（共 {} 个）", known.len())
                } else {
                    String::new()
                }
            );
        } else {
            Some(format!(
                "MDB {name} 存在，但它的 CURD 里一个 DESI 设计库都没声明，\
                 本期没有设计库可跑。若不符预期，请检查该 MDB 的 CURD 是否解析完整"
            ))
        };

        Ok(Self {
            mdb: name,
            desi,
            extra: BTreeSet::new(),
            unrestricted: false,
            warning,
        })
    }

    /// 解释取数结果。两种错误原样上抛：取数本身失败（读不到登记表也现做不成绑定、库侧查询断连），
    /// 读者 08-14 就被拿掉了；配置的 MDB 如今读登记表、不再每次查库，缓存无事可做，随 ADR-085 D4 退役。
    fn finish(
        name: String,
        fetched: anyhow::Result<(Vec<String>, Vec<u32>)>,
    ) -> anyhow::Result<Self> {
        let (known, dbnos) = fetched?;
        let mut scope = Self::interpret(name.clone(), known, dbnos, || file_side_declared(&name))?;
        let option = aios_core::get_db_option();
        if name == aios_core::helper::to_e3d_name(&option.mdb_name).as_ref() {
            scope.extra = crate::options::extra_element_dbnums().into_iter().collect();
        }
        Ok(scope)
    }

    /// 只增不减：补充名单并进放行集合，MDB 声明原样保留。
    #[cfg(test)]
    fn with_extra(mut self, extra: &[u32]) -> Self {
        self.extra.extend(extra.iter().copied());
        self
    }

    /// 直接给一份声明名单，只给测试用：`resolve` 要连真库，而范围门的调用方
    #[cfg(test)]
    pub(crate) fn for_tests(mdb: &str, desi: &[u32]) -> Self {
        Self {
            mdb: mdb.to_string(),
            desi: desi.iter().copied().collect(),
            extra: BTreeSet::new(),
            unrestricted: false,
            warning: None,
        }
    }

    /// 不设限。按 dbnum 点名的入口用它——回归工具与按需初始化的调用方已经自己
    /// 决定了要哪个库，再套一层 MDB 门只会把点名挡掉。同理，`watch_dbnums` /
    /// `--debug-dbnum` 那两道**监听**门对它也不生效（`in_scope_with` 按
    /// [`UpdateScope::is_unrestricted`] 放行）：那两道门收窄的是 watcher 自己扫出来的活，
    /// 点名的库不是扫出来的。
    pub fn unrestricted() -> Self {
        Self {
            mdb: String::new(),
            desi: BTreeSet::new(),
            extra: BTreeSet::new(),
            unrestricted: true,
            warning: None,
        }
    }

    /// 这是不是按 dbnum 点名的那种不设限范围（[`UpdateScope::unrestricted`]）。
    pub fn is_unrestricted(&self) -> bool {
        self.unrestricted
    }

    /// 范围没解出设计库名单时的那句话，调用方要原样放进自己的 warnings。
    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    /// 这个库进不进本期执行范围。
    /// 就存在这些库里，[`UpdateScope::resolve`] 读的就是它们。把它们挡在外面，
    /// 除此之外只认 DESI / ISOD，且必须是本 MDB 声明过的，或写在 `extra_element_dbnums`
    /// 补充名单里（ADR-095，只增不减）。CATA 文件只进入
    /// [`UpdateScope::unrestricted`] 执行运维基线。
    pub fn admits(&self, db_type: &str, dbnum: u32) -> bool {
        if COLD_START_DB_TYPES.contains(&db_type) {
            return true;
        }
        if self.unrestricted {
            return true;
        }
        matches!(db_type, "DESI" | "ISOD")
            && (self.desi.contains(&dbnum) || self.extra.contains(&dbnum))
    }

    /// `extra_element_dbnums` 补充成员，升序。查别的 MDB 或不设限时为空。
    pub fn extra_dbnums(&self) -> impl Iterator<Item = u32> + '_ {
        self.extra.iter().copied()
    }

    /// MDB 名（已带前导 `/`）。不设限时是空串。
    pub fn mdb(&self) -> &str {
        &self.mdb
    }

    /// MDB 声明的 DESI 库号，升序。
    pub fn declared_desi(&self) -> impl Iterator<Item = u32> + '_ {
        self.desi.iter().copied()
    }

    /// 是否按 dbnum 逐个点名（`unrestricted` 时恒为假：那种模式下没有"声明"可言）。
    pub fn declares(&self, dbnum: u32) -> bool {
        !self.unrestricted && self.desi.contains(&dbnum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn scope(desi: &[u32]) -> UpdateScope {
        UpdateScope {
            mdb: "/ALL".into(),
            desi: desi.iter().copied().collect(),
            extra: BTreeSet::new(),
            unrestricted: false,
            warning: None,
        }
    }

    // ---- extra_element_dbnums 补充成员（ADR-095：只增不减）----

    #[test]
    fn an_extra_dbnum_is_admitted_without_being_declared() {
        let scope = scope(&[8000]).with_extra(&[251095]);
        assert!(scope.admits("DESI", 251095));
        assert!(scope.admits("ISOD", 251095));
        assert!(!scope.admits("CATA", 251095), "补充名单不放行 CATA");
        assert!(!scope.declares(251095), "补充成员不是 MDB 声明");
        assert_eq!(scope.declared_desi().collect::<Vec<_>>(), [8000]);
        assert_eq!(scope.extra_dbnums().collect::<Vec<_>>(), [251095]);
    }

    #[test]
    fn the_extra_list_never_removes_a_declared_dbnum() {
        let scope = scope(&[7997, 8000]).with_extra(&[251095]);
        assert!(scope.admits("DESI", 7997));
        assert!(scope.admits("DESI", 8000));
        assert!(!scope.admits("DESI", 3001));
    }

    #[test]
    fn another_mdb_does_not_inherit_the_extra_list() {
        let option = aios_core::get_db_option();
        let configured = aios_core::helper::to_e3d_name(&option.mdb_name).into_owned();
        let other = if configured == "/OTHER_MDB_X" {
            "/OTHER_MDB_Y"
        } else {
            "/OTHER_MDB_X"
        };
        let scope =
            UpdateScope::finish(other.to_string(), Ok((vec![other.to_string()], vec![8000])))
                .expect("正常范围");
        assert_eq!(scope.extra_dbnums().count(), 0);
        assert!(!scope.admits("DESI", 251095));
    }

    #[test]
    fn unrestricted_carries_no_extra_list() {
        let scope = UpdateScope::unrestricted();
        assert_eq!(scope.extra_dbnums().count(), 0);
        assert!(scope.admits("DESI", 251095));
        assert!(!scope.declares(251095));
    }

    /// 正常初始化只认 MDB 声明的设计库；CATA 保留在按需依赖清单里。
    #[test]
    fn only_desi_declared_by_this_mdb_gets_in() {
        let scope = scope(&[7997, 8000]);
        assert!(scope.admits("DESI", 8000));
        assert!(scope.admits("ISOD", 8000));
        assert!(!scope.admits("DESI", 3001), "MDB 外的设计库不进范围");
        assert!(!scope.admits("CATA", 8000), "CATA 不进入全量数据初始化");
    }

    /// e3d-io 的属性面把显式数值保存成字符串，旧存量又可能仍是数字；范围查询必须
    /// 先归一类型，否则 `"1" != 1` 会把完整 CURD 误判成零个 DESI。
    #[test]
    fn mdb_scope_query_accepts_string_and_numeric_styp_storage() {
        assert!(MDB_DBNOS.contains("type::string(STYP) IN $element_db_types"));
    }

    #[test]
    fn sys_meta_bypasses_the_mdb_gate() {
        let scope = scope(&[7997]);
        for db_type in COLD_START_DB_TYPES {
            assert!(scope.admits(db_type, 8191), "{db_type} 应当绕过 MDB 门");
        }
    }

    /// 点名入口不设限，否则回归工具指定的 dbnum 会被自己的门挡掉。
    #[test]
    fn unrestricted_admits_everything_but_declares_nothing() {
        let scope = UpdateScope::unrestricted();
        assert!(scope.admits("DESI", 3001));
        assert!(scope.admits("CATA", 5052));
        assert!(!scope.declares(3001));
    }

    // 计划：docs/plans/2026-09-07-update-scope-file-side-mdb-fallback-plan.md

    #[test]
    fn an_empty_store_falls_back_to_the_file_side_declaration() {
        let scope = UpdateScope::interpret("/SLYK".into(), vec![], vec![], || {
            Some(vec![5525, 7015, 5107])
        })
        .expect("回落不是错误出口");
        assert_eq!(scope.declared_desi().collect::<Vec<_>>(), [5107, 5525, 7015]);
        assert!(scope.admits("DESI", 5525));
        assert!(!scope.admits("DESI", 8000), "回落的是那份声明，不是不设限");
        let warning = scope.warning().expect("换了口径就必须出声");
        assert!(
            warning.contains("SYS 库文件") && warning.contains("/SLYK"),
            "要说清名单这一轮取自哪儿、是哪个 MDB：{warning}"
        );
    }

    /// 文件侧没登记（`init_mdb` 没跑过 / 失败了 / MDB 名对不上）→ 与引入回落之前逐字相同。
    #[test]
    fn without_a_file_side_declaration_it_still_bootstraps() {
        let scope =
            UpdateScope::interpret("/SLYK".into(), vec![], vec![], || None).expect("不该 bail");

        assert_eq!(scope.declared_desi().count(), 0);
        assert!(scope.admits("SYST", 8191), "SYS meta 照常解析，把名单建起来");
        assert!(!scope.admits("DESI", 5525), "设计库一个都不跑");
        assert!(
            scope.warning().is_some_and(|w| w.contains("再跑一次")),
            "退化那句话要原样留着"
        );
    }

    /// 空表不是回答。`init_mdb` 跑过、但这个 MDB 一个设计库都没声明时，说「取自文件、
    #[test]
    fn an_empty_file_side_declaration_is_not_an_answer() {
        let scope = UpdateScope::interpret("/SLYK".into(), vec![], vec![], || Some(vec![]))
            .expect("不该 bail");
        assert_eq!(scope.declared_desi().count(), 0);
        assert!(scope.warning().is_some_and(|w| w.contains("再跑一次")));
    }

    #[test]
    fn a_non_empty_store_never_consults_the_file_side() {
        let loud = || -> Option<Vec<u32>> { panic!("库侧非空时不许去问文件侧") };

        // 有这个 MDB、但它没声明 DESI：照旧是告警，不是回落。
        let scope = UpdateScope::interpret("/SLYK".into(), vec!["/SLYK".into()], vec![], loud)
            .expect("不该 bail");
        assert_eq!(scope.declared_desi().count(), 0);
        assert!(scope.warning().is_some_and(|w| w.contains("CURD")));

        let err = UpdateScope::interpret("/SLYK".into(), vec!["/OTHER".into()], vec![], loud)
            .expect_err("名字不存在必须报错");
        assert!(
            err.to_string().contains("/OTHER"),
            "错误要列出实际有的：{err}"
        );

        let scope = UpdateScope::interpret("/SLYK".into(), vec!["/SLYK".into()], vec![8000], loud)
            .expect("正常范围");
        assert!(scope.admits("DESI", 8000));
        assert!(scope.warning().is_none());
    }

    // ---- 配置的 MDB 读登记表（ADR-085，2026-09-29：取范围每次现做成员绑定、约 4 s 一行刷屏的对症）----

    /// ADR-085 D1：取范围只读登记表。登记一份假声明，拿回来的必须正是它——现做绑定的旧写法
    /// （每次 `mdb_membership::resolve`）会拿到盘上的真名单或者报错，这条就红。
    /// 同步用例自建运行时：登记表是进程级单例，锁要从登记一直持到断言完，不能跨 `.await` 拿着 std 锁。
    #[test]
    fn the_configured_mdb_scope_reads_the_registered_declaration() {
        use super::super::mdb_membership::{
            self, DESI_STYP, DICT_STYP, ISOD_STYP, MdbDatabase, MdbMembership,
        };
        let _lock = mdb_membership::REGISTRY_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let option = aios_core::get_db_option();
        let mdb = aios_core::helper::to_e3d_name(&option.mdb_name).into_owned();
        let _restore = mdb_membership::RegistryRestore::capture(&option.project_name, &mdb);

        let declared = |dbnum: u32, styp: i64| MdbDatabase {
            dbnum,
            styp,
            proj: 0,
            declared_project_code: None,
            name: format!("/FAKE{dbnum}"),
            path: None,
            project: None,
            shadowed: Vec::new(),
        };
        mdb_membership::install(MdbMembership::test_with_databases(
            &option.project_name,
            &mdb,
            vec![
                declared(7001, DESI_STYP),
                declared(7002, ISOD_STYP),
                declared(5001, DICT_STYP),
            ],
        ));

        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("test runtime");
        let scope = runtime
            .block_on(UpdateScope::resolve(&option.mdb_name))
            .expect("读登记表不该失败");
        assert_eq!(scope.declared_desi().collect::<Vec<_>>(), [7001, 7002], "范围必须正是登记的那份声明里的元素库——没绑到文件的也算");
        assert!(scope.warning().is_none(), "读到名单就不该有告警");
        assert!(
            !scope.admits("DESI", 8000),
            "盘上的真名单不许混进来：取范围不重做成员绑定"
        );
    }

    #[test]
    fn a_fetch_error_is_raised_not_papered_over() {
        let err = UpdateScope::finish("/T".into(), Err(anyhow::anyhow!("断连")))
            .expect_err("取数失败必须上抛");
        assert!(err.to_string().contains("断连"), "{err}");
    }

    /// ADR-085 D4：执行范围缓存退役，别让它从这个文件里长回来。字面量拆开写，免得这条自己算一处。
    #[test]
    fn the_scope_cache_stays_retired() {
        let source = include_str!("update_scope.rs");
        for retired in [
            concat!("SCOPE_", "CACHE"),
            concat!("resolve_", "cached"),
            concat!("invalidate_", "scope_cache"),
            concat!("AIOS_SCOPE_", "CACHE_SECS"),
            concat!("stale_", "fallback"),
        ] {
            assert!(!source.contains(retired), "已退役（ADR-085 D4）：{retired}");
        }
    }
}
