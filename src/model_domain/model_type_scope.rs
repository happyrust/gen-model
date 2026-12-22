//! 模型增量类型限定：`DbOption.toml` 的 `model_incremental_types` 与环境变量
//! `AIOS_MODEL_INCREMENTAL_TYPES=BRAN,EQUI`。
//! 初始化、窗口与整库恢复按类型筛选生成根，受限时保留模型水位缺口。
//! 同会话和同名单下抑制自动重排，手动请求和新保存仍可执行。

use std::sync::{LazyLock, Mutex, MutexGuard};

/// 配置键名。出现在每一句「这个根为什么没生成」里。
pub const MODEL_TYPE_CONFIG_KEY: &str = "model_incremental_types";

/// 环境变量名。同上。
pub const MODEL_TYPE_ENV: &str = crate::options::MODEL_INCREMENTAL_TYPES_ENV;

/// 名单从哪儿来。回执与横幅必须说出来：环境变量是这一次跑的意图，配置文件是
/// 可能已经躺了一个月的意图，两者的处置完全不同。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// 来自 `DbOption.toml` 的 `model_incremental_types`。
    Config,
    /// 来自环境变量 `AIOS_MODEL_INCREMENTAL_TYPES`。
    Env,
}

impl Origin {
    /// 说给人听的来源。
    pub fn describe(self) -> String {
        match self {
            Origin::Config => format!("DbOption.toml 的 {MODEL_TYPE_CONFIG_KEY}"),
            Origin::Env => format!("环境变量 {MODEL_TYPE_ENV}"),
        }
    }
}

#[derive(Default)]
struct TypeScopeState {
    /// `None` = 还没解析过；首次询问时从配置 / 环境装载（见 [`resolved`]）。
    /// `Some((空表, _))` = 解析过且没限定，行为与本特性引入前逐位相同。
    resolved: Option<(Vec<String>, Origin)>,
}

// 只抑制同一进程、同一名单和会话下已确认受限的自动水位补偿。手工和新保存照常入队。
static DEFERRED: LazyLock<Mutex<std::collections::HashMap<u32, (i32, Vec<String>)>>> =
    LazyLock::new(Default::default);

pub(crate) fn remember_deferred(dbnum: u32, sesno: i32) {
    let types = nouns();
    DEFERRED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(dbnum, (sesno, types));
}

pub(crate) fn still_deferred(dbnum: u32, sesno: i32) -> bool {
    let types = nouns();
    !types.is_empty()
        && DEFERRED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&dbnum)
            .is_some_and(|(end, allowed)| *end == sesno && *allowed == types)
}

static SCOPE: LazyLock<Mutex<TypeScopeState>> =
    LazyLock::new(|| Mutex::new(TypeScopeState::default()));

fn state() -> MutexGuard<'static, TypeScopeState> {
    SCOPE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
static TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[cfg(test)]
pub(crate) fn test_guard() -> MutexGuard<'static, ()> {
    TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 生效的名单与它的来源。空表 = 没限定。
pub fn resolved() -> (Vec<String>, Origin) {
    if let Some(resolved) = state().resolved.clone() {
        return resolved;
    }
    // 装载在锁外做：它要读文件并初始化 `options` 那边的 `OnceLock`，不该嵌在本模块
    let (types, from_env) = crate::options::model_incremental_types_resolved();
    let origin = if from_env {
        Origin::Env
    } else {
        Origin::Config
    };
    state().resolved.get_or_insert((types, origin)).clone()
}

/// 生效的类型名单（已 trim + 大写 + 去重）。空表 = 不限类型。
pub fn nouns() -> Vec<String> { resolved().0 }

/// 本进程是否处于模型类型限定模式。
pub fn active() -> bool { !nouns().is_empty() }

/// 这个类型的生成根允不允许被本进程生成 / 清理。
/// **未限定时恒为 `true`**：没写配置、没给环境变量，判定就必须与本特性引入前逐位相同。
pub fn admits(noun: &str) -> bool { admits_with(&nouns(), noun) }

/// [`admits`] 的纯函数形态：名单显式传入，不碰进程级状态，用例不必先装载配置。
pub fn admits_with(allowed: &[String], noun: &str) -> bool {
    let noun = noun.trim();
    allowed.is_empty()
        || noun.is_empty()
        || allowed
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(noun))
}

/// 被类型限定暂扣的根，说给人听的理由。
pub fn held_reason(noun: &str) -> String {
    let (types, origin) = resolved();
    format!(
        "本进程按 {MODEL_TYPE_CONFIG_KEY} [{}] 限定模型增量类型（来自{}），类型 {noun} 的生成根\
         本任务不生成、留待名单放开后的下一窗（这是模型类型限定，不是监听限定，数据增量不受影响）",
        render_nouns(&types),
        origin.describe()
    )
}

