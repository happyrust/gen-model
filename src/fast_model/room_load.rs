//! 房间模型装载的策略、计数与认定漏斗（Spec 036 §3）。
//!
//! 常驻房间模型从设计文件装载时有两层缓存：分组（进程内两代 + 盘上分组工件）与面板几何（盘上工件，
//! 版本键与内容签名键各一份）。启动与任务开工前对齐读它们（[`RoomLoadPolicy::Reuse`]）；「重新初始化房间模型」
//! 要的是「本次结果只来自设计文件」，这四处读取一律跳过、写回照旧（另一个取值）——做完之后缓存里全是本次的
//! 条目，之后的启动照常命中。
//!
//! 装载顺手记一份账，挂在模型上、进 `/health`，启动、开工前对齐、重新初始化报的是同一套数：
//!
//! - 分组：读缓存 / 重扫设计文件各多少个库；
//! - 面板：读缓存 / 重新生成 / 无几何 / 失败各多少块，失败的逐块点名；
//! - 认定漏斗：候选房间节点 → 名字含关键字 → 房间号合规；
//! - 现行认定规则：节点类型、面板层数、关键字、命名规则。
//!
//! 本文件只有类型与纯函数：不读文件、不读库，也不认识监听限定域。

use std::collections::{BTreeSet, HashMap, HashSet};

use aios_core::RefnoEnum;

/// 装载时缓存怎么用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RoomLoadPolicy {
    /// 命中就用：进程内分组缓存、盘上分组工件、面板的版本键工件与内容签名键工件。启动与开工前对齐用它。
    #[default]
    Reuse,
    /// 以上四处一律不读，只认设计文件；生成之后照旧写回。只有「重新初始化房间模型」用它。
    Regenerate,
}

impl RoomLoadPolicy {
    /// 这次装载读不读缓存。分组与面板两处装载都只问这一句，不各自解释策略。
    pub(crate) fn reads_cache(self) -> bool {
        matches!(self, Self::Reuse)
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Reuse => "reuse",
            Self::Regenerate => "regenerate",
        }
    }
}

/// 分组装载：多少个库的分组是读缓存得到的、多少个库重扫了设计文件。两数之和 = 有文件的设计库数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GroupLoadCounts {
    pub from_cache: usize,
    pub rescanned: usize,
}

/// 房间认定漏斗：每一级留下多少。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RoomFunnel {
    /// 候选房间节点：各文件收到的分组数之和（hd 为 `FRMW`，hh 为 `SBFR`）。
    pub candidates: usize,
    /// 其中名字含关键字的。
    pub keyword_hits: usize,
    /// 其中房间号合规的——也就是在册房间数。
    pub compliant: usize,
}

/// 现行房间认定规则，给人看的那一份。只描述、不判定；取数处与判定用的是同一组常量
/// （`room_model::room_rule`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomRule {
    pub room_noun: String,
    /// 面板离房间节点最多几层。
    pub panel_depth: usize,
    pub key_words: Vec<String>,
    /// 房间号提取正则；`None` = 默认按 `-` 分割取最后一段。
    pub extract_rule: Option<String>,
    /// 房间号要满足的正则；`None` = 不校验房间号。
    pub name_rule: Option<String>,
    pub name_rule_text: String,
}

/// 一块没生成出来的在册面板。`panel` 是生成侧用的根键（与模型缺口记录里的 `panel=` 同一个写法）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct FailedPanel {
    pub dbnum: u32,
    pub panel: String,
    pub reason: String,
}

/// 面板几何的来源账：每块在册面板恰好落在三类之一，所以三类之和就是在册面板数。
///
/// 「有没有几何」不在这里——读缓存或重新生成拿回来的也可能是空的，或者事后网格预热失败；那要对着装好的
/// 模型算（[`PanelProvenance::counts`]）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PanelProvenance {
    /// 几何来自盘上工件（版本键或内容签名键命中）的面板。
    pub cached: BTreeSet<RefnoEnum>,
    /// 本次从设计文件重新生成、并拿到生成回执的面板。
    pub generated: BTreeSet<RefnoEnum>,
    /// 交给生成却没生成出来的面板，按发生顺序。
    pub failed: Vec<FailedPanel>,
}

