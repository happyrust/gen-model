//! 日志行的级别是猜的（各服务的日志格式不一样）。代理的 [`crate::LogLevel::guess`] 和面板的 `events::guess_level`
//! 共用这一份规则：`deploy-dash` 用 `#[path]` 引这个文件，不带代理编的面板也是它，所以这里不用别的包。
//!
//! 按这个顺序定：
//! 1. 行首写明了级别的照写的算：跳过时间戳样子的词，接着的那个词是级别名（`2026-11-19T12:05:08Z  INFO …`、
//!    `[WARN] …`、nginx 的 `2026/11/19 20:05:15 [notice] …`）。
//! 2. 后端的启动打点 `[startup] stage=… event=begin|done|skip …` 算普通：后端是用 `log::info!` 打的，
//!    begin 行写这一步干什么，常带「失败降级空树不拦启动」「bind 失败就地失败」这类说明。
//! 3. 带「✗」的算错误：stack 和单服务升级报失败用这个记号，写的原因里不一定有「失败」二字。
//! 4. 再按关键字：ERROR / ERRO / PANICKED / 错误 / 失败 算错误，WARN / 警告 / 告警 算警告。
//!    计数为零的字段不算（`失败根=0`、`errors=0`、`成功 10 / 失败 0`、`失败=0（耗时 8284ms）`）：后端成功的汇总行里常带着它们。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Guess {
    Info,
    Warn,
    Error,
}

pub(crate) fn guess(text: &str) -> Guess {
    if let Some(level) = stated_level(text) {
        return level;
    }
    if is_startup_mark(text) {
        return Guess::Info;
    }
    if text.contains('✗') {
        return Guess::Error;
    }
    let upper = text.to_ascii_uppercase();
    if mentions(&upper, &["ERROR", "ERRO ", "PANICKED", "错误", "失败"]) {
        Guess::Error
    } else if mentions(&upper, &["WARN", "警告", "告警"]) {
        Guess::Warn
    } else {
        Guess::Info
    }
}

/// 行首写明的级别：前四个词里第一个不像时间戳的词，去掉 `[` `]` 和结尾的 `:` 后是级别名。
fn stated_level(text: &str) -> Option<Guess> {
    let word = text
        .split_whitespace()
        .take(4)
        .map(|w| w.trim_start_matches('[').trim_end_matches(':').trim_end_matches(']'))
        .find(|w| !looks_like_time(w))?;
    match word.to_ascii_uppercase().as_str() {
        "TRACE" | "DEBUG" | "INFO" | "NOTICE" => Some(Guess::Info),
        "WARN" | "WARNING" => Some(Guess::Warn),
        "ERROR" | "ERR" | "FATAL" | "CRIT" | "CRITICAL" | "ALERT" | "EMERG" | "PANIC" => Some(Guess::Error),
        _ => None,
    }
}

/// 时间戳、日期、时刻这样的词：带数字，而且只有数字和 `-:/.,+TZ`。
fn looks_like_time(word: &str) -> bool {
    word.bytes().any(|b| b.is_ascii_digit()) && word.bytes().all(|b| b.is_ascii_digit() || b"-:/.,+TZ".contains(&b))
}

/// 后端的启动打点（后端 `src/lib.rs` 的 `startup_step_begin` / `startup_step_done` / `startup_step_skip`）。
fn is_startup_mark(text: &str) -> bool {
    let mut words = text.split_whitespace();
    words.next() == Some("[startup]")
        && words.next().is_some_and(|w| w.starts_with("stage="))
        && words.next().is_some_and(|w| matches!(w, "event=begin" | "event=done" | "event=skip"))
}

/// 有没有哪一处关键字不是计数为零的字段。`upper` 已经转成 ASCII 大写。
fn mentions(upper: &str, keys: &[&str]) -> bool {
    keys.iter().any(|key| upper.match_indices(key).any(|(at, _)| !zero_count(&upper[at + key.len()..])))
}