/// 进每一份 preview / execute 回执 `warnings`、启动横幅与 `/health` 的声明。
/// 未限定时返回 `None`，回执一个字都不多。
pub fn mode_notice() -> Option<String> {
    let (types, origin) = resolved();
    (!types.is_empty()).then(|| {
        format!(
            "本进程处于模型类型限定模式：模型增量只生成 / 清理 {MODEL_TYPE_CONFIG_KEY} [{}] 里的\
             生成根类型，其余类型的生成根在本任务里暂扣不生成\
             （模型水位不盖、随下一窗重排、名单一撤即照常生成）；数据增量、Transform、\
             CascadeExpand、房间任务与按需 ensure 不受限。限定来自{}——这是被显式收窄的范围，\
             不是完整运行状态。",
            render_nouns(&types),
            origin.describe()
        )
    })
}

/// `BRAN,EQUI`——回执与日志里的名单写法。
pub fn render_nouns(nouns: &[String]) -> String { nouns.join(",") }

#[cfg(test)]
pub(crate) fn set_types_for_tests(types: Vec<String>, origin: Origin) {
    state().resolved = Some((types, origin));
}

/// 把限定域恢复成「还没解析过」。用例之间不许互相串。
#[cfg(test)]
pub(crate) fn clear_for_tests() {
    state().resolved = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(values: &[&str]) -> Vec<String> { values.iter().map(|value| value.to_string()).collect() }

    #[must_use]
    fn fresh() -> MutexGuard<'static, ()> {
        let lease = test_guard();
        clear_for_tests();
        lease
    }

    /// 没配置、没给环境变量时，判定与本特性引入前逐位相同，且回执一个字都不多。
    #[test]
    fn an_empty_type_scope_admits_everything() {
        let _lease = fresh();
        set_types_for_tests(Vec::new(), Origin::Config);
        for noun in ["", "BRAN", "HANG", "PANE", "ZONE", "whatever"] {
            assert!(admits(noun), "未限定时 {noun:?} 必须照旧放行");
        }
        assert!(!active());
        assert_eq!(mode_notice(), None, "未限定时回执一个字都不该多");
        clear_for_tests();
    }

    #[test]
    fn a_type_scope_admits_only_its_members_and_never_blocks_unknown_nouns() {
        let _lease = fresh();
        set_types_for_tests(owned(&["BRAN", "EQUI"]), Origin::Config);
        assert!(admits("BRAN") && admits("EQUI") && admits("bran"));
        assert!(!admits("HANG") && !admits("SUPPO") && !admits("PANE"));
        assert!(admits("") && admits("  "), "noun 未知的行不得被类型限定挡下");
        assert!(active());
        clear_for_tests();
    }

    #[test]
    fn the_pure_predicate_matches_the_process_level_one() {
        let allowed = owned(&["BRAN"]);
        assert!(admits_with(&allowed, "BRAN"));
        assert!(!admits_with(&allowed, "HANG"));
        assert!(admits_with(&allowed, ""));
        assert!(admits_with(&[], "HANG"));
    }

    /// 来源必须进回执与理由：配置里的名单可能是一个月前写的，环境变量的是这一次的
    #[test]
    fn every_announcement_names_where_the_narrowing_came_from() {
        let _lease = fresh();
        for (origin, needle) in [
            (Origin::Config, MODEL_TYPE_CONFIG_KEY),
            (Origin::Env, MODEL_TYPE_ENV),
        ] {
            set_types_for_tests(owned(&["BRAN"]), origin);
            let notice = mode_notice().expect("限定生效时必须出声");
            assert!(notice.contains(needle), "回执要点名来源: {notice}");
            assert!(notice.contains("BRAN"), "回执要点名名单: {notice}");
            let reason = held_reason("HANG");
            assert!(reason.contains(needle), "暂扣理由要点名来源: {reason}");
            assert!(reason.contains("HANG"), "暂扣理由要点名类型: {reason}");
        }
        clear_for_tests();
    }

    #[test]
    fn the_type_holdback_has_a_voice_of_its_own() {
        let _lease = fresh();
        set_types_for_tests(owned(&["BRAN"]), Origin::Config);
        let reason = held_reason("HANG");
        assert!(reason.contains(MODEL_TYPE_CONFIG_KEY), "{reason}");
        assert!(reason.contains("数据增量不受影响"), "{reason}");
        assert!(!reason.contains("不在本期执行范围"), "类型限定不得借用范围判定的措辞: {reason}");
        assert!(!reason.contains(crate::runtime_exec::increment_host::WATCH_CONFIG_KEY), "类型限定不得借用监听限定的措辞: {reason}");
        clear_for_tests();
    }
}