impl PanelProvenance {
    /// 一个文件处理完。`panels` 是该文件全部在册面板及其根键；`missing` 是没命中缓存、交给生成的根键；
    /// `failed` 是其中没生成出来的 `(根键, 原因)`。
    pub(crate) fn note_file(
        &mut self,
        dbnum: u32,
        panels: &[(RefnoEnum, String)],
        missing: &[String],
        failed: &[(String, String)],
    ) {
        let missing: HashSet<&str> = missing.iter().map(String::as_str).collect();
        let failed: HashMap<&str, &str> = failed
            .iter()
            .map(|(root, reason)| (root.as_str(), reason.as_str()))
            .collect();
        for (panel, root) in panels {
            if let Some(reason) = failed.get(root.as_str()) {
                self.failed.push(FailedPanel {
                    dbnum,
                    panel: root.clone(),
                    reason: (*reason).to_string(),
                });
            } else if missing.contains(root.as_str()) {
                self.generated.insert(*panel);
            } else {
                self.cached.insert(*panel);
            }
        }
    }

    /// 整个文件的生成服务起不来：没命中缓存的那些全部算失败，同一个原因；命中缓存的照常算读缓存。
    pub(crate) fn note_file_unavailable(
        &mut self,
        dbnum: u32,
        panels: &[(RefnoEnum, String)],
        missing: &[String],
        reason: &str,
    ) {
        let failed: Vec<(String, String)> = missing
            .iter()
            .map(|root| (root.clone(), reason.to_string()))
            .collect();
        self.note_file(dbnum, panels, missing, &failed);
    }

    /// 记在账上的在册面板总数。
    pub(crate) fn registered(&self) -> usize {
        self.cached.len() + self.generated.len() + self.failed.len()
    }

    /// 对着装好的模型算四个数。`has_geometry` = 这块面板此刻在模型里有可用几何。
    ///
    /// 无几何 = 拿回来了（读缓存或重新生成）却没有可用几何的；失败的不算在内，所以
    /// `读缓存 + 重新生成 + 无几何 + 失败 = 在册` 恒成立。
    pub(crate) fn counts(&self, has_geometry: impl Fn(RefnoEnum) -> bool) -> PanelLoadCounts {
        let from_cache = self
            .cached
            .iter()
            .filter(|panel| has_geometry(**panel))
            .count();
        let regenerated = self
            .generated
            .iter()
            .filter(|panel| has_geometry(**panel))
            .count();
        PanelLoadCounts {
            registered: self.registered(),
            from_cache,
            regenerated,
            without_geometry: self.cached.len() + self.generated.len() - from_cache - regenerated,
            failed: self.failed.len(),
        }
    }
}

/// 面板的四个数（加上在册总数）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PanelLoadCounts {
    pub registered: usize,
    pub from_cache: usize,
    pub regenerated: usize,
    pub without_geometry: usize,
    pub failed: usize,
}

/// 一次装载的账，挂在模型上。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoomLoadReport {
    pub policy: RoomLoadPolicy,
    pub groups: GroupLoadCounts,
    pub funnel: RoomFunnel,
    pub rule: RoomRule,
    pub panels: PanelProvenance,
}

impl RoomLoadReport {
    /// 对着模型此刻的几何算出可以报出去的那一份。
    pub(crate) fn summarize(&self, has_geometry: impl Fn(RefnoEnum) -> bool) -> RoomLoadSummary {
        RoomLoadSummary {
            policy: self.policy,
            groups: self.groups,
            funnel: self.funnel,
            rule: self.rule.clone(),
            panels: self.panels.counts(has_geometry),
            failed_panels: self.panels.failed.clone(),
        }
    }
}

/// `failed_panels` 最多列这么多条；总数另有一格（`panels_failed`）。
pub(crate) const FAILED_PANELS_LISTED: usize = 50;

