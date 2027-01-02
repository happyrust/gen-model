//! SesnoRangeResolver — 宿主读取外壳（纯准入真值表、会话跳点与预算切窗算法已迁至 `aios_increment::sesno_plan`）。

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use aios_increment::sesno_plan::{self, Admission};

use aios_e3d_record::db_file_header::{DbFileHeader, SessionStamp, session_chain};

pub use aios_increment::sesno_plan::COLD_START_DB_TYPES;

#[derive(Debug, Clone)]
pub struct SesnoUpdatePlan {
    pub path: PathBuf,
    pub basic_info: DbFileHeader,
    pub db_type: String,
    pub range: RangeInclusive<i32>,
    pub db_latest_sesno: u32,
    pub file_latest_sesno: i32,
    pub cold_start: bool,
}

#[derive(Debug, Default, Clone)]
pub struct SesnoRangeResolver;

impl SesnoRangeResolver {
    pub fn new() -> Self {
        Self
    }

    fn admission(
        watermark: u32,
        file_latest_sesno: i32,
        db_type: &str,
        skip_cata: bool,
    ) -> Admission {
        sesno_plan::admission(watermark, file_latest_sesno, db_type, skip_cata)
    }

    pub async fn query_watermark(dbnum: u32) -> anyhow::Result<u32> {
        let applied = crate::store_ops::dbnum_state::applied_sesno(dbnum).await?;
        Ok(applied.max(0) as u32)
    }

    pub async fn resolve(
        &self,
        path: &Path,
        project: &str,
        dbnum: u32,
        file_latest_sesno: i32,
        skip_cata: bool,
        db_type: &str,
        max_sessions: Option<usize>,
    ) -> anyhow::Result<Option<SesnoUpdatePlan>> {
        let _ = project;
        self.resolve_window(path, dbnum, file_latest_sesno, skip_cata, db_type, max_sessions, None)
            .await
    }

    /// 预览跟随现场文件头。已冻结的批次只消费令牌覆盖的会话，后续保存由下一轮接手。
    pub(crate) async fn resolve_window(
        &self,
        path: &Path,
        dbnum: u32,
        file_latest_sesno: i32,
        skip_cata: bool,
        db_type: &str,
        max_sessions: Option<usize>,
        frozen: Option<&aios_e3d_record::frozen_source::FrozenSource>,
    ) -> anyhow::Result<Option<SesnoUpdatePlan>> {
        if skip_cata && db_type == "CATA" {
            return Ok(None);
        }

        let db_latest_sesno = Self::query_watermark(dbnum).await?;
        let cold_start =
            match Self::admission(db_latest_sesno, file_latest_sesno, db_type, skip_cata) {
                Admission::Skip => return Ok(None),
                Admission::Open { cold_start } => cold_start,
            };

        let basic_info = DbFileHeader::read(path)?;
        let frozen_end = if let Some(source) = frozen {
            anyhow::ensure!(
                basic_info.dbnum == source.dbnum() && basic_info.db_type == source.db_type(),
                "解析窗口时文件身份与冻结源不一致，dbnum={dbnum}"
            );
            Some(i32::try_from(source.target_sesno())?)
        } else {
            None
        };
        let chain = session_chain(path)?;

        Self::build_plan(
            &chain,
            path,
            basic_info,
            db_type,
            db_latest_sesno,
            cold_start,
            max_sessions,
            frozen_end,
        )
    }

    /// Convenience when caller already has `DbFileHeader` (watch path).
    pub async fn resolve_with_header(
        &self,
        path: &Path,
        project: &str,
        basic_info: DbFileHeader,
        skip_cata: bool,
        db_type: &str,
    ) -> anyhow::Result<Option<SesnoUpdatePlan>> {
        let dbnum = basic_info.dbnum as u32;
        let file_latest_sesno = basic_info.latest_sesno() as i32;
        if skip_cata && db_type == "CATA" {
            return Ok(None);
        }

        let db_latest_sesno = Self::query_watermark(dbnum).await?;
        let cold_start =
            match Self::admission(db_latest_sesno, file_latest_sesno, db_type, skip_cata) {
                Admission::Skip => return Ok(None),
                Admission::Open { cold_start } => cold_start,
            };

        let _ = project;
        let chain = session_chain(path)?;
        Self::build_plan(
            &chain,
            path,
            basic_info,
            db_type,
            db_latest_sesno,
            cold_start,
            None,
            None,
        )
    }