/// 关键字后面是不是一个为零的计数：字段名余下的字（`根`、`S`、`INGS`），可有可无的 `=` `:` `：` 或空格，
/// 再是只有 0 的数（`0`、`0.0`），数后面不接字母或数字（`0x80004005` 不算）。
fn zero_count(after: &str) -> bool {
    let rest = after.trim_start_matches(char::is_alphabetic).trim_start_matches(|c: char| matches!(c, '=' | ':' | '：') || c.is_whitespace());
    let tail = rest.trim_start_matches(['0', '.']);
    rest.starts_with('0') && !tail.starts_with(|c: char| c.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::{Guess, guess};

    #[test]
    fn stated_level_wins_over_words_in_the_message() {
        assert_eq!(guess("2026-11-19T12:05:09.031399Z  INFO surrealdb::core::kvs::rocksdb: Setting storage engine log level: warn"), Guess::Info);
        assert_eq!(guess("2026-11-12T13:10:31Z  WARN surrealdb::net: Ctrl-C received"), Guess::Warn);
        assert_eq!(guess("2026/11/19 20:05:15 [notice] 1234#5678: signal process started"), Guess::Info);
        assert_eq!(guess("2026/11/19 20:05:15 [error] 1234#5678: open() failed"), Guess::Error);
        assert_eq!(guess("[2026-11-19T12:05:08Z INFO  aios] 失败重试已关闭"), Guess::Info);
        assert_eq!(guess("ERROR 连接数据库失败：连接被拒绝"), Guess::Error);
    }

    #[test]
    fn backend_startup_marks_are_info() {
        assert_eq!(guess("[startup] stage=spatial-tree event=begin 装载空间树（指纹一致复用，失配/缺失重建；失败降级空树不拦启动）"), Guess::Info);
        assert_eq!(guess("[startup] stage=http event=begin 绑定 HTTP 监听地址并起 Web 服务（bind 失败就地失败）"), Guess::Info);
        assert_eq!(guess("[startup] stage=config event=done elapsed_ms=2 project=AvevaMarineSample mdb=ALL face=ingest"), Guess::Info);
        assert_eq!(guess("[startup] 配置读取失败"), Guess::Error);
    }

    #[test]
    fn zero_counts_are_not_errors() {
        let done = "dbnum=7352 初始化完成 耗时=1252ms 冲突重试=0 超时=0；模型 lane: tx=2 根=0 失败根=0 记录=96";
        assert_eq!(guess(done), Guess::Info);
        assert_eq!(guess("errors=0 warnings=0.0"), Guess::Info);
        assert_eq!(guess("  分组重生成 10 个根完成（成功 10 / 失败 0，耗时 41ms）：24384/923, 24384/93"), Guess::Info);
        assert_eq!(guess("模型生成完成 dbnum=5101 成功=584 失败=0（耗时 8284ms）"), Guess::Info);
        assert_eq!(guess("批次失败根=2"), Guess::Error);
        assert_eq!(guess("分组重生成 16 个根完成（成功 15 / 失败 1，耗时 1004ms）"), Guess::Error);
        assert_eq!(guess("启动失败 0x80004005"), Guess::Error);
        assert_eq!(guess("批次完成 告警=1"), Guess::Warn);
    }

    #[test]
    fn cross_mark_is_an_error() {
        assert_eq!(guess("[升级 后端] ✗ 后端正在忙，一个服务都没停：队列里排着、还没跑：库 7997（model_only，design）"), Guess::Error);
        assert_eq!(guess("[升级 后端] ✓ 升级完成"), Guess::Info);
    }

    #[test]
    fn rs_server_bracketed_timestamp_levels_are_recognized() {
        assert_eq!(guess("[2026-11-27 16:00:00] INFO [preview:pv_1234] 跳过=0 失败=0"), Guess::Info);
        assert_eq!(guess("[2026-11-27 16:00:00] DEBUG [live] 节点 24381/1 展开子孙 total=5"), Guess::Info);
        assert_eq!(guess("[2026-11-27 16:00:00] WARN [preview:pv_1234] 未提取出可发布实例"), Guess::Warn);
        assert_eq!(guess("[2026-11-27 16:00:00] ERROR [http] POST /api/metadata/previews -> 500"), Guess::Error);
    }

    #[test]
    fn rs_server_bracketed_timestamp_levels() {
        assert_eq!(guess("[2026-11-27 12:34:56] INFO [startup] 启动完成（错误=0，失败重试已关闭）"), Guess::Info);
        assert_eq!(guess("[2026-11-27 12:34:56] DEBUG [http] POST /api/metadata/previews status=200"), Guess::Info);
        assert_eq!(guess("[2026-11-27 12:34:56] WARN [preview] 未提取出任何实例"), Guess::Warn);
        assert_eq!(guess("[2026-11-27 12:34:56] ERROR [preview] 查询失败"), Guess::Error);
    }
}