/// [`RoomLoadReport`] 对着模型算好之后的样子：`/health` 与重新初始化回执都从这一份渲染。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoomLoadSummary {
    pub policy: RoomLoadPolicy,
    pub groups: GroupLoadCounts,
    pub funnel: RoomFunnel,
    pub rule: RoomRule,
    pub panels: PanelLoadCounts,
    /// 全部失败面板；渲染时截到 [`FAILED_PANELS_LISTED`]。
    pub failed_panels: Vec<FailedPanel>,
}

impl RoomLoadSummary {
    pub(crate) fn funnel_json(&self) -> serde_json::Value {
        serde_json::json!({
            "candidates": self.funnel.candidates,
            "keyword_hits": self.funnel.keyword_hits,
            "compliant": self.funnel.compliant,
        })
    }

    pub(crate) fn rule_json(&self) -> serde_json::Value {
        serde_json::json!({
            "room_noun": self.rule.room_noun,
            "panel_depth": self.rule.panel_depth,
            "key_words": self.rule.key_words,
            "extract_rule": self.rule.extract_rule,
            "name_rule": self.rule.name_rule,
            "name_rule_text": self.rule.name_rule_text,
        })
    }

    /// 装载计数。键名与重新初始化回执 `generate` 段里的同名格一致。
    pub(crate) fn load_json(&self) -> serde_json::Value {
        let listed: Vec<&FailedPanel> = self
            .failed_panels
            .iter()
            .take(FAILED_PANELS_LISTED)
            .collect();
        serde_json::json!({
            "policy": self.policy.as_str(),
            "groups_from_cache": self.groups.from_cache,
            "groups_rescanned": self.groups.rescanned,
            "panels": self.panels.registered,
            "panels_from_cache": self.panels.from_cache,
            "panels_regenerated": self.panels.regenerated,
            "panels_without_geometry": self.panels.without_geometry,
            "panels_failed": self.panels.failed,
            "failed_panels": listed,
        })
    }
}