    fn build_plan(
        chain: &[SessionStamp],
        path: &Path,
        basic_info: DbFileHeader,
        db_type: &str,
        db_latest_sesno: u32,
        cold_start: bool,
        max_sessions: Option<usize>,
        frozen_end: Option<i32>,
    ) -> anyhow::Result<Option<SesnoUpdatePlan>> {
        let dbnum = basic_info.dbnum as u32;
        let file_latest_sesno = basic_info.latest_sesno() as i32;
        let chain_sesnos: Vec<u32> = chain.iter().map(|stamp| stamp.sesno).collect();

        let seek = sesno_plan::seek_from(db_latest_sesno, cold_start);
        let nearest = sesno_plan::nearest_large_sesno(&chain_sesnos, seek).unwrap_or(seek);
        // 文件头可能在冻结后前进。保留现场观察值，先限制执行右端，再按真实会话切预算。
        let window_end = frozen_end.unwrap_or(file_latest_sesno);
        if let Some(end) = frozen_end {
            anyhow::ensure!(
                end > 0 && end <= file_latest_sesno && chain_sesnos.contains(&(end as u32)),
                "dbnum={dbnum} 当前会话链无法覆盖冻结右端 {end}，文件最新会话 {file_latest_sesno}"
            );
        }
        let Some(full_range) = sesno_plan::window(nearest, window_end) else {
            return Ok(None);
        };

        let range = match max_sessions.filter(|limit| *limit > 0) {
            Some(limit) => {
                let sessions = sesno_plan::sessions_in_window(
                    &chain_sesnos,
                    *full_range.start(),
                    *full_range.end(),
                    limit,
                );
                let end = sesno_plan::budget_end(&sessions, *full_range.end(), Some(limit));
                if end < *full_range.end() {
                    println!(
                        "SesnoRangeResolver: dbnum={dbnum} 按 {limit} 个会话的预算收窄窗口 {}..={} → {}..={end}",
                        full_range.start(),
                        full_range.end(),
                        full_range.start(),
                    );
                }
                *full_range.start()..=end
            }
            None => full_range,
        };

        if cold_start {
            println!(
                "SesnoRangeResolver: {} cold start dbnum={}, range={}..={}",
                db_type,
                dbnum,
                range.start(),
                range.end()
            );
        }

        Ok(Some(SesnoUpdatePlan {
            path: path.to_path_buf(),
            basic_info,
            db_type: db_type.to_string(),
            range,
            db_latest_sesno,
            file_latest_sesno,
            cold_start,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(
        sessions: &[u32],
        applied: u32,
        latest: u32,
        frozen: Option<i32>,
        budget: Option<usize>,
    ) -> anyhow::Result<Option<SesnoUpdatePlan>> {
        let chain: Vec<_> = sessions.iter()
            .map(|&sesno| SessionStamp { sesno, ..Default::default() })
            .collect();
        let header = DbFileHeader {
            dbnum: 8000,
            db_type: "DESI".into(),
            latest_session: SessionStamp { sesno: latest, ..Default::default() },
            ..Default::default()
        };
        SesnoRangeResolver::build_plan(
            &chain, Path::new("ams8000_0001"), header, "DESI", applied, false, budget, frozen,
        )
    }

    #[test]
    fn later_save_does_not_widen_a_frozen_window_or_hide_the_next_save() {
        let sessions = [728, 729, 730];
        let batch = plan(&sessions, 728, 730, Some(729), None).unwrap().unwrap();
        assert_eq!(batch.range, 729..=729);
        assert_eq!(batch.file_latest_sesno, 730);
        assert_eq!(batch.basic_info.latest_sesno(), 730);
        let next = plan(&sessions, 729, 730, Some(730), None).unwrap().unwrap();
        assert_eq!(next.range, 730..=730);
        let preview = plan(&sessions, 728, 730, None, None).unwrap().unwrap();
        assert_eq!(preview.range, 729..=730);
    }

    #[test]
    fn frozen_window_limits_the_budget_to_retained_sessions() {
        let sessions = [2, 76, 77, 91];
        for (limit, end) in [(None, 77), (Some(0), 77), (Some(1), 76), (Some(2), 77)] {
            let batch = plan(&sessions, 2, 91, Some(77), limit).unwrap().unwrap();
            assert_eq!(batch.range, 76..=end);
            assert_eq!(batch.file_latest_sesno, 91);
        }
    }

    #[test]
    fn frozen_window_rejects_a_rollback_or_a_disappeared_anchor() {
        assert!(plan(&[728, 729], 728, 729, Some(730), None).is_err());
        assert!(plan(&[728, 730], 728, 730, Some(729), None).is_err());
        assert!(plan(&[728, 729, 731], 728, 731, Some(730), Some(1)).is_err());
    }

    #[test]
    fn the_budget_narrows_the_range_but_never_the_observed_file_latest() {
        let source = include_str!("sesno_range.rs");
        let build_plan = source
            .split_once("fn build_plan(")
            .expect("build_plan 必须存在")
            .1
            .split_once("#[cfg(test)]")
            .expect("build_plan 之后是测试模块")
            .0;
        assert!(
            build_plan.contains("let file_latest_sesno = basic_info.latest_sesno() as i32;"),
            "file_latest_sesno 必须直接取自文件 header"
        );
        let narrowed_at = build_plan
            .find("budget_end(&sessions")
            .expect("预算收窄必须走 budget_end 纯函数");
        let plan_at = build_plan.find("Some(SesnoUpdatePlan {").expect("组装计划");
        assert!(narrowed_at < plan_at, "收窄发生在组装计划之前");
        let plan_literal = &build_plan[plan_at..];
        assert!(
            plan_literal.contains("file_latest_sesno,"),
            "计划里的 file_latest_sesno 必须是 header 那份原值，不许被收窄右端顶掉"
        );
        let watch = source
            .split_once("pub async fn resolve_with_header(")
            .expect("看门狗路径必须存在")
            .1
            .split_once("fn build_plan(")
            .expect("看门狗路径边界")
            .0;
        assert!(
            !watch.contains("max_sessions"),
            "看门狗路径不接预算参数——预览必须看见整段待应用窗口"
        );
        assert!(
            watch.contains("None,"),
            "看门狗调 build_plan 必须显式传 None（不收窄）"
        );
    }

    #[test]
    fn admission_precedes_file_open_on_both_entry_points() {
        let source = include_str!("sesno_range.rs");
        let entries = [
            (
                concat!("pub async fn ", "resolve("),
                "/// Convenience when caller already has",
            ),
            (
                concat!("pub async fn ", "resolve_with_header("),
                concat!("fn ", "build_plan("),
            ),
        ];
        for (open_marker, close_marker) in entries {
            let body = source
                .split_once(open_marker)
                .unwrap_or_else(|| panic!("入口 {open_marker} 必须存在"))
                .1
                .split_once(close_marker)
                .unwrap_or_else(|| panic!("入口 {open_marker} 之后应有 {close_marker}"))
                .0;
            let cata_at = body
                .find(r#"skip_cata && db_type == "CATA""#)
                .expect("CATA 快速短路缺失");
            let watermark_at = body.find("query_watermark(").expect("水位查询缺失");
            let admission_at = body.find("Self::admission(").expect("准入裁决缺失");
            let open_at = body.find("session_chain(path)").expect("开文件缺失");
            assert!(
                cata_at < watermark_at,
                "{open_marker}: 跳过的 CATA 不得打水位查询: {body}"
            );
            assert!(
                watermark_at < admission_at && admission_at < open_at,
                "{open_marker}: 裁决必须先于开文件: {body}"
            );
        }
    }

    #[test]
    fn production_call_sites_pass_skip_cata_false() {
        let source = include_str!("../runtime_exec/manual_update.rs");
        let needle = concat!("SesnoRangeResolver::new()");
        let mut sites = 0;
        let mut frozen_sites = 0;
        let mut cursor = 0;
        while let Some(offset) = source[cursor..].find(needle) {
            let start = cursor + offset;
            let rest = &source[start..];
            let mut end = rest.len().min(400);
            while !rest.is_char_boundary(end) {
                end += 1;
            }
            let window = &rest[..end];
            if window.contains(".resolve_window(") {
                frozen_sites += 1;
                assert!(window.contains("cand.frozen.as_ref()"), "执行窗口缺少冻结源: {window}");
            } else {
                assert!(window.contains(".resolve("), "预览必须解析完整窗口: {window}");
            }
            assert!(
                window.contains("false,"),
                "生产调用点必须传 skip_cata=false: {window}"
            );
            sites += 1;
            cursor = start + 1;
        }
        assert_eq!(frozen_sites, 1, "仅执行路径使用冻结源");
        assert_eq!(sites, 2, "当前应恰有预览与执行两个调用点；数量变化说明有人新增/挪走了窗口解析入口，检查其 skip_cata 取值后更新本钉");
    }
}