/// `/health.room_build.resident` 的三格。没有装载报告（没有模型，或模型不是从文件装的）时三格都是 `null`
/// ——拿不到就说拿不到，不填 0。
pub(crate) fn health_fields(
    summary: Option<&RoomLoadSummary>,
) -> [(&'static str, serde_json::Value); 3] {
    match summary {
        Some(summary) => [
            ("funnel", summary.funnel_json()),
            ("rule", summary.rule_json()),
            ("load", summary.load_json()),
        ],
        None => [
            ("funnel", serde_json::Value::Null),
            ("rule", serde_json::Value::Null),
            ("load", serde_json::Value::Null),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aios_core::RefU64;

    fn panel(id: u32) -> RefnoEnum {
        RefnoEnum::from(RefU64::from_two_nums(24381, id))
    }

    fn root(id: u32) -> String {
        format!("24381/{id}")
    }

    fn file_panels(ids: &[u32]) -> Vec<(RefnoEnum, String)> {
        ids.iter().map(|id| (panel(*id), root(*id))).collect()
    }

    fn rule() -> RoomRule {
        RoomRule {
            room_noun: "FRMW".to_string(),
            panel_depth: 2,
            key_words: vec!["-RM".to_string()],
            extract_rule: None,
            name_rule: Some(r"^[A-Z]\d{3}$".to_string()),
            name_rule_text: "规则说明".to_string(),
        }
    }

    #[test]
    fn only_reuse_reads_the_caches() {
        assert!(RoomLoadPolicy::Reuse.reads_cache());
        assert!(!RoomLoadPolicy::Regenerate.reads_cache());
        assert_eq!(RoomLoadPolicy::default(), RoomLoadPolicy::Reuse);
        assert_eq!(RoomLoadPolicy::Reuse.as_str(), "reuse");
        assert_eq!(RoomLoadPolicy::Regenerate.as_str(), "regenerate");
    }

    /// 三类来源各就各位；无几何 = 拿回来却没有几何的，失败的不算在内；四个数加起来等于在册。
    #[test]
    fn panel_counts_add_up_and_missing_geometry_excludes_failures() {
        let mut provenance = PanelProvenance::default();
        // 7997：1、2 读缓存；3、4、5 交给生成，其中 5 没生成出来。
        provenance.note_file(
            7997,
            &file_panels(&[1, 2, 3, 4, 5]),
            &[root(3), root(4), root(5)],
            &[(root(5), "no generation receipt".to_string())],
        );
        // 8000：6 读缓存。
        provenance.note_file(8000, &file_panels(&[6]), &[], &[]);

        assert_eq!(
            provenance.cached,
            BTreeSet::from([panel(1), panel(2), panel(6)])
        );
        assert_eq!(provenance.generated, BTreeSet::from([panel(3), panel(4)]));
        assert_eq!(
            provenance.failed,
            vec![FailedPanel {
                dbnum: 7997,
                panel: root(5),
                reason: "no generation receipt".to_string(),
            }]
        );
        assert_eq!(provenance.registered(), 6);

        // 模型里 2（读缓存）与 4（重新生成）没有可用几何。
        let with_geometry = BTreeSet::from([panel(1), panel(3), panel(6)]);
        let counts = provenance.counts(|panel| with_geometry.contains(&panel));
        assert_eq!(
            counts,
            PanelLoadCounts {
                registered: 6,
                from_cache: 2,
                regenerated: 1,
                without_geometry: 2,
                failed: 1,
            }
        );
        assert_eq!(
            counts.from_cache + counts.regenerated + counts.without_geometry + counts.failed,
            counts.registered,
            "四个数要对得上在册总数"
        );

        // 全部有几何：无几何为 0，失败那一块仍然只算失败。
        let all = provenance.counts(|_| true);
        assert_eq!(
            (
                all.from_cache,
                all.regenerated,
                all.without_geometry,
                all.failed
            ),
            (3, 2, 0, 1)
        );
    }

    /// 整个文件的生成服务起不来：只有没命中缓存的那些算失败，逐块点名、同一个原因。
    #[test]
    fn a_file_without_a_generation_service_fails_only_its_uncached_panels() {
        let mut provenance = PanelProvenance::default();
        provenance.note_file_unavailable(
            7997,
            &file_panels(&[1, 2, 3]),
            &[root(2), root(3)],
            "e3d-service-unavailable: missing CATA",
        );
        assert_eq!(provenance.cached, BTreeSet::from([panel(1)]));
        assert!(provenance.generated.is_empty());
        assert_eq!(
            provenance
                .failed
                .iter()
                .map(|failed| (failed.dbnum, failed.panel.as_str(), failed.reason.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (7997, "24381/2", "e3d-service-unavailable: missing CATA"),
                (7997, "24381/3", "e3d-service-unavailable: missing CATA"),
            ]
        );
    }

    /// `/health` 三格的形状：有报告时各格有数；失败面板最多列 50 条而总数照实；不校验房间号的层级
    /// `name_rule` 是 `null`；没有报告时三格都是 `null`。
    #[test]
    fn the_health_fields_render_counts_and_say_null_when_there_is_nothing_to_report() {
        let mut provenance = PanelProvenance::default();
        provenance.note_file(7997, &file_panels(&[1, 2]), &[root(2)], &[]);
        let ids: Vec<u32> = (100..160).collect();
        let roots: Vec<String> = ids.iter().map(|id| root(*id)).collect();
        provenance.note_file_unavailable(8000, &file_panels(&ids), &roots, "boom");
        let report = RoomLoadReport {
            policy: RoomLoadPolicy::Regenerate,
            groups: GroupLoadCounts {
                from_cache: 0,
                rescanned: 29,
            },
            funnel: RoomFunnel {
                candidates: 2889,
                keyword_hits: 220,
                compliant: 215,
            },
            rule: rule(),
            panels: provenance,
        };
        let summary = report.summarize(|_| true);
        let fields = health_fields(Some(&summary));
        assert_eq!(fields.map(|(name, _)| name), ["funnel", "rule", "load"]);
        let [(_, funnel), (_, rule_json), (_, load)] = health_fields(Some(&summary));
        assert_eq!(
            funnel,
            serde_json::json!({ "candidates": 2889, "keyword_hits": 220, "compliant": 215 })
        );
        assert_eq!(
            rule_json,
            serde_json::json!({
                "room_noun": "FRMW",
                "panel_depth": 2,
                "key_words": ["-RM"],
                "extract_rule": serde_json::Value::Null,
                "name_rule": r"^[A-Z]\d{3}$",
                "name_rule_text": "规则说明",
            })
        );
        assert_eq!(load["policy"], "regenerate");
        assert_eq!(load["groups_from_cache"], 0);
        assert_eq!(load["groups_rescanned"], 29);
        assert_eq!(load["panels"], 62);
        assert_eq!(load["panels_from_cache"], 1);
        assert_eq!(load["panels_regenerated"], 1);
        assert_eq!(load["panels_without_geometry"], 0);
        assert_eq!(load["panels_failed"], 60, "总数照实，不随列表截断");
        let listed = load["failed_panels"].as_array().expect("列表");
        assert_eq!(listed.len(), FAILED_PANELS_LISTED);
        assert_eq!(
            listed[0],
            serde_json::json!({ "dbnum": 8000, "panel": "24381/100", "reason": "boom" })
        );
        assert_eq!(
            load.as_object().expect("对象").len(),
            9,
            "装载计数就这 9 格，增减要同步接口文档: {load}"
        );

        let unchecked = RoomLoadSummary {
            rule: RoomRule {
                room_noun: "SBFR".to_string(),
                panel_depth: 1,
                key_words: Vec::new(),
                extract_rule: None,
                name_rule: None,
                name_rule_text: "不校验".to_string(),
            },
            ..summary.clone()
        };
        assert_eq!(unchecked.rule_json()["name_rule"], serde_json::Value::Null);
        assert_eq!(unchecked.rule_json()["key_words"], serde_json::json!([]));

        for (name, value) in health_fields(None) {
            assert!(
                value.is_null(),
                "没有装载报告时 {name} 必须是 null，不是 0: {value}"
            );
        }
    }

    // ------------------------------------------------------------------------------------------
    // 源码钉（Spec 036 T108）：谁在要「全部重新生成」是一张表。
    // ------------------------------------------------------------------------------------------

    fn each_rs_file(dir: &std::path::Path, visit: &mut impl FnMut(&std::path::Path, &str)) {
        let entries = std::fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("读取目录 {} 失败: {error}", dir.display()));
        for entry in entries {
            let path = entry.expect("目录项不可读").path();
            if path.is_dir() {
                each_rs_file(&path, visit);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text = std::fs::read_to_string(&path)
                    .unwrap_or_else(|error| panic!("读取 {} 失败: {error}", path.display()));
                visit(&path, &text);
            }
        }
    }

    /// 生产代码段：到第一个 `#[cfg(test)]` 紧跟内联 `mod xxx {` 为止（外置的测试模块声明不截）。
    fn production_part(text: &str) -> &str {
        const ATTRIBUTE: &str = "#[cfg(test)]";
        let mut from = 0;
        while let Some(found) = text[from..].find(ATTRIBUTE) {
            let at = from + found;
            let line = text[at + ATTRIBUTE.len()..]
                .trim_start()
                .lines()
                .next()
                .unwrap_or_default()
                .trim();
            let line = line
                .strip_prefix("pub(crate) ")
                .or_else(|| line.strip_prefix("pub "))
                .unwrap_or(line);
            if line.starts_with("mod ") && line.ends_with('{') {
                return &text[..at];
            }
            from = at + ATTRIBUTE.len();
        }
        text
    }

    /// 代码行（去掉 `//` 之后的注释）里出现 `needle` 的 `文件:所在函数`，去重、排序。
    fn production_sites(needle: &str) -> Vec<String> {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let src_root = root.join("src");
        let server_root = root.join("crates/aios-server/src");
        let mut sites = Vec::new();
        for scan_root in [&src_root, &server_root] {
            each_rs_file(scan_root, &mut |path, text| {
                let file = if path.starts_with(&src_root) {
                    path.strip_prefix(&src_root)
                        .expect("src 之下")
                        .to_string_lossy()
                        .replace('\\', "/")
                } else {
                    path.strip_prefix(&root)
                        .expect("仓库根之下")
                        .to_string_lossy()
                        .replace('\\', "/")
                };
                // 这个取值的定义处不算「有人在要」。
                if file == "fast_model/room_load.rs" {
                    return;
                }
                // 整个文件都是测试的模块（父模块里 `#[cfg(test)] mod xxx_tests;` 声明的那种）没有内联测试段
                // 可截，按文件名认：以 `_tests.rs` 结尾、叫 `tests.rs`、在 `tests/` 或 `test/` 目录下。
                if file.ends_with("_tests.rs")
                    || file.ends_with("/tests.rs")
                    || file.contains("/tests/")
                    || file.starts_with("test/")
                {
                    return;
                }
                let mut current_fn = String::from("<file>");
                for line in production_part(text).lines() {
                    let code = line.split("//").next().unwrap_or_default();
                    let trimmed = code.trim_start();
                    let signature = ["pub(crate) ", "pub(super) ", "pub "]
                        .iter()
                        .find_map(|prefix| trimmed.strip_prefix(prefix))
                        .unwrap_or(trimmed);
                    let signature = ["const ", "async ", "unsafe "]
                        .iter()
                        .fold(signature, |s, prefix| s.strip_prefix(prefix).unwrap_or(s));
                    if let Some(rest) = signature.strip_prefix("fn ") {
                        current_fn = rest
                            .split(|c: char| c == '(' || c == '<')
                            .next()
                            .unwrap_or_default()
                            .to_string();
                    }
                    if code.contains(needle) {
                        let site = format!("{file}::{current_fn}");
                        if !sites.contains(&site) {
                            sites.push(site);
                        }
                    }
                }
            });
        }
        sites.sort();
        sites
    }

    /// 「全部重新生成」只许重新初始化那一条调用链要：启动与任务开工前对齐一旦也要它，每次启动、每个任务开工都
    /// 整份重扫设计文件——不报错，只是慢，而且把缓存变成摆设。新增调用点先确认它确实是「人按下的重新初始化」，
    /// 再进这张表。
    #[test]
    fn regenerate_is_requested_only_by_the_reinitialize_entry() {
        let needle = ["RoomLoadPolicy::", "Regenerate"].concat();
        assert_eq!(
            production_sites(&needle),
            vec!["crates/aios-server/src/handlers/rooms.rs::run_rooms_rebuild".to_string()],
            "要「全部重新生成」的生产调用点变了"
        );

        // 启动入口不接策略参数：「启动只读缓存」由签名保证，不靠调用方自觉。
        let resident = production_part(include_str!("room_resident.rs")).replace("\r\n", "\n");
        let startup = resident
            .split_once("pub(crate) async fn initialize_at_startup(")
            .expect("启动入口")
            .1
            .split_once("\n}\n")
            .expect("函数总有结尾")
            .0;
        // 签名到行首的右括号为止（参数里的 `impl Fn(&str) -> bool` 也有「) -> 」，不能切在那里）。
        let (signature, body) = startup.split_once("\n) -> ").expect("签名与函数体");
        assert!(
            !signature.contains("RoomLoadPolicy"),
            "启动入口的签名不接策略参数: {signature}"
        );
        assert!(
            body.contains("RoomLoadPolicy::Reuse"),
            "启动入口内部固定读缓存: {body}"
        );

        // 任务开工前对齐传的是读缓存。
        let refresh = resident
            .split_once("pub(crate) async fn refresh_before_task(")
            .expect("开工前对齐")
            .1
            .split_once("\n}\n")
            .expect("函数总有结尾")
            .0;
        let rebuild = refresh
            .split_once("initialize_file_backed_at_startup(")
            .expect("开工前对齐经装载器换代")
            .1
            .split_once(".await")
            .expect("调用总有结尾")
            .0;
        assert!(
            rebuild.contains("RoomLoadPolicy::Reuse"),
            "开工前对齐读缓存: {rebuild}"
        );
    }
}
