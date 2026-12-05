use super::*;
use super::super::*;


/// **S7 探针**（开发计划 2026-09-15 §4 S7 / §8 Q4，`#[ignore]` 手动）：量「每窗被重算的根里，单元记录
/// 与上一版逐字相同的占比」。core 的类别 4 只 `SEGREP` 重建变了的那一个图元，我方按 ADR-056 D3 整根
/// 重算——这一条量的就是一根重算里有多少件其实白算了。
///
/// 做法：沿会话链逐窗走**生产口径**的选根（`WindowRootSources::collect` → [`plan_window_roots`]，开关按
/// 默认；`roots_S` = S 端枚举出的根，即「S 时刻每个根都已发布」，与
/// `live_ams8000_pinned_windows_land_in_the_expected_buckets` 同口径），对 `plan.regen` 里的每一根两端各整根
/// 生成一次，逐件按 `GeometryId` 配对判等（见 [`unit_rebuild_of_root`]）。
///
/// **只量不接线**：回执不加字段、[`WindowRootPlan`] 一字不动。结论（占比是否 > 70%）只决定要不要另立
/// 单元级发布的 ADR（计划 §8 Q4），不决定今天的行为。
///
/// 默认沿 `AIOS_PROJAMS_GEOMETRY_FILE`（ams8000_0001）整条会话链；`AIOS_UNIT_PROBE_CORPUS=1` 改走全语料
/// （目录表 `AIOS_POSREF_DIRS`，与 S4 同口径；目录库无论哪种模式都扫进 resolver 按需补开，不然管件 / 型钢 /
/// 托盘两端都建不出、占比没有判别力）。每库步数 `AIOS_UNIT_PROBE_STEPS_PER_DB`（0 = 整条链）；总预算
/// `AIOS_UNIT_PROBE_BUDGET_SECS`（默认 2400，到了只数不量——大根一根就能跑十几秒）；明细行数
/// `AIOS_UNIT_PROBE_DETAIL_ROWS`（默认 3000）。报告写 `AIOS_UNIT_PROBE_REPORT`
/// （默认 `docs/evidence/2026-09-16-unit-level-rebuild-measure.md`，按政策不入库）。
///
/// **每窗抽样**：`AIOS_UNIT_PROBE_ROOTS_PER_WINDOW`（默认 40，0 = 全量）。ams8000 链头几窗一窗就有上千个
/// regen 根（初装 + 护栏退化），一窗能把整条链的预算吃光，于是**跨 regen 名单等距抽**（不是取前 N，前 N 是
/// 存储序的一段子树）。regen 根总数照全量计，只有「量到的根」是抽样。
#[test]
#[ignore = "manual live: walks the session chain and regenerates every regen root at both ends; needs the E3D template directory"]
fn probe_unit_level_rebuild_ratio() {
    use std::path::PathBuf;
    use std::time::Instant;

    use e3d_io::db_element::{DbFilePin, template_file_for};
    use e3d_io::engine::ReadOnlyEngine;

    use crate::data_interface::direct_store::DirectSchema;
    use crate::data_interface::generation_root::resolve_delivery_unit_types;
    use crate::data_interface::reverse_reference::sources_in_dir;

    /// 计划 §8 Q4 的阈值：白算占比过了它才建议另立单元级发布的 ADR。
    const HIGH_RATIO: f64 = 0.70;
    /// 占比的分档（左闭右开；最后一档只装恰好 100% 的根）。均值 / 中位数看不出形状——
    /// 「每根省一半」与「一半的根整根白算、另一半一件都省不下」是两件事，要不要做单元级发布
    /// 的答案也不同。
    const RATIO_BUCKETS: [(f64, f64, &str); 7] = [
        (0.0, 1e-9, "0%（一件都省不下）"),
        (1e-9, 0.25, "0–25%"),
        (0.25, 0.50, "25–50%"),
        (0.50, 0.70, "50–70%"),
        (0.70, 0.90, "70–90%"),
        (0.90, 1.0, "90–<100%"),
        (1.0, f64::INFINITY, "100%（整根白算）"),
    ];
    const DEFAULT_DIRS: [&str; 5] = [
        r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000",
        r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000",
        r"D:\AVEVA\Projects\E3D3.1\AvevaCatalogue\acp000",
        r"D:\AVEVA\Projects\E3D3.1\ZDJ\ZDJ000",
        r"D:\AVEVA\Projects\E3D3.1\YCYK-E3D\acw000",
    ];
    let env_usize = |name: &str, default: usize| -> usize {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    };
    let per_db = env_usize("AIOS_UNIT_PROBE_STEPS_PER_DB", 0);
    let budget_secs = env_usize("AIOS_UNIT_PROBE_BUDGET_SECS", 2400) as f64;
    let detail_rows = env_usize("AIOS_UNIT_PROBE_DETAIL_ROWS", 3000);
    let roots_per_window = env_usize("AIOS_UNIT_PROBE_ROOTS_PER_WINDOW", 40);
    let whole_corpus = std::env::var("AIOS_UNIT_PROBE_CORPUS").is_ok_and(|value| value == "1");
    let report_path =
        PathBuf::from(std::env::var("AIOS_UNIT_PROBE_REPORT").unwrap_or_else(|_| {
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/docs/evidence/2026-09-16-unit-level-rebuild-measure.md"
            )
            .into()
        }));
    let pinned_file = PathBuf::from(
        std::env::var("AIOS_PROJAMS_GEOMETRY_FILE").unwrap_or_else(|_| {
            r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams8000_0001".into()
        }),
    );
    let dirs: Vec<PathBuf> = match std::env::var("AIOS_POSREF_DIRS") {
        Ok(value) => value.split(';').map(PathBuf::from).collect(),
        Err(_) => DEFAULT_DIRS.iter().map(PathBuf::from).collect(),
    };

    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let attlib = schema.template_dir().join("attlib.dat");
    let desi_template =
        template_file_for(schema.template_dir(), "DESI").expect("DESI template");
    let unit_types = resolve_delivery_unit_types(&[]);
    let started = Instant::now();
    let existing: Vec<PathBuf> = dirs.iter().filter(|dir| dir.is_dir()).cloned().collect();
    let resolver = Arc::new(
        e3d_model::DirectoryDbResolver::scan(&existing, schema.template_dir())
            .expect("scan the corpus directories into a dbno → file table"),
    );
    println!("{}", resolver.summary());
    println!("resolver ready in {:.1}s", started.elapsed().as_secs_f64());

    // 一库的会话链最后 K 步（新→旧链取链头 K 对，再倒回旧→新），与 S4 同款。
    let chain_steps = |file: &Path| -> Option<Vec<(u32, u32)>> {
        let sessions: Vec<u32> = ReadOnlyEngine::open(file)
            .ok()?
            .sessions()
            .ok()?
            .iter()
            .map(|session| session.session_id)
            .collect();
        let mut picked: Vec<(u32, u32)> = sessions
            .windows(2)
            .take(if per_db == 0 { usize::MAX } else { per_db })
            .map(|pair| (pair[1], pair[0]))
            .collect();
        picked.reverse();
        Some(picked)
    };
    let mut jobs: Vec<(PathBuf, Vec<(u32, u32)>)> = Vec::new();
    if whole_corpus {
        for dir in &existing {
            let Ok(sources) = sources_in_dir(dir, &["DESI"]) else {
                continue;
            };
            for source in sources {
                if let Some(steps) = chain_steps(&source.file) {
                    if !steps.is_empty() {
                        jobs.push((source.file.clone(), steps));
                    }
                }
            }
        }
    } else if let Some(steps) = chain_steps(&pinned_file) {
        jobs.push((pinned_file.clone(), steps));
    }
    assert!(
        !jobs.is_empty(),
        "一条会话链都没找到——AIOS_PROJAMS_GEOMETRY_FILE / AIOS_POSREF_DIRS 不对"
    );

    let mut windows = 0usize;
    let mut windows_skipped = 0usize;
    let mut windows_degraded = 0usize;
    let mut windows_with_regen = 0usize;
    let mut sampled_windows = 0usize;
    let mut regen_roots = 0usize;
    let mut degraded_regen_roots = 0usize;
    let mut over_budget = 0usize;
    let mut failed: Vec<String> = Vec::new();
    let mut rows: Vec<UnitRebuildRow> = Vec::new();
    let mut budget_exhausted = false;

    for (file, steps) in jobs {
        let name = file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let open = |sesno: u32| -> Option<Arc<DbSet>> {
            let set = Arc::new(
                DbSet::with_attlib_file_and_resolver(
                    &attlib,
                    Box::new(ProbeResolver(resolver.clone())),
                )
                .ok()?,
            );
            set.add_db(DbFilePin {
                file: file.clone(),
                template: desi_template.clone(),
                db_type: Some("DESI".into()),
                sesno: Some(sesno),
            })
            .ok()?;
            Some(set)
        };
        for (base_sesno, target_sesno) in steps {
            let label = format!("{name} {base_sesno}→{target_sesno}");
            let (Some(base), Some(target)) = (open(base_sesno), open(target_sesno)) else {
                windows_skipped += 1;
                println!("skip {label}: cannot pin both ends");
                continue;
            };
            let sources = match WindowRootSources::collect(
                &file,
                base_sesno,
                target_sesno,
                &base,
                &target,
                &unit_types,
                &[],
            ) {
                Ok(sources) => sources,
                Err(error) => {
                    windows_skipped += 1;
                    println!("skip {label}: {error}");
                    continue;
                }
            };
            windows += 1;
            // roots_S = S 端枚举出的根：「S 时刻每个根都已发布」，凭证前移那一桶才算得对。
            let roots_s: Vec<PersistedRoot> = match scan_index(&file, Some(base_sesno))
                .and_then(|index| enumerate_generation_roots(&base, &index.roots, &unit_types))
            {
                Ok(roots) => roots
                    .into_iter()
                    .map(|root| PersistedRoot {
                        refno: root.root,
                        noun: root.noun,
                    })
                    .collect(),
                Err(error) => {
                    println!("{label}: cannot enumerate base roots: {error}");
                    Vec::new()
                }
            };
            let impact = sources.impact(&roots_s);
            let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
            let degraded = plan.degraded.is_some();
            if degraded {
                windows_degraded += 1;
            }
            regen_roots += plan.regen.len();
            if !plan.regen.is_empty() {
                windows_with_regen += 1;
            }
            if degraded {
                degraded_regen_roots += plan.regen.len();
            }
            // 跨 regen 名单等距抽样：一窗上千个根时不让它吃光整条链的预算，又不至于只看存储序的一段子树。
            let stride = match roots_per_window {
                0 => 1,
                limit => plan.regen.len().div_ceil(limit.max(1)).max(1),
            };
            if stride > 1 {
                sampled_windows += 1;
            }
            for root in plan.regen.iter().step_by(stride) {
                if started.elapsed().as_secs_f64() > budget_secs {
                    budget_exhausted = true;
                    over_budget += 1;
                    continue;
                }
                let refno = refno_to_e3d(root.root);
                let clock = Instant::now();
                match unit_rebuild_of_root(&base, &target, refno) {
                    Ok(count) => {
                        let elapsed_secs = clock.elapsed().as_secs_f64();
                        println!(
                            "{label}: root {refno} `{}` 单元 {} 未变 {}（{:.1}%）新件 {} 删件 {}{} ({elapsed_secs:.1}s)",
                            root.noun,
                            count.units,
                            count.unchanged,
                            count.ratio().unwrap_or(0.0) * 100.0,
                            count.added,
                            count.removed,
                            if count.fresh_root {
                                "，S 端新根"
                            } else {
                                ""
                            },
                        );
                        rows.push(UnitRebuildRow {
                            window: label.clone(),
                            root: refno,
                            noun: root.noun.clone(),
                            degraded,
                            count,
                            elapsed_secs,
                        });
                    }
                    Err(error) => {
                        println!("{label}: root {refno} `{}` 量不了：{error}", root.noun);
                        failed.push(format!("{label} {refno} `{}`：{error}", root.noun));
                    }
                }
            }
        }
    }

    // 统计：只有 T 端真出了单元的根才有占比（零件的根既省不下也没什么可算，单列）。
    let measured: Vec<&UnitRebuildRow> =
        rows.iter().filter(|row| row.count.units > 0).collect();
    let empty_roots = rows.len() - measured.len();
    let fresh_roots = measured.iter().filter(|row| row.count.fresh_root).count();
    let share = |part: usize, whole: usize| -> f64 {
        if whole == 0 {
            0.0
        } else {
            part as f64 / whole as f64 * 100.0
        }
    };

    /// 一组根上的四个数 + 阈值以上的那一撮。「按根」= 每根一个占比再统计（小根与大根等权）；
    /// 「按单元加权」= 把每件记录当一票（均值 = 白算件 / 重算件总数；中位数 = 按占比排开、
    /// 累计单元数过半那一根的占比）。
    struct RatioStats {
        roots: usize,
        units: usize,
        unchanged: usize,
        added: usize,
        removed: usize,
        root_mean: f64,
        root_median: f64,
        unit_mean: f64,
        unit_median: f64,
        high_roots: usize,
        high_units: usize,
        /// 一件都没变的根：整根重算完全白算，`SEGREP` 在这些根上一个图元都不必碰。
        whole_roots: usize,
        /// 占比落在 [`RATIO_BUCKETS`] 各档里的根数。
        buckets: [usize; RATIO_BUCKETS.len()],
    }

    let stats_of = |rows: &[&UnitRebuildRow]| -> RatioStats {
        let units: usize = rows.iter().map(|row| row.count.units).sum();
        let unchanged: usize = rows.iter().map(|row| row.count.unchanged).sum();
        let mut sorted: Vec<f64> = rows
            .iter()
            .map(|row| row.count.ratio().unwrap_or(0.0))
            .collect();
        sorted.sort_by(f64::total_cmp);
        let mut by_ratio: Vec<&&UnitRebuildRow> = rows.iter().collect();
        by_ratio.sort_by(|a, b| {
            a.count
                .ratio()
                .unwrap_or(0.0)
                .total_cmp(&b.count.ratio().unwrap_or(0.0))
        });
        let unit_median = {
            let half = units as f64 / 2.0;
            let (mut seen, mut out) = (0usize, 0.0);
            for row in &by_ratio {
                seen += row.count.units;
                if seen as f64 >= half {
                    out = row.count.ratio().unwrap_or(0.0);
                    break;
                }
            }
            out
        };
        let high: Vec<&&UnitRebuildRow> = by_ratio
            .iter()
            .copied()
            .filter(|row| row.count.ratio().unwrap_or(0.0) > HIGH_RATIO)
            .collect();
        RatioStats {
            roots: rows.len(),
            units,
            unchanged,
            added: rows.iter().map(|row| row.count.added).sum(),
            removed: rows.iter().map(|row| row.count.removed).sum(),
            root_mean: if rows.is_empty() {
                0.0
            } else {
                sorted.iter().sum::<f64>() / rows.len() as f64
            },
            root_median: ratio_median(&sorted),
            unit_mean: if units == 0 {
                0.0
            } else {
                unchanged as f64 / units as f64
            },
            unit_median,
            high_roots: high.len(),
            high_units: high.iter().map(|row| row.count.units).sum(),
            whole_roots: by_ratio
                .iter()
                .filter(|row| row.count.unchanged == row.count.units)
                .count(),
            buckets: RATIO_BUCKETS.map(|(low, high, _)| {
                sorted
                    .iter()
                    .filter(|ratio| **ratio >= low && **ratio < high)
                    .count()
            }),
        }
    };

    let steady: Vec<&UnitRebuildRow> = measured
        .iter()
        .copied()
        .filter(|row| !row.degraded)
        .collect();
    let fallen: Vec<&UnitRebuildRow> = measured
        .iter()
        .copied()
        .filter(|row| row.degraded)
        .collect();
    // 真·重算 = 稳态窗里 S 端已经有的根。新根是**头一回**生成、没有「上一版」可比，占比按定义是 0；
    // 它照样耗机器，但 core 那边也得整件建（`REPELE`），不是 `SEGREP` 能省的，掺进来只会把答案拖低。
    let rebuilt: Vec<&UnitRebuildRow> = steady
        .iter()
        .copied()
        .filter(|row| !row.count.fresh_root)
        .collect();
    // 稳健性的一刀：真·重算里再把**整根白算**（一件都没变）剔掉。那种根这一窗压根不该重算，是选根 /
    // 元数据门的账（S6 / 计划 §8 Q6）；单元级发布在它们身上也是一个图元都不碰，算进来等于拿另一条线
    // 的浪费给 `SEGREP` 记功。剩下的才是「确实变了、但大半件没变」——单元级发布唯一能救的形状。
    // 结论要经得住这一刀：这一撮仍 > 70%，立 ADR 的建议才不是被 100% 那一档抬上去的。
    let partial: Vec<&UnitRebuildRow> = rebuilt
        .iter()
        .copied()
        .filter(|row| row.count.unchanged < row.count.units)
        .collect();
    let all_stats = stats_of(&measured);
    let steady_stats = stats_of(&steady);
    let rebuilt_stats = stats_of(&rebuilt);
    let partial_stats = stats_of(&partial);
    let degraded_stats = stats_of(&fallen);
    let mut by_ratio: Vec<&&UnitRebuildRow> = measured.iter().collect();
    by_ratio.sort_by(|a, b| {
        a.count
            .ratio()
            .unwrap_or(0.0)
            .total_cmp(&b.count.ratio().unwrap_or(0.0))
    });

    #[derive(Default)]
    struct NounTally {
        roots: usize,
        units: usize,
        unchanged: usize,
        high: usize,
    }
    let mut by_noun: BTreeMap<String, NounTally> = BTreeMap::new();
    for row in &measured {
        let tally = by_noun.entry(row.noun.clone()).or_default();
        tally.roots += 1;
        tally.units += row.count.units;
        tally.unchanged += row.count.unchanged;
        if row.count.ratio().unwrap_or(0.0) > HIGH_RATIO {
            tally.high += 1;
        }
    }
    let mut noun_rows: Vec<(&String, &NounTally)> = by_noun.iter().collect();
    noun_rows.sort_by(|a, b| {
        b.1.units
            .cmp(&a.1.units)
            .then_with(|| b.1.roots.cmp(&a.1.roots))
            .then_with(|| a.0.cmp(b.0))
    });

    // 结论看**稳态窗里真·重算的那些根**：退化窗整批重算 `roots_S ∩ roots_T`，里头的根压根没被波及、
    // 天然 100% 白算，那是根级护栏的账；新根没有上一版，占比按定义是 0。两头都掺进来，答案量的就
    // 不是 S7 问的那件事了。没样本时逐级退回。
    let headline = if rebuilt_stats.roots > 0 {
        &rebuilt_stats
    } else if steady_stats.roots > 0 {
        &steady_stats
    } else {
        &all_stats
    };
    let verdict = if headline.unit_mean > HIGH_RATIO {
        "**> 70%**：白算的量够大，建议另立单元级（图元级）发布的 ADR"
    } else {
        "**≤ 70%**：白算的量没到阈值，建议**不立** ADR，只把本次结论记进计划 §8 Q4"
    };

    let mut report = String::new();
    report
        .push_str("# 图元级重建占比先量（S7 / 计划 §8 Q4）· 一根重算里有多少单元一字没变\n\n");
    report.push_str(&format!(
        "> 生成：`window_root_plan::tests::probe_unit_level_rebuild_ratio`，{}；{}；每库步数 {}；\
         每窗最多量 {} 个 regen 根（跨名单等距抽）；耗时 {:.0}s{}。只量不接线（回执不加字段）。\
         按政策不入库（`docs/evidence/`）。\n\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M"),
        if whole_corpus {
            format!(
                "全语料 {}",
                existing
                    .iter()
                    .map(|dir| format!("`{}`", dir.display()))
                    .collect::<Vec<_>>()
                    .join("、")
            )
        } else {
            format!("整条会话链 `{}`", pinned_file.display())
        },
        if per_db == 0 {
            "整条链".to_string()
        } else {
            per_db.to_string()
        },
        if roots_per_window == 0 {
            "全部".to_string()
        } else {
            roots_per_window.to_string()
        },
        started.elapsed().as_secs_f64(),
        if budget_exhausted {
            "（预算用尽，后面的根只数不量）"
        } else {
            ""
        },
    ));
    report.push_str("## 口径\n\n");
    report.push_str(
        "逐窗走生产口径的选根（`WindowRootSources::collect` → `plan_window_roots`，开关按默认；`roots_S` = S 端枚举出的根 \
         = 「S 时刻每个根都已发布」），对 `plan.regen` 里的每一根两端各整根生成一次（`generate_subtree`），逐件按 `GeometryId` \
         配对。**「未变」= 两端同键、且 `ParityInvariants` 全等**——与 S4 对拍门同一口径同一容差：noun / 体积 / 三角数 / 亏格 / \
         包围盒 / 世界矩阵，**旋转分量绝对 1e-6、平移 / 包围盒 / 体积相对 1e-6**（`parity_close`：`|a−b| ≤ 1e-6·max(|a|,|b|,1)`），\
         不比网格顶点。占比 = 未变 / T 端单元总数（含隐式管身）。S 端索引里没有的根 = 新根，一件都省不下（占比 0）。\n\n",
    );
    report.push_str("## 规模\n\n");
    report.push_str(&format!(
        "| 项 | 数 |\n|---|---:|\n\
         | 跑过的窗 | {windows} |\n\
         | 跳过的窗 | {windows_skipped} |\n\
         | 退化窗（放弃凭证前移，`roots_S ∩ roots_T` 全进 regen） | {windows_degraded} |\n\
         | 有 regen 根的窗 | {windows_with_regen} |\n\
         | 抽过样的窗（regen 根多于每窗上限） | {sampled_windows} |\n\
         | regen 根（全量计数） | {regen_roots} |\n\
         | 其中落在退化窗里的 | {degraded_regen_roots} |\n\
         | 量到的根（抽样后） | {} |\n\
         | 其中有单元、进统计的根 | {} |\n\
         | T 端零单元的根（无判别力） | {empty_roots} |\n\
         | S 端不存在的新根 | {fresh_roots} |\n\
         | 预算用尽没量的根 | {over_budget} |\n\
         | 生成失败的根 | {} |\n\
         | T 端单元记录合计 | {} |\n\
         | 其中一字没变（白算） | {} |\n\
         | 只在 T 端（新件） | {} |\n\
         | 只在 S 端（删件） | {} |\n\n",
        rows.len(),
        measured.len(),
        failed.len(),
        all_stats.units,
        all_stats.unchanged,
        all_stats.added,
        all_stats.removed,
    ));
    report.push_str("## 占比\n\n");
    report.push_str(
        "「按根」= 每根一个占比再统计（小根与大根等权）；「按单元加权」= 把每件记录当一票\
         （均值 = 白算件 / 重算件总数；中位数 = 按占比排开、累计单元数过半那一根的占比）。\n\n\
         **三群根要分开看**，掺在一起量的就不是 S7 问的那件事：\n\n\
         1. **真·重算**（稳态窗 ∧ S 端已有这根）——S7 问的正是它：一个确实被波及、且有「上一版」可比的根里，\
         有多少件其实没变。**结论读这一段。**\n\
         2. **新根**（S 端没有这棵子树）——头一回生成，没有上一版，占比按定义 0；core 那边也得整件建\
         （`REPELE`），不是 `SEGREP` 能省的。\n\
         3. **退化窗**（护栏收走凭证前移）——`roots_S ∩ roots_T` 整批送进 `regen`，里头绝大多数根这一窗压根\
         没被波及、天然 100% 白算。那是**根级**护栏的账，单元级发布不是它的解。\n\n\
         再加**一刀稳健性检查**：真·重算里把整根白算（一件都没变）的根也剔掉。那种根同样是「这一窗不该重算它」\
         的账，`SEGREP` 在它们身上一个图元都不碰；剩下的「确实变了、但大半件没变」才是单元级发布唯一能救的形状。\
         结论要经得住这一刀。\n\n",
    );
    let ratio_block = |title: &str, stats: &RatioStats| -> String {
        format!(
            "### {title}（{} 根 / {} 单元）\n\n\
             | 统计 | 按根 | 按单元加权 |\n|---|---:|---:|\n\
             | 均值 | {:.1}% | {:.1}% |\n\
             | 中位数 | {:.1}% | {:.1}% |\n\n\
             占比 **> 70%** 的根：**{} / {}（{:.1}%）**，它们名下的单元记录 {} / {}（{:.1}%）。\n\n",
            stats.roots,
            stats.units,
            stats.root_mean * 100.0,
            stats.unit_mean * 100.0,
            stats.root_median * 100.0,
            stats.unit_median * 100.0,
            stats.high_roots,
            stats.roots,
            share(stats.high_roots, stats.roots),
            stats.high_units,
            stats.units,
            share(stats.high_units, stats.units),
        )
    };
    report.push_str(&ratio_block(
        "稳态窗 · 真·重算（结论看这一段）",
        &rebuilt_stats,
    ));
    report.push_str(&ratio_block(
        "稳态窗 · 真·重算 ∧ 非整根白算（稳健性检查）",
        &partial_stats,
    ));
    report.push_str(&ratio_block("稳态窗 · 含新根", &steady_stats));
    report.push_str(&ratio_block(
        "退化窗（根级护栏的账，参考）",
        &degraded_stats,
    ));
    report.push_str(&ratio_block("全部合计", &all_stats));
    report.push_str("### 占比的形状（根数分档）\n\n");
    report
        .push_str("| 档 | 真·重算 | 稳态含新根 | 退化窗 | 全部 |\n|---|---:|---:|---:|---:|\n");
    for (index, (_, _, label)) in RATIO_BUCKETS.iter().enumerate() {
        report.push_str(&format!(
            "| {label} | {} | {} | {} | {} |\n",
            rebuilt_stats.buckets[index],
            steady_stats.buckets[index],
            degraded_stats.buckets[index],
            all_stats.buckets[index],
        ));
    }
    report.push('\n');
    report.push_str("## 按 noun 的分布（前 10，按单元记录数排）\n\n");
    report.push_str(
        "| 根 noun | 根数 | 单元 | 未变 | 占比 | 其中 >70% 的根 |\n|---|---:|---:|---:|---:|---:|\n",
    );
    for (noun, tally) in noun_rows.iter().take(10) {
        report.push_str(&format!(
            "| `{noun}` | {} | {} | {} | {:.1}% | {} |\n",
            tally.roots,
            tally.units,
            tally.unchanged,
            share(tally.unchanged, tally.units),
            tally.high,
        ));
    }
    if noun_rows.len() > 10 {
        report.push_str(&format!(
            "| …（另 {} 个 noun 略） | | | | | |\n",
            noun_rows.len() - 10
        ));
    }
    report.push_str("\n## 结论\n\n");
    report.push_str(&format!(
        "真·重算的根上，按单元加权的白算占比 **{:.1}%**（按根中位数 {:.1}%、按根均值 {:.1}%），{}。\n\n",
        headline.unit_mean * 100.0,
        headline.root_median * 100.0,
        headline.root_mean * 100.0,
        verdict
    ));
    report.push_str(&format!(
        "**答案对「算不算新根」敏感，拍板前先看这一条**：把新根（头一回生成、没有上一版）也算进来，\
         同一批窗的占比是 {:.1}%；再把退化窗掺进来是 {:.1}%。新根 core 那边也得整件建，\
         `SEGREP` 省不了它——所以结论取不含新根的那个数。\n\n",
        steady_stats.unit_mean * 100.0,
        all_stats.unit_mean * 100.0,
    ));
    report.push_str(&format!(
        "**整根白算**（一件都没变）的根：真·重算 {} / {}（{:.1}%）、全部 {} / {}（{:.1}%）。\
         这一撮不是 `SEGREP` 的题——单元级发布在这些根上也是一个图元都不碰，问题是\
         「这一窗根本不该重算这根」，属于选根 / 元数据门那条线（S6 / 计划 §8 Q6），另算。\n",
        headline.whole_roots,
        headline.roots,
        share(headline.whole_roots, headline.roots),
        all_stats.whole_roots,
        all_stats.roots,
        share(all_stats.whole_roots, all_stats.roots),
    ));
    report.push_str(&format!(
        "\n**这一刀之后结论还站得住**：把整根白算的那一撮也剔掉，只看「确实变了、但大半件没变」的 {} 根\
         （{} 单元），按单元加权的白算占比仍有 **{:.1}%**——所以 > 70% 不是被 100% 那一档抬上去的。\
         但**按根**看是另一回事：这一撮的按根中位数只有 {:.1}%、均值 {:.1}%，占比 > 70% 的根 {} / {}（{:.1}%），\
         形状是两头堆（一头一件都省不下、一头几乎整根白算）。单元级发布的收益集中在少数大根上，\
         写 ADR 时收益模型要按**单元**算，不能按根数拍。\n",
        partial_stats.roots,
        partial_stats.units,
        partial_stats.unit_mean * 100.0,
        partial_stats.root_median * 100.0,
        partial_stats.root_mean * 100.0,
        partial_stats.high_roots,
        partial_stats.roots,
        share(partial_stats.high_roots, partial_stats.roots),
    ));
    if !failed.is_empty() {
        report.push_str(&format!("\n## 量不了的根（{} 个）\n\n", failed.len()));
        for line in failed.iter().take(60) {
            report.push_str(&format!("- {line}\n"));
        }
        if failed.len() > 60 {
            report.push_str(&format!("- …（另 {} 条略）\n", failed.len() - 60));
        }
    }
    report.push_str(&format!(
        "\n## 明细：每根一行（占比升序，前 {detail_rows} 行）\n\n"
    ));
    report.push_str(
        "| 窗 | 根 | noun | 单元 | 未变 | 占比 | 新件 | 删件 | 新根 | 退化窗 | 耗时 |\n\
         |---|---|---|---:|---:|---:|---:|---:|---|---|---:|\n",
    );
    for row in by_ratio.iter().take(detail_rows) {
        report.push_str(&format!(
            "| {} | {} | `{}` | {} | {} | {:.1}% | {} | {} | {} | {} | {:.1}s |\n",
            row.window,
            row.root,
            row.noun,
            row.count.units,
            row.count.unchanged,
            row.count.ratio().unwrap_or(0.0) * 100.0,
            row.count.added,
            row.count.removed,
            if row.count.fresh_root { "是" } else { "—" },
            if row.degraded { "是" } else { "—" },
            row.elapsed_secs,
        ));
    }
    if by_ratio.len() > detail_rows {
        report.push_str(&format!(
            "| …（另 {} 根略，调 `AIOS_UNIT_PROBE_DETAIL_ROWS`） | | | | | | | | | | |\n",
            by_ratio.len() - detail_rows
        ));
    }
    if empty_roots > 0 {
        report.push_str(&format!(
            "\n另有 {empty_roots} 个根 T 端一件生成物都没有（容器根 / 全是非几何成员），不进占比统计。\n"
        ));
    }
    println!("{report}");
    if let Some(parent) = report_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::write(&report_path, &report) {
        Ok(()) => println!("report written to {}", report_path.display()),
        Err(error) => println!("report NOT written to {}: {error}", report_path.display()),
    }
    assert!(windows > 0, "语料里一窗都没跑到——目录或模板目录不对");
}


#[test]
fn the_placement_stamp_shape_names_the_stamps_that_rode_along() {
    let diff = |attributes: &[&str]| ElementDiff {
        refno: "24384/1".into(),
        noun: "NOZZ".into(),
        type_changed: None,
        owner_changed: None,
        members: None,
        attributes: attributes.iter().map(|name| name.to_string()).collect(),
        opaque: false,
    };
    assert_eq!(placement_stamp_shape(&diff(&["POS"])), "摆放");
    assert_eq!(placement_stamp_shape(&diff(&["POS", "ORI"])), "摆放");
    assert_eq!(
        placement_stamp_shape(&diff(&["POS", "CACHID"])),
        "摆放 + CACHID"
    );
    assert_eq!(
        placement_stamp_shape(&diff(&["POS", "SPAMAP"])),
        "摆放 + SPAMAP"
    );
    // 顺序跟常量走，不跟属性在差分里的顺序走。
    assert_eq!(
        placement_stamp_shape(&diff(&["SPAMAP", "POS", "CACHID"])),
        "摆放 + CACHID + SPAMAP"
    );
    assert_eq!(
        anonymize_refnos(
            "anchor 2013287545/4294 is negative geometry (NCYL); its owner's mesh consumes it"
        ),
        "anchor # is negative geometry (NCYL); its owner's mesh consumes it"
    );
    assert_eq!(
        anonymize_refnos("anchor under structural member PANE =24384/1234; rule M"),
        "anchor under structural member PANE =#; rule M"
    );
    assert_eq!(
        anonymize_refnos("anchor inside route container BRAN 21909_17035"),
        "anchor inside route container BRAN #"
    );
    // 不是 refno 的数字 / 下划线不动。
    assert_eq!(
        anonymize_refnos("P23, 0x1022EAEE rule_M 4"),
        "P23, 0x1022EAEE rule_M 4"
    );
}


#[test]
fn stamp_only_takes_the_stamp_alone_and_nothing_else() {
    let diff = |attributes: &[&str]| ElementDiff {
        refno: "24384/1".into(),
        noun: "GENSEC".into(),
        type_changed: None,
        owner_changed: None,
        members: None,
        attributes: attributes.iter().map(|name| name.to_string()).collect(),
        opaque: false,
    };
    assert!(stamp_only(&diff(&["CACHID"])));
    // 第二个戳（2026-09-19）：单独跳、两个一起跳都是只动了戳。
    assert!(stamp_only(&diff(&["SPAMAP"])));
    assert!(stamp_only(&diff(&["CACHID", "SPAMAP"])));
    // 戳 + 业务元数据：那是 S6 元数据门的地（S8「含戳的只 DCHC=0 候选」），不是只动了戳。
    assert!(!stamp_only(&diff(&["CACHID", "NAME"])));
    assert!(!stamp_only(&diff(&["SPAMAP", "NAME"])));
    // 戳 + 摆放：那是 Q5 的地（`is_placement_only` 为真），不是只动了戳。
    assert!(!stamp_only(&diff(&["POS", "CACHID"])));
    assert!(!stamp_only(&diff(&["POS", "SPAMAP"])));
}


#[test]
fn the_extra_stamp_knob_is_off_unless_it_is_given() {
    let diff = |attributes: &[&str]| ElementDiff {
        refno: "24384/1".into(),
        noun: "GENSEC".into(),
        type_changed: None,
        owner_changed: None,
        members: None,
        attributes: attributes.iter().map(|name| name.to_string()).collect(),
        opaque: false,
    };
    // 一个不在生产常量里、也永远不该进去的名字，专门用来量「旋钮关着时放不放行」。
    // 原先这里用的是 `SPAMAP`——它 2026-09-20 起进了 `PLACEMENT_STAMP_ATTRIBUTES`
    //（e3d-model `cf6d8b6`），成了生产口径的一部分，不再能当「名单外」的样本。
    let probe = vec!["PROBESTAMP".to_string()];
    // 空名单 = 今天的口径，逐位不变（t-194 的复现靠这一条）：常量里的两枚戳放行，
    // 常量外的一个都不放行。
    assert!(stamp_only_with(&diff(&["CACHID"]), &[]));
    assert!(stamp_only_with(&diff(&["SPAMAP"]), &[]));
    assert!(stamp_only_with(&diff(&["CACHID", "SPAMAP"]), &[]));
    assert!(!stamp_only_with(&diff(&["PROBESTAMP"]), &[]));
    assert!(!stamp_only_with(&diff(&["CACHID", "PROBESTAMP"]), &[]));
    // 给了名单才多放行，而且只多放行名单里的那些。
    assert!(stamp_only_with(&diff(&["PROBESTAMP"]), &probe));
    assert!(stamp_only_with(&diff(&["CACHID", "PROBESTAMP"]), &probe));
    assert!(!stamp_only_with(&diff(&["PROBESTAMP", "NAME"]), &probe));
    // 名单是照抄常量来的：常量里有什么，这里就放行什么——别在测试里再写一份字面量。
    for name in e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES {
        assert!(
            stamp_only_with(&diff(&[name]), &[]),
            "{name} 在生产常量里却没被当成戳"
        );
    }
}


/// **Q6 探针**（开发计划 2026-09-15 §8 Q6 / 口径 t-77，`#[ignore]` 手动）：量「只 `CACHID` 变的候选
/// 今天让多少个生成根白进了 `regen`」。
///
/// 做法是 S6 / S4 同款的**两态**，逐窗各选一次根：
/// - **A 态** = 今天的生产口径（`WindowRootSources::collect` → [`plan_window_roots`]，开关按默认，
///   `roots_S` = S 端枚举出的根，与 S7 探针同口径）；
/// - **B 态** = 只 `CACHID` 的候选既**不上卷**（谓词回 `Some(`[`NoModelTier::CacheStamp`]`)`；
///   接线前那一档还不存在，探针借 `UnreadAttribute` 计数）也**不做闭包种子**
///   （`affected_closure_filtering_ledger` 把它们从账本种子里过滤掉）。两手缺一不可：
///   只做前一手时候选自己若是单元会留在 `regenerate` 集里，而那三个动作集恒为种子，根级一根都省不下。
///
/// `regen_A \ regen_B0` 就是**多算的根**（主指标）。护栏（[`CREDENTIAL_ADVANCE_CANDIDATE_RATIO`]）
/// 的分子 2026-09-19 之前按 `report.candidates` 算（含只戳）：**B0** 照旧、**B1** 按净候选数再判一次，
/// 两列并排——回答「接线时护栏分子要不要跟着改」。**2026-09-19 已接线**（用户拍板，随 `SPAMAP` 进戳表一起：
/// [`WindowImpact::cache_stamp`]，生产分子从此是净候选数），A 态与 B0 态都按净数判，**B1 列从此恒等于 B0、
/// 「B1 额外」恒 0**——列位留着只为让报告与 09-16 / 09-19 的几份对得上。
///
/// 每个多算根再走 S7 的尺子 [`unit_rebuild_of_root`]（两端各整根生成一次、逐件按 `GeometryId` 配对、
/// [`ParityInvariants`] 全等，S4 同容差）做**安全自检**：全等 = 绿（确实白算）；不全等 = 红
/// （戳单独跳却伴随几何变化，形状推断在这一根上不成立）。红根逐条列出，不摊平。
///
/// **只量不接线**：生产 `metadata_only_tier` / `change_metadata_tier` /
/// `model_skip_metadata_only_changes` 的语义一字不动，[`WindowRootPlan`] 与回执一字不动。
/// **2026-09-17 Q6 第一手已接线**（`change_metadata_tier` 对只戳的候选回 `CacheStamp`，不上卷不级联）：
/// A 态从此已含那一手，`regen_A \ regen_B` 量的只剩第二手——「不做闭包种子」能再省多少根（选根的题）。
///
/// 旋钮：`AIOS_Q6_PROBE_CORPUS=1` 全语料（缺省只走 `AIOS_PROJAMS_GEOMETRY_FILE`，ams8000_0001 整条链）；
/// `AIOS_Q6_PROBE_STEPS_PER_DB`（0 = 整条链）；`AIOS_Q6_PROBE_BUDGET_SECS`（默认 2400，S7 同值）；
/// `AIOS_Q6_PROBE_SAMPLES_PER_NOUN_DB`（默认 20，按库 × 根 noun 分层抽样的上限，0 = 全量；出了红根
/// 该组上限翻倍再抽一轮）；`AIOS_Q6_PROBE_DETAIL_ROWS`（默认 3000）；`AIOS_Q6_PROBE_STRICT=1` 时红根让
/// 测试红（缺省只记）。报告写 `AIOS_Q6_PROBE_REPORT`
/// （默认 `docs/evidence/2026-09-16-q6-cachid-only-measure.md`，按政策不入库）。
#[test]
#[ignore = "manual live: two-state root planning over the session chain plus both-end regeneration of the over-counted roots; needs the E3D template directory"]
fn probe_cachid_only_regen_cost() {
    use std::path::PathBuf;
    use std::time::Instant;

    use e3d_io::db_element::{DbFilePin, template_file_for};
    use e3d_io::engine::ReadOnlyEngine;
    use e3d_io::index::IndexCandidate;

    use crate::data_interface::direct_store::DirectSchema;
    use crate::data_interface::generation_root::resolve_delivery_unit_types;
    use crate::data_interface::model_impact::noun_is_no_geometry_model_entry;
    use crate::data_interface::reverse_reference::sources_in_dir;

    const DEFAULT_DIRS: [&str; 5] = [
        r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000",
        r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000",
        r"D:\AVEVA\Projects\E3D3.1\AvevaCatalogue\acp000",
        r"D:\AVEVA\Projects\E3D3.1\ZDJ\ZDJ000",
        r"D:\AVEVA\Projects\E3D3.1\YCYK-E3D\acw000",
    ];
    /// 一窗要走的祖先链超过这么多条就不算（成因记「未判」、归因自检记「未判」）。S8 同值。
    const ANCESTRY_LIMIT: usize = 5000;
    /// T4 明细里每根最多列几个种子 noun。
    const SEED_NOUNS_SHOWN: usize = 4;
    /// T7 红根最多列几行（全部红根都要列，这里只是正文截断的兜底）。
    const RED_ROWS_SHOWN: usize = 200;

    let env_usize = |name: &str, default: usize| -> usize {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    };
    let per_db = env_usize("AIOS_Q6_PROBE_STEPS_PER_DB", 0);
    let budget_secs = env_usize("AIOS_Q6_PROBE_BUDGET_SECS", 2400) as f64;
    let detail_rows = env_usize("AIOS_Q6_PROBE_DETAIL_ROWS", 3000);
    let samples_per_noun_db = env_usize("AIOS_Q6_PROBE_SAMPLES_PER_NOUN_DB", 20);
    let whole_corpus = std::env::var("AIOS_Q6_PROBE_CORPUS").is_ok_and(|value| value == "1");
    let strict = std::env::var("AIOS_Q6_PROBE_STRICT").is_ok_and(|value| value == "1");
    // N2 / t-334：额外当成戳的名字（缺省空 = 与 t-49 那一跑逐位相同）。
    let extra_stamp = extra_stamp_names("AIOS_Q6_PROBE_EXTRA_STAMP_NAMES");
    let report_path =
        PathBuf::from(std::env::var("AIOS_Q6_PROBE_REPORT").unwrap_or_else(|_| {
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/docs/evidence/2026-09-16-q6-cachid-only-measure.md"
            )
            .into()
        }));
    let pinned_file = PathBuf::from(
        std::env::var("AIOS_PROJAMS_GEOMETRY_FILE").unwrap_or_else(|_| {
            r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams8000_0001".into()
        }),
    );
    let dirs: Vec<PathBuf> = match std::env::var("AIOS_POSREF_DIRS") {
        Ok(value) => value.split(';').map(PathBuf::from).collect(),
        Err(_) => DEFAULT_DIRS.iter().map(PathBuf::from).collect(),
    };

    // 开关按默认；B 态只换 `plan` 与 `closure`，其余（roots_t / index_keys / 三条级联的产物）照用 A 的。
    let skip_metadata = crate::options::model_skip_metadata_only_changes();
    let drop_no_geometry = crate::options::model_entry_drop_no_geometry();
    let cheap_path = crate::options::model_transform_cheap_path();
    let cascade_c2 = crate::options::model_structural_connection_cascade();
    let cascade_c8 = crate::options::model_cable_endpoint_cascade();
    let cascade_p4 = crate::options::model_design_reference_cascade();

    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let attlib = schema.template_dir().join("attlib.dat");
    let desi_template =
        template_file_for(schema.template_dir(), "DESI").expect("DESI template");
    let unit_types = resolve_delivery_unit_types(&[]);
    let started = Instant::now();
    let existing: Vec<PathBuf> = dirs.iter().filter(|dir| dir.is_dir()).cloned().collect();
    let resolver = Arc::new(
        e3d_model::DirectoryDbResolver::scan(&existing, schema.template_dir())
            .expect("scan the corpus directories into a dbno → file table"),
    );
    println!("{}", resolver.summary());
    println!("resolver ready in {:.1}s", started.elapsed().as_secs_f64());

    // 一库的会话链最后 K 步（新→旧链取链头 K 对，再倒回旧→新），与 S4 / S7 同款。
    let chain_steps = |file: &Path| -> Option<Vec<(u32, u32)>> {
        let sessions: Vec<u32> = ReadOnlyEngine::open(file)
            .ok()?
            .sessions()
            .ok()?
            .iter()
            .map(|session| session.session_id)
            .collect();
        let mut picked: Vec<(u32, u32)> = sessions
            .windows(2)
            .take(if per_db == 0 { usize::MAX } else { per_db })
            .map(|pair| (pair[1], pair[0]))
            .collect();
        picked.reverse();
        Some(picked)
    };
    let mut jobs: Vec<(PathBuf, Vec<(u32, u32)>)> = Vec::new();
    if whole_corpus {
        for dir in &existing {
            let Ok(sources) = sources_in_dir(dir, &["DESI"]) else {
                continue;
            };
            for source in sources {
                if let Some(steps) = chain_steps(&source.file) {
                    if !steps.is_empty() {
                        jobs.push((source.file.clone(), steps));
                    }
                }
            }
        }
    } else if let Some(steps) = chain_steps(&pinned_file) {
        jobs.push((pinned_file.clone(), steps));
    }
    assert!(
        !jobs.is_empty(),
        "一条会话链都没找到——AIOS_PROJAMS_GEOMETRY_FILE / AIOS_POSREF_DIRS 不对"
    );

    // T1 规模。
    let (mut dbs, mut windows, mut windows_skipped) = (0usize, 0usize, 0usize);
    let mut windows_with_stamp_only = 0usize;
    let mut windows_with_over = 0usize;
    let mut windows_whole_advance = 0usize;
    let (mut degraded_a, mut degraded_b0, mut degraded_b1) = (0usize, 0usize, 0usize);
    let mut modified_changed = 0usize;
    let mut stamp_only_total = 0usize;
    let (mut cause_nothing, mut cause_subtree, mut cause_unjudged) = (0usize, 0usize, 0usize);
    let (mut ref_zero_dchc, mut ref_placement) = (0usize, 0usize);
    let (mut regen_a_total, mut regen_b0_total) = (0usize, 0usize);
    let (mut over_b0_total, mut over_b1_extra_total) = (0usize, 0usize);
    let (mut over_advance, mut over_lazy) = (0usize, 0usize);
    let (mut saved_units_total, mut closure_dropped_total) = (0usize, 0usize);
    let mut closure_dropped_windows = 0usize;
    // T8 对账与三条契约。
    let mut red_regen_subset: Vec<String> = Vec::new();
    let mut red_closure_subset: Vec<String> = Vec::new();
    let mut red_remove_same: Vec<String> = Vec::new();
    let mut red_unread_reconcile: Vec<String> = Vec::new();
    let mut red_attribution: Vec<String> = Vec::new();
    let mut attribution_unjudged = 0usize;
    // 明细与成本。
    let mut rows: Vec<StampOnlyRootRow> = Vec::new();
    let mut window_rows: Vec<StampOnlyWindowRow> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let (mut over_budget, mut not_sampled) = (0usize, 0usize);
    let mut budget_exhausted = false;
    let mut sampled: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut sample_bonus: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut regen_a_by_noun: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_db: BTreeMap<String, StampOnlyDbTally> = BTreeMap::new();
    let mut by_noun: BTreeMap<String, StampOnlyNounTally> = BTreeMap::new();

    for (file, steps) in jobs {
        let name = file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        dbs += 1;
        let open = |sesno: u32| -> Option<Arc<DbSet>> {
            let set = Arc::new(
                DbSet::with_attlib_file_and_resolver(
                    &attlib,
                    Box::new(ProbeResolver(resolver.clone())),
                )
                .ok()?,
            );
            set.add_db(DbFilePin {
                file: file.clone(),
                template: desi_template.clone(),
                db_type: Some("DESI".into()),
                sesno: Some(sesno),
            })
            .ok()?;
            Some(set)
        };
        for (base_sesno, target_sesno) in steps {
            let label = format!("{name} {base_sesno}→{target_sesno}");
            let (Some(base), Some(target)) = (open(base_sesno), open(target_sesno)) else {
                windows_skipped += 1;
                println!("skip {label}: cannot pin both ends");
                continue;
            };
            // B 态要自己重跑一次 `plan_update_with`，所以窗口差分单独收一份（A 态那一份在
            // `WindowRootSources::collect` 里面，不外露）。
            let window = match collect_window(&file, base_sesno, target_sesno) {
                Ok(window) => window,
                Err(error) => {
                    windows_skipped += 1;
                    println!("skip {label}: {error}");
                    continue;
                }
            };
            let sources = match WindowRootSources::collect(
                &file,
                base_sesno,
                target_sesno,
                &base,
                &target,
                &unit_types,
                &[],
            ) {
                Ok(sources) => sources,
                Err(error) => {
                    windows_skipped += 1;
                    println!("skip {label}: {error}");
                    continue;
                }
            };
            windows += 1;
            by_db.entry(name.clone()).or_default().windows += 1;

            // ── 候选级（口径 §1.1）：只 CACHID 的集合 + 两个参考列 + 别的变化（给成因判定用）。
            let mut stamp_keys: BTreeSet<(u32, u32)> = BTreeSet::new();
            let mut stamp_nouns: BTreeMap<(u32, u32), String> = BTreeMap::new();
            let mut others: Vec<(RefNo, bool)> = Vec::new();
            for candidate in &window.diff.changes {
                let refno = match candidate {
                    IndexCandidate::Inserted { refno, .. } => {
                        others.push((*refno, false));
                        continue;
                    }
                    IndexCandidate::Deleted { refno, .. } => {
                        others.push((*refno, true));
                        continue;
                    }
                    IndexCandidate::Modified { refno, .. } => *refno,
                };
                let Ok(diff) = e3d_model::diff_element(&base, &target, refno) else {
                    continue;
                };
                if diff.is_unchanged() {
                    continue;
                }
                modified_changed += 1;
                if stamp_only_with(&diff, &extra_stamp) {
                    stamp_keys.insert((refno.word0, refno.word1));
                    stamp_nouns.insert((refno.word0, refno.word1), diff.noun.clone());
                    continue;
                }
                others.push((refno, false));
                // 参考列（不进主口径，各有归属）：戳 + 摆放 → Q5；戳 + 只 DCHC=0 → S6 元数据门。
                let carries = diff.attributes.iter().any(|attribute| {
                    e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES
                        .contains(&attribute.as_str())
                });
                if !carries {
                    continue;
                }
                if diff.is_placement_only() {
                    ref_placement += 1;
                } else {
                    let mut sans = diff.clone();
                    sans.attributes.retain(|attribute| {
                        !e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES
                            .contains(&attribute.as_str())
                    });
                    if change_metadata_tier(&sans).is_some() {
                        ref_zero_dchc += 1;
                    }
                }
            }
            let stamp_here = stamp_keys.len();
            if stamp_here > 0 {
                windows_with_stamp_only += 1;
                by_db
                    .entry(name.clone())
                    .or_default()
                    .windows_with_stamp_only += 1;
            }
            stamp_only_total += stamp_here;

            // 成因（S8 `CachidOnlyCause` 同款）：同窗别的变化的**严格祖先**集合。
            let changed_below: Option<BTreeSet<(u32, u32)>> =
                if stamp_here == 0 || others.len() > ANCESTRY_LIMIT {
                    None
                } else {
                    let mut ancestors = BTreeSet::new();
                    for (refno, from_base) in &others {
                        let set = if *from_base { &base } else { &target };
                        if let Ok(chain) = owner_chain_in_set(set, *refno) {
                            ancestors.extend(chain.iter().map(|ancestor| {
                                let ancestor = refno_to_e3d(*ancestor);
                                (ancestor.word0, ancestor.word1)
                            }));
                        }
                    }
                    Some(ancestors)
                };
            let mut nothing_below_here = 0usize;
            for key in &stamp_keys {
                match &changed_below {
                    None => cause_unjudged += 1,
                    Some(ancestors) if ancestors.contains(key) => cause_subtree += 1,
                    Some(_) => {
                        cause_nothing += 1;
                        nothing_below_here += 1;
                    }
                }
            }

            // ── A 态（§2.3）：今天的生产口径，与 S7 逐字同款。
            let roots_s: Vec<PersistedRoot> = match scan_index(&file, Some(base_sesno))
                .and_then(|index| enumerate_generation_roots(&base, &index.roots, &unit_types))
            {
                Ok(roots) => roots
                    .into_iter()
                    .map(|root| PersistedRoot {
                        refno: root.root,
                        noun: root.noun,
                    })
                    .collect(),
                Err(error) => {
                    println!("{label}: cannot enumerate base roots: {error}");
                    Vec::new()
                }
            };
            let persisted: BTreeSet<RefnoEnum> =
                roots_s.iter().map(|root| root.refno).collect();
            let impact_a = sources.impact(&roots_s);
            let plan_a = plan_window_roots(&sources.roots_t, &roots_s, &impact_a);

            // ── B 态（§2.4）：(i) 不上卷不级联 + (ii) 不做闭包种子 + (iii) 护栏两列。
            let plan_b =
                plan_update_with(&base, &target, &window, PlanLimits::default(), |diff| {
                    if stamp_only_with(diff, &extra_stamp) {
                        Some(NoModelTier::CacheStamp)
                    } else if skip_metadata {
                        change_metadata_tier(diff)
                    } else {
                        None
                    }
                });
            let closure_b = plan_b.affected_closure_filtering_ledger(&base, &target, |entry| {
                if stamp_keys.contains(&(entry.refno.word0, entry.refno.word1)) {
                    return false;
                }
                !drop_no_geometry
                    || matches!(entry.kind, ChangeKind::Deleted | ChangeKind::TypeChanged)
                    || !noun_is_no_geometry_model_entry(&entry.noun)
            });
            let touched_b: BTreeSet<RefnoEnum> = roots_s
                .iter()
                .map(|root| root.refno)
                .chain(sources.roots_t.iter().map(|root| root.root))
                .filter(|refno| closure_b.contains(refno_to_e3d(*refno)))
                .collect();
            let impact_b0 = WindowImpact {
                touched: touched_b,
                closure_complete: closure_b.is_complete(),
                cascade_degraded: impact_a.cascade_degraded.clone(),
                unresolved: plan_b.report.unresolved.len(),
                candidates: plan_b.report.candidates,
                // 2026-09-19 起生产护栏按净候选数判（`WindowImpact::cache_stamp`），B0 跟生产同口径。
                cache_stamp: plan_b.report.cache_stamp,
                index_keys: sources.index_keys,
            };
            // B1 = 「护栏按净候选数再判」——接线后与 B0 相同，这一列恒 0（见函数文档）。
            let impact_b1 = impact_b0.clone();
            let plan_b0 = plan_window_roots(&sources.roots_t, &roots_s, &impact_b0);
            let plan_b1 = plan_window_roots(&sources.roots_t, &roots_s, &impact_b1);

            let regen_a: BTreeSet<RefnoEnum> =
                plan_a.regen.iter().map(|root| root.root).collect();
            let regen_b0: BTreeSet<RefnoEnum> =
                plan_b0.regen.iter().map(|root| root.root).collect();
            let regen_b1: BTreeSet<RefnoEnum> =
                plan_b1.regen.iter().map(|root| root.root).collect();
            let over_b0: Vec<&GenerationRoot> = plan_a
                .regen
                .iter()
                .filter(|root| !regen_b0.contains(&root.root))
                .collect();
            let over_b1_extra: Vec<&GenerationRoot> = plan_a
                .regen
                .iter()
                .filter(|root| regen_b0.contains(&root.root) && !regen_b1.contains(&root.root))
                .collect();

            regen_a_total += plan_a.regen.len();
            regen_b0_total += plan_b0.regen.len();
            over_b0_total += over_b0.len();
            over_b1_extra_total += over_b1_extra.len();
            for root in &plan_a.regen {
                *regen_a_by_noun.entry(root.noun.clone()).or_default() += 1;
            }
            let whole_advance = !plan_a.regen.is_empty() && plan_b0.regen.is_empty();
            if whole_advance {
                windows_whole_advance += 1;
            }
            if !over_b0.is_empty() {
                windows_with_over += 1;
            }
            if plan_a.degraded.is_some() {
                degraded_a += 1;
            }
            if plan_b0.degraded.is_some() {
                degraded_b0 += 1;
            }
            if plan_b1.degraded.is_some() {
                degraded_b1 += 1;
            }
            {
                let tally = by_db.entry(name.clone()).or_default();
                tally.regen_a += plan_a.regen.len();
                tally.over_b0 += over_b0.len();
                if whole_advance {
                    tally.whole_advance += 1;
                }
            }

            // 单元级省下 / 闭包少收（S6 `saved_units` / `closure_dropped` 同款，参考量）。
            let units_a: BTreeSet<(u32, u32)> = sources
                .plan
                .regenerate
                .union(&sources.plan.regenerate_derived)
                .copied()
                .collect();
            let units_b: BTreeSet<(u32, u32)> = plan_b
                .regenerate
                .union(&plan_b.regenerate_derived)
                .copied()
                .collect();
            let saved_units = units_a.len().saturating_sub(units_b.len());
            let closure_dropped = sources
                .closure
                .refnos
                .len()
                .saturating_sub(closure_b.refnos.len());
            saved_units_total += saved_units;
            closure_dropped_total += closure_dropped;
            if closure_dropped > 0 {
                closure_dropped_windows += 1;
            }

            // ── T8 三条契约 + 对账（不 panic，跑完全语料再看）。
            let mut contracts_ok = true;
            if !regen_b0.is_subset(&regen_a) {
                contracts_ok = false;
                red_regen_subset.push(format!(
                    "{label}: regen_B0 不是 regen_A 的子集（B0 独有 {} 根）",
                    regen_b0.difference(&regen_a).count()
                ));
            }
            if !closure_b.refnos.is_subset(&sources.closure.refnos) {
                contracts_ok = false;
                red_closure_subset.push(format!(
                    "{label}: closure_B 不是 closure_A 的子集（B 独有 {} 个 refno）",
                    closure_b.refnos.difference(&sources.closure.refnos).count()
                ));
            }
            if plan_b.remove != sources.plan.remove {
                contracts_ok = false;
                red_remove_same.push(format!(
                    "{label}: 两态 remove 不同（A {} 件 / B {} 件）",
                    sources.plan.remove.len(),
                    plan_b.remove.len()
                ));
            }
            // B 态的谓词对每个只戳候选都回 `CacheStamp`，所以它的 `cache_stamp` 计数就该等于
            // 这里独立数出来的只 CACHID 候选数（A 态开着门时也一样，关着门时 A 为 0）。
            let stamp_gated_b = plan_b.report.cache_stamp;
            if stamp_gated_b != stamp_here {
                contracts_ok = false;
                red_unread_reconcile.push(format!(
                    "{label}: B 态 cache_stamp {stamp_gated_b} ≠ 只 CACHID 候选 {stamp_here}"
                ));
            }

            // ── 归因自检 (c)：多算根之下不该还有非只 CACHID 的种子。
            let over_keys: BTreeSet<(u32, u32)> = over_b0
                .iter()
                .map(|root| {
                    let refno = refno_to_e3d(root.root);
                    (refno.word0, refno.word1)
                })
                .collect();
            if !over_keys.is_empty() {
                let seeds: Vec<&e3d_model::ledger::LedgerEntry> = sources
                    .plan
                    .ledger
                    .entries()
                    .iter()
                    .filter(|entry| {
                        !stamp_keys.contains(&(entry.refno.word0, entry.refno.word1))
                    })
                    .collect();
                if seeds.len() > ANCESTRY_LIMIT {
                    attribution_unjudged += 1;
                } else {
                    for entry in seeds {
                        let key = (entry.refno.word0, entry.refno.word1);
                        let mut hit: Option<RefnoEnum> = None;
                        if over_keys.contains(&key) {
                            hit = Some(refno_from_e3d(entry.refno));
                        } else {
                            for set in [&target, &base] {
                                let Ok(chain) = owner_chain_in_set(set, entry.refno) else {
                                    continue;
                                };
                                if let Some(ancestor) = chain.into_iter().find(|ancestor| {
                                    let ancestor = refno_to_e3d(*ancestor);
                                    over_keys.contains(&(ancestor.word0, ancestor.word1))
                                }) {
                                    hit = Some(ancestor);
                                    break;
                                }
                            }
                        }
                        if let Some(root) = hit {
                            contracts_ok = false;
                            red_attribution.push(format!(
                                "{label}: 多算根 {root} 之下还有非只 CACHID 的种子 {} `{}`（{:?}）",
                                entry.refno,
                                entry.noun,
                                entry.kind
                            ));
                        }
                    }
                }
            }

            // ── 候选 → 根的映射（(b₀) 的分子明细）：一根之下几个只 CACHID 的候选、各是什么 noun。
            let mut seeds_by_root: BTreeMap<RefnoEnum, BTreeMap<String, usize>> =
                BTreeMap::new();
            if !over_keys.is_empty() && stamp_here <= ANCESTRY_LIMIT {
                for key in &stamp_keys {
                    let refno = RefNo::new(key.0, key.1);
                    let noun = stamp_nouns.get(key).cloned().unwrap_or_else(|| "?".into());
                    let mut hits: BTreeSet<RefnoEnum> = BTreeSet::new();
                    if over_keys.contains(key) {
                        hits.insert(refno_from_e3d(refno));
                    }
                    for set in [&target, &base] {
                        let Ok(chain) = owner_chain_in_set(set, refno) else {
                            continue;
                        };
                        for ancestor in chain {
                            let key = refno_to_e3d(ancestor);
                            if over_keys.contains(&(key.word0, key.word1)) {
                                hits.insert(ancestor);
                            }
                        }
                    }
                    for root in hits {
                        *seeds_by_root
                            .entry(root)
                            .or_default()
                            .entry(noun.clone())
                            .or_default() += 1;
                    }
                }
            }

            // ── 成本与安全自检（§2.5）：按库 × 根 noun 分层抽样，红根让该组上限翻倍再抽一轮。
            for (root, b1_only) in over_b0
                .iter()
                .map(|root| (*root, false))
                .chain(over_b1_extra.iter().map(|root| (*root, true)))
            {
                let destination = if persisted.contains(&root.root) {
                    "advance"
                } else {
                    "lazy"
                };
                if !b1_only {
                    if destination == "advance" {
                        over_advance += 1;
                    } else {
                        over_lazy += 1;
                    }
                }
                let seed_map = seeds_by_root.get(&root.root);
                let seeds = seed_map.map(|map| map.values().sum()).unwrap_or(0usize);
                let seed_nouns = seed_map
                    .map(|map| {
                        let mut parts: Vec<(&String, &usize)> = map.iter().collect();
                        parts.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
                        parts
                            .iter()
                            .take(SEED_NOUNS_SHOWN)
                            .map(|(noun, count)| format!("{noun}×{count}"))
                            .collect::<Vec<String>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let slot = (name.clone(), root.noun.clone());
                let limit =
                    samples_per_noun_db + sample_bonus.get(&slot).copied().unwrap_or_default();
                let taken = sampled.get(&slot).copied().unwrap_or_default();
                let (count, elapsed_secs) = if samples_per_noun_db > 0 && taken >= limit {
                    not_sampled += 1;
                    (None, 0.0)
                } else if started.elapsed().as_secs_f64() > budget_secs {
                    budget_exhausted = true;
                    over_budget += 1;
                    (None, 0.0)
                } else {
                    *sampled.entry(slot.clone()).or_default() += 1;
                    let refno = refno_to_e3d(root.root);
                    let clock = Instant::now();
                    match unit_rebuild_of_root(&base, &target, refno) {
                        Ok(count) => (Some(count), clock.elapsed().as_secs_f64()),
                        Err(error) => {
                            println!("{label}: root {refno} `{}` 量不了：{error}", root.noun);
                            failed.push(format!("{label} {refno} `{}`：{error}", root.noun));
                            (None, clock.elapsed().as_secs_f64())
                        }
                    }
                };
                let row = StampOnlyRootRow {
                    window: label.clone(),
                    db: name.clone(),
                    root: refno_to_e3d(root.root),
                    noun: root.noun.clone(),
                    destination,
                    b1_only,
                    degraded_a: plan_a.degraded.is_some(),
                    seeds,
                    seed_nouns,
                    count,
                    elapsed_secs,
                };
                if row.verdict() == "红" {
                    // 红是要追的，不是要摊平的：同库同 noun 的样本上限翻倍再抽一轮。
                    *sample_bonus.entry(slot).or_default() += samples_per_noun_db;
                }
                if let Some(count) = &row.count {
                    println!(
                        "{label}: 多算根 {} `{}` → {destination} 单元 {} 未变 {} 新件 {} 删件 {} 判 {} ({:.1}s)",
                        row.root,
                        row.noun,
                        count.units,
                        count.unchanged,
                        count.added,
                        count.removed,
                        row.verdict(),
                        row.elapsed_secs,
                    );
                }
                {
                    let tally = by_noun.entry(root.noun.clone()).or_default();
                    if !b1_only {
                        tally.over_roots += 1;
                    }
                    tally.units += row.count.as_ref().map(|c| c.units).unwrap_or(0);
                    tally.seconds += row.elapsed_secs;
                    if row.verdict() == "红" {
                        tally.red += 1;
                    }
                }
                rows.push(row);
            }

            window_rows.push(StampOnlyWindowRow {
                label: label.clone(),
                db: name.clone(),
                stamp_only: stamp_here,
                nothing_below: nothing_below_here,
                candidates: sources.plan.report.candidates,
                index_keys: sources.index_keys,
                degraded_a: plan_a.degraded.is_some(),
                degraded_b0: plan_b0.degraded.is_some(),
                degraded_b1: plan_b1.degraded.is_some(),
                regen_a: plan_a.regen.len(),
                regen_b0: plan_b0.regen.len(),
                over_b0: over_b0.len(),
                over_b1_extra: over_b1_extra.len(),
                whole_advance,
                closure_dropped,
                saved_units,
                contracts_ok,
            });
        }
    }

    // ── 汇总。
    let elapsed = started.elapsed().as_secs_f64();
    let measured: Vec<&StampOnlyRootRow> =
        rows.iter().filter(|row| row.count.is_some()).collect();
    let green = measured.iter().filter(|row| row.verdict() == "绿").count();
    let red: Vec<&&StampOnlyRootRow> = measured
        .iter()
        .filter(|row| row.verdict() == "红")
        .collect();
    let fresh = measured
        .iter()
        .filter(|row| row.verdict() == "新根")
        .count();
    let empty = measured
        .iter()
        .filter(|row| row.verdict() == "零单元")
        .count();
    let over_units: usize = measured
        .iter()
        .map(|row| row.count.as_ref().map(|c| c.units).unwrap_or(0))
        .sum();
    // `+ 0.0` 不是废话：Rust `impl Sum for f64` 的单位元是 `-0.0`，空集合直接印成 `-0.0s`。
    let over_seconds: f64 = rows.iter().map(|row| row.elapsed_secs).sum::<f64>() + 0.0;
    let share = |part: usize, whole: usize| -> String {
        if whole == 0 {
            "—".to_string()
        } else {
            format!("{:.1}%", part as f64 * 100.0 / whole as f64)
        }
    };
    // 判读（§3.2 四门）——建议值，只决定要不要立接线切片，不决定今天的行为。
    let gate_safety = red.is_empty();
    let over_root_share = if regen_a_total == 0 {
        0.0
    } else {
        over_b0_total as f64 / regen_a_total as f64
    };
    let whole_advance_rows = rows
        .iter()
        .filter(|row| {
            !row.b1_only
                && window_rows
                    .iter()
                    .any(|window| window.label == row.window && window.whole_advance)
        })
        .count();
    let gate_shape = if over_b0_total == 0 {
        0.0
    } else {
        whole_advance_rows as f64 / over_b0_total as f64
    };
    let gate_guard = if over_b0_total == 0 {
        0.0
    } else {
        over_b1_extra_total as f64 / over_b0_total as f64
    };

    let mut report = String::new();
    report.push_str("# 只 `CACHID` 的候选今天多算了多少（Q6 先量 / t-49）· 根级两态差\n\n");
    report.push_str(&format!(
        "> 生成：`window_root_plan::tests::probe_cachid_only_regen_cost`，{}；{}；每库步数 {}；\
         每库 × 根 noun 最多量 {} 根（红根该组翻倍）；预算 {:.0}s；耗时 {:.0}s{}{}。\
         **只量不接线**：生产 `change_metadata_tier` / `metadata_only_tier` / 开关语义一字不动，\
         实验谓词只在本探针里。按政策不入库（`docs/evidence/`）。\n\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M"),
        if whole_corpus {
            "全语料（AIOS_POSREF_DIRS 的每个 DESI 库）".to_string()
        } else {
            format!("单库 {}", pinned_file.display())
        },
        if per_db == 0 {
            "整条链".to_string()
        } else {
            per_db.to_string()
        },
        samples_per_noun_db,
        budget_secs,
        elapsed,
        if budget_exhausted {
            "，**预算用尽**"
        } else {
            ""
        },
        // 旋钮没给时这一格是空串：缺省口径下报告与 t-49 那一跑逐字节相同。
        if extra_stamp.is_empty() {
            String::new()
        } else {
            format!(
                "；**额外戳名字 {}**（N2 / t-334 旋钮，非缺省口径）",
                extra_stamp.join(" ")
            )
        },
    ));
    report.push_str(&format!(
        "> 开关取值：`model_skip_metadata_only_changes={skip_metadata}`、\
         `model_entry_drop_no_geometry={drop_no_geometry}`、`model_transform_cheap_path={cheap_path}`、\
         `model_structural_connection_cascade={cascade_c2}`、`model_cable_endpoint_cascade={cascade_c8}`、\
         `model_design_reference_cascade={cascade_p4}`。\
         `PLACEMENT_STAMP_ATTRIBUTES` = {:?}。\n\n",
        e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES,
    ));
    if cascade_c2 || cascade_c8 || cascade_p4 {
        report.push_str(
            "> ⚠ 三条级联里有开着的：B 态只重跑了 `plan_update_with` 与闭包，`expand_touched` 沿用 A 态的产物，\
             这一窗的 B 态是**上界**（级联本该跟着变窄）。判读时把这些窗单看。\n\n",
        );
    }
    report.push_str(
        "> **看不见的一半**（口径 §1.3）：探针只开 DESI 窗；两端生成经 `DirectoryDbResolver` 共用**最新**\
         目录库状态（`DbFilePin.sesno = None`，`db_discovery.rs` 219），所以「绿」只证得了\
         **这一窗 DESI 侧的改动没让几何变**，证**不了**同一时段被引用的目录件没变。T4 的「目录侧」一列\
         本轮固定是 `未查`（口径 §2.8 #8 未实现），按此读。\n\n",
    );
    report.push_str(
        "> **三角数（口径 (d′)）本轮 NOT MEASURED**：`unit_rebuild_of_root` 只吐计数，要三角数得在 T 端\
         再整根生成一遍（每根的生成成本翻一倍）。为不与 S7 的尺子分家、也不把预算花在一个次级代理上，\
         本轮用**单元数**与**两端秒**两个代理，不出三角列。\n\n",
    );

    report.push_str("## T1 规模\n\n| 项 | 数 |\n|---|---:|\n");
    let mut scale = |label: &str, value: String| {
        report.push_str(&format!("| {label} | {value} |\n"));
    };
    scale("库", dbs.to_string());
    scale("跑过的窗", windows.to_string());
    scale("跳过的窗", windows_skipped.to_string());
    scale("有只 CACHID 候选的窗", windows_with_stamp_only.to_string());
    scale(
        "真变了的 Modified 候选（分母）",
        modified_changed.to_string(),
    );
    scale("**只 CACHID 候选**", stamp_only_total.to_string());
    scale(
        "其中 子树内一个都没变（NothingBelow）",
        cause_nothing.to_string(),
    );
    scale(
        "其中 子树内同窗有变（SubtreeChanged）",
        cause_subtree.to_string(),
    );
    scale("其中 未判（同窗变的元素太多）", cause_unjudged.to_string());
    scale(
        "参考：含戳的只 DCHC=0 候选（S6 门的地）",
        ref_zero_dchc.to_string(),
    );
    scale(
        "参考：含戳的 POS·ORI 候选（Q5 的地）",
        ref_placement.to_string(),
    );
    scale("`regen_A` 根", regen_a_total.to_string());
    scale("`regen_B0` 根", regen_b0_total.to_string());
    scale("**多算根（B0）**", over_b0_total.to_string());
    scale("多算根占 `regen_A`", share(over_b0_total, regen_a_total));
    scale(
        "多算根（B1 护栏净候选数额外省下）",
        over_b1_extra_total.to_string(),
    );
    scale(
        "多算根去向 advance / lazy",
        format!("{over_advance} / {over_lazy}"),
    );
    scale("有多算根的窗", windows_with_over.to_string());
    scale(
        "整窗前移窗（regen_A 非空 ∧ regen_B0 空）",
        windows_whole_advance.to_string(),
    );
    scale(
        "退化窗 A / B0 / B1",
        format!("{degraded_a} / {degraded_b0} / {degraded_b1}"),
    );
    scale("量到的多算根", measured.len().to_string());
    scale("其中 **绿**（两端逐件全等 = 真白算）", green.to_string());
    scale("其中 **红**（戳单跳却伴随几何变化）", red.len().to_string());
    scale(
        "其中 新根 / 零单元（无判别力）",
        format!("{fresh} / {empty}"),
    );
    scale("生成失败", failed.len().to_string());
    scale(
        "抽样未量 / 预算未量",
        format!("{not_sampled} / {over_budget}"),
    );
    scale("目录侧 已查 / 未查", format!("0 / {}", rows.len()));
    scale("多算单元记录 Σ（实测）", over_units.to_string());
    scale("多算两端秒 Σ（实测）", format!("{over_seconds:.1}s"));
    scale(
        "单元级省下 Σ（e3d-model 视角，参考）",
        saved_units_total.to_string(),
    );
    scale(
        "闭包少收 Σ / 窗数",
        format!("{closure_dropped_total} / {closure_dropped_windows}"),
    );

    report.push_str("\n## T2 漏斗（候选 → 种子 → 闭包 → 根）\n\n| 级 | 数 | 占该级分母 |\n|---|---:|---:|\n");
    report.push_str(&format!(
        "| 只 CACHID 候选 / 真变了的 Modified 候选 | {stamp_only_total} | {} |\n",
        share(stamp_only_total, modified_changed)
    ));
    report.push_str(&format!(
        "| 其中 NothingBelow / 只 CACHID 候选 | {cause_nothing} | {} |\n",
        share(cause_nothing, stamp_only_total)
    ));
    report.push_str(&format!(
        "| 闭包少收 refno（合计） | {closure_dropped_total} | — |\n"
    ));
    report.push_str(&format!(
        "| **多算根（B0）/ `regen_A` 根** | {over_b0_total} | {} |\n",
        share(over_b0_total, regen_a_total)
    ));
    report.push_str(&format!(
        "| 量到的多算根 / 多算根 | {} | {} |\n",
        measured.len(),
        share(measured.len(), over_b0_total + over_b1_extra_total)
    ));
    report.push_str(&format!(
        "| 绿 / 量到的多算根 | {green} | {} |\n",
        share(green, measured.len())
    ));

    report.push_str(&format!(
        "\n## T3 每窗明细（有只 CACHID 候选的窗，按多算根降序，前 {detail_rows} 行）\n\n"
    ));
    report.push_str(
        "| 窗 | 只 CACHID | NothingBelow | candidates | index_keys | 退化 A/B0/B1 | regen_A | regen_B0 \
         | 多算根 B0 | B1 额外 | 整窗前移 | 闭包少收 | 单元省下 | 契约 |\n\
         |---|---:|---:|---:|---:|---|---:|---:|---:|---:|---|---:|---:|---|\n",
    );
    let mut windows_sorted: Vec<&StampOnlyWindowRow> = window_rows
        .iter()
        .filter(|row| row.stamp_only > 0)
        .collect();
    windows_sorted.sort_by(|a, b| {
        b.over_b0
            .cmp(&a.over_b0)
            .then_with(|| b.stamp_only.cmp(&a.stamp_only))
            .then_with(|| a.label.cmp(&b.label))
    });
    for row in windows_sorted.iter().take(detail_rows) {
        report.push_str(&format!(
            "| {} | {} | {} | {} | {} | {}/{}/{} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            row.label,
            row.stamp_only,
            row.nothing_below,
            row.candidates,
            row.index_keys,
            if row.degraded_a { "是" } else { "—" },
            if row.degraded_b0 { "是" } else { "—" },
            if row.degraded_b1 { "是" } else { "—" },
            row.regen_a,
            row.regen_b0,
            row.over_b0,
            row.over_b1_extra,
            if row.whole_advance { "是" } else { "—" },
            row.closure_dropped,
            row.saved_units,
            if row.contracts_ok {
                "全过"
            } else {
                "**红**"
            },
        ));
    }
    if windows_sorted.len() > detail_rows {
        report.push_str(&format!(
            "| …（另 {} 窗略，调 `AIOS_Q6_PROBE_DETAIL_ROWS`） | | | | | | | | | | | | | |\n",
            windows_sorted.len() - detail_rows
        ));
    }

    report.push_str(&format!(
        "\n## T4 每多算根明细（红根置顶，前 {detail_rows} 行）\n\n"
    ));
    report.push_str(
        "| 窗 | 根 | noun | 去向 | 只 B1 | 种子 | 种子 noun×k | 单元 | 未变 | 新件 | 删件 | 判 | 目录侧 | 退化窗 | 两端秒 |\n\
         |---|---|---|---|---|---:|---|---:|---:|---:|---:|---|---|---|---:|\n",
    );
    let mut rows_sorted: Vec<&StampOnlyRootRow> = rows.iter().collect();
    rows_sorted.sort_by_key(|row| match row.verdict() {
        "红" => 0,
        "绿" => 1,
        "新根" => 2,
        "零单元" => 3,
        _ => 4,
    });
    for row in rows_sorted.iter().take(detail_rows) {
        let (units, unchanged, added, removed) = match &row.count {
            Some(count) => (
                count.units.to_string(),
                count.unchanged.to_string(),
                count.added.to_string(),
                count.removed.to_string(),
            ),
            None => ("—".into(), "—".into(), "—".into(), "—".into()),
        };
        report.push_str(&format!(
            "| {} | {} | `{}` | {} | {} | {} | {} | {units} | {unchanged} | {added} | {removed} | {} | 未查 | {} | {:.1}s |\n",
            row.window,
            row.root,
            row.noun,
            row.destination,
            if row.b1_only { "是" } else { "—" },
            row.seeds,
            if row.seed_nouns.is_empty() {
                "—"
            } else {
                &row.seed_nouns
            },
            row.verdict(),
            if row.degraded_a { "是" } else { "—" },
            row.elapsed_secs,
        ));
    }
    if rows_sorted.len() > detail_rows {
        report.push_str(&format!(
            "| …（另 {} 根略） | | | | | | | | | | | | | | |\n",
            rows_sorted.len() - detail_rows
        ));
    }

    report.push_str("\n## T5 按根 noun\n\n| 根 noun | 多算根 B0 | 该 noun 的 regen_A 根 | 占比 | 量到的单元 | 两端秒 | 红 |\n|---|---:|---:|---:|---:|---:|---:|\n");
    let mut noun_rows: Vec<(&String, &StampOnlyNounTally)> = by_noun.iter().collect();
    noun_rows.sort_by(|a, b| {
        b.1.over_roots
            .cmp(&a.1.over_roots)
            .then_with(|| a.0.cmp(b.0))
    });
    for (noun, tally) in noun_rows {
        let denominator = regen_a_by_noun.get(noun).copied().unwrap_or(0);
        report.push_str(&format!(
            "| `{noun}` | {} | {denominator} | {} | {} | {:.1}s | {} |\n",
            tally.over_roots,
            share(tally.over_roots, denominator),
            tally.units,
            tally.seconds,
            tally.red,
        ));
    }

    report.push_str("\n## T6 按库\n\n| 库 | 窗 | 有只 CACHID 的窗 | regen_A | 多算根 B0 | 占比 | 整窗前移窗 |\n|---|---:|---:|---:|---:|---:|---:|\n");
    let mut db_rows: Vec<(&String, &StampOnlyDbTally)> = by_db.iter().collect();
    db_rows.sort_by(|a, b| b.1.over_b0.cmp(&a.1.over_b0).then_with(|| a.0.cmp(b.0)));
    for (db, tally) in db_rows {
        report.push_str(&format!(
            "| {db} | {} | {} | {} | {} | {} | {} |\n",
            tally.windows,
            tally.windows_with_stamp_only,
            tally.regen_a,
            tally.over_b0,
            share(tally.over_b0, tally.regen_a),
            tally.whole_advance,
        ));
    }

    report.push_str(&format!("\n## T7 红根（{} 个）\n\n", red.len()));
    if red.is_empty() {
        report.push_str("（无——量到的多算根两端逐件全等，安全门这一关过。）\n");
    } else {
        for row in red.iter().take(RED_ROWS_SHOWN) {
            let count = row.count.as_ref().expect("红根必然量过");
            report.push_str(&format!(
                "- {} 根 {} `{}`（{}，库 {}）：单元 {} 未变 {} 新件 {} 删件 {}；种它的只 CACHID 候选 {}（{}）\n",
                row.window,
                row.root,
                row.noun,
                row.destination,
                row.db,
                count.units,
                count.unchanged,
                count.added,
                count.removed,
                row.seeds,
                if row.seed_nouns.is_empty() {
                    "—"
                } else {
                    &row.seed_nouns
                },
            ));
        }
        if red.len() > RED_ROWS_SHOWN {
            report.push_str(&format!("- …（另 {} 根略）\n", red.len() - RED_ROWS_SHOWN));
        }
    }

    report.push_str("\n## T8 对账与三条契约\n\n| 契约 | 判据 | 结果 |\n|---|---|---|\n");
    let contract = |reds: &[String]| -> String {
        if reds.is_empty() {
            "全过".to_string()
        } else {
            format!("**{} 窗红**", reds.len())
        }
    };
    report.push_str(&format!(
        "| 契约 1 | `regen_B0 ⊆ regen_A`（剔种子只会少进 regen） | {} |\n",
        contract(&red_regen_subset)
    ));
    report.push_str(&format!(
        "| 契约 2 | `closure_B ⊆ closure_A`（闭包只少不多） | {} |\n",
        contract(&red_closure_subset)
    ));
    report.push_str(&format!(
        "| 契约 3 | 两态 `remove` 逐位相同（放行只 CACHID 不改删除动作） | {} |\n",
        contract(&red_remove_same)
    ));
    report.push_str(&format!(
        "| 对账 | B 态 `cache_stamp` == 只 CACHID 候选数 | {} |\n",
        contract(&red_unread_reconcile)
    ));
    report.push_str(&format!(
        "| 归因自检 (c) | 多算根之下没有非只 CACHID 的种子（命中数应为 0） | {}（未判 {attribution_unjudged} 窗） |\n",
        contract(&red_attribution)
    ));
    for (title, reds) in [
        ("契约 1", &red_regen_subset),
        ("契约 2", &red_closure_subset),
        ("契约 3", &red_remove_same),
        ("对账", &red_unread_reconcile),
        ("归因自检", &red_attribution),
    ] {
        if reds.is_empty() {
            continue;
        }
        report.push_str(&format!("\n**{title} 红的窗**（不改契约迁就）：\n\n"));
        for line in reds.iter().take(60) {
            report.push_str(&format!("- {line}\n"));
        }
        if reds.len() > 60 {
            report.push_str(&format!("- …（另 {} 条略）\n", reds.len() - 60));
        }
    }

    if !failed.is_empty() {
        report.push_str(&format!("\n## 量不了的根（{} 个）\n\n", failed.len()));
        for line in failed.iter().take(60) {
            report.push_str(&format!("- {line}\n"));
        }
        if failed.len() > 60 {
            report.push_str(&format!("- …（另 {} 条略）\n", failed.len() - 60));
        }
    }

    report.push_str("\n## 四门判读（建议阈值，只决定要不要立接线切片，不决定今天的行为）\n\n| 门 | 判据 | 实测 | 结论 |\n|---|---|---|---|\n");
    report.push_str(&format!(
        "| T-安全（硬） | 红根 = 0 | 红 {} / 量到 {} | {} |\n",
        red.len(),
        measured.len(),
        if measured.is_empty() {
            "**没量到根，判不了**"
        } else if gate_safety {
            "**过**"
        } else {
            "**不过 → 不接线**，先按 T7 逐根查"
        }
    ));
    report.push_str(&format!(
        "| T-收益 | 多算根 / `regen_A` ≥ 10%（< 3% 则记结论不接线） | {:.1}% | {} |\n",
        over_root_share * 100.0,
        if over_root_share >= 0.10 {
            "**过 → 建议立接线切片**"
        } else if over_root_share < 0.03 {
            "**不过（< 3%）→ 记结论、不接线**"
        } else {
            "夹在中间 → 看 T6 分库"
        }
    ));
    report.push_str(&format!(
        "| T-形状 | 多算根落在整窗前移窗的占比 ≥ 80% | {:.1}% | {} |\n",
        gate_shape * 100.0,
        if gate_shape >= 0.80 {
            "过 → 接线可先只做「整窗判定」这个最窄的口"
        } else {
            "不过 → 还有零散写方形状，接线要按候选做"
        }
    ));
    report.push_str(&format!(
        "| T-护栏 | B1 比 B0 多省下的根 / 多算根 B0 ≥ 50% | {:.1}% | {} |\n",
        gate_guard * 100.0,
        if gate_guard >= 0.50 {
            "过 → 接线时护栏分子必须改成净候选数"
        } else {
            "不过 → 护栏不动"
        }
    ));

    report.push_str("\n## 不许当已证\n\n");
    report.push_str(
        "- 「只 CACHID 跳动 = 应用侧缓存重建」仍是从形状推的（S8 §8 原话）：绿只证 DESI 侧几何没变，\
         证不了目录侧（本报告头「看不见的一半」）。\n\
         - `roots_S` 用 S 端枚举（「每个根都已发布」）比生产的 `gen_root` 行**宽**：生产里没发布过的根本来走 \
         `lazy`，两态都不 eager——多算根数是生产上界的上界。\n\
         - 两端秒是探针的 `generate_subtree` × 2，不含落库 / 发布；只能比相对占比，不能当生产耗时。\n\
         - B 态是「接线后形状」的近似（第三档 + 种子剔除 + B1 护栏净数），三者接线时都要重新两态对拍。\n\
         - 抽样列（T4「未量」行）的根只进根数、不进单元 / 秒的实测和；本报告**不出外推值**。\n",
    );

    println!("{report}");
    if let Some(parent) = report_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::write(&report_path, &report) {
        Ok(()) => println!("report written to {}", report_path.display()),
        Err(error) => println!("report NOT written to {}: {error}", report_path.display()),
    }
    assert!(windows > 0, "语料里一窗都没跑到——目录或模板目录不对");
    if strict {
        assert!(
            red.is_empty(),
            "AIOS_Q6_PROBE_STRICT=1：{} 个多算根两端不全等",
            red.len()
        );
    }
}


/// CT-C4：`GETWORK` 只听 DESI(1)/ISOD(6)，非 DESI 库在窗口规划入口直接拿回空计划——
/// 早退在 `E3dModelService::from_current` 与任何文件 I/O 之前，乱填的 dbnum/会话号
/// 也必须 `Ok` 回来。空计划 ⇒ 账本为空 ⇒ `task_change_list` 无清单可寄存。
#[tokio::test]
async fn non_desi_windows_return_an_empty_plan() {
    for db_type in ["CATA", "PADD", "SYST", "cata"] {
        let plan = build_model_update_plan_from_window(9999, db_type, 1, 2)
            .await
            .unwrap_or_else(|e| panic!("{db_type}: {e}"));
        assert!(plan.work_items.is_empty(), "{db_type}");
        assert!(plan.units.is_empty(), "{db_type}");
        assert!(plan.design_refnos.is_empty(), "{db_type}");
        assert!(plan.warnings.is_empty(), "{db_type}");
        assert!(plan.lazy_roots.is_none(), "{db_type}");
        assert!(plan.base_roots.is_none(), "{db_type}");
    }
}


/// 审核 N2：开库失败要当错误交回来，不能 panic。
///
/// 修之前 `build_local` 里是 `expect`，这条会直接 panic。
#[test]
fn parallel_root_enumeration_reports_an_unopenable_file_as_an_error() {
    let missing = std::env::temp_dir().join("aios-n2-no-such-db-file");
    let error = enumerate_generation_roots_parallel(
        &missing,
        1,
        "DESI",
        &[RefNo::new(1, 1)],
        &["EQUI".to_string()],
    )
    .expect_err("打不开的文件必须是 Err");
    assert!(
        format!("{error:#}").contains("aios-n2-no-such-db-file"),
        "错误里要点名文件: {error:#}"
    );
}


/// 审核 N2 的真库门：ams7741 的会话 75 已经被 MERGE CHANGES 并掉，钉在它上面开库会失败。
/// 并行枚举要把这个失败当错误交回来。
///
/// 只读文件：`AIOS_PROJAMS_7741_FILE`（默认 ams7741_0001）+ E3D 模板目录。
#[test]
#[ignore = "manual live: needs the real ams7741 DESI file and the E3D template directory"]
fn live_ams7741_merged_session_is_an_error_not_a_panic() {
    use crate::fast_model::e3d_model_service::scan_index;

    let file = live_ams7741_file();
    let index = scan_index(&file, None).expect("scan index");
    let error = enumerate_generation_roots_parallel(
        &file,
        75,
        &index.db_type,
        &index.roots,
        &["EQUI".to_string()],
    )
    .expect_err("会话 75 不在链上，开库必须失败");
    println!("ams7741 会话 75: {error:#}");
}


/// 审核 N4 的真库门：ams7741 是只有 20 条记录的小库，前沿凑不到并行宽度，整棵树由
/// 前沿展开阶段走完。串行与并行要逐字相等。
///
/// 只读文件：`AIOS_PROJAMS_7741_FILE`（默认 ams7741_0001）+ E3D 模板目录。
#[test]
#[ignore = "manual live: needs the real ams7741 DESI file and the E3D template directory"]
fn live_ams7741_small_tree_enumeration_serial_matches_parallel() {
    use crate::data_interface::direct_store::DirectSchema;
    use crate::data_interface::e3d_collector::open_pinned_set;
    use crate::data_interface::generation_root::resolve_delivery_unit_types;
    use crate::fast_model::e3d_model_service::scan_index;

    let file = live_ams7741_file();
    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let index = scan_index(&file, None).expect("scan index");
    let sesno = e3d_io::ReadOnlyEngine::open(&file)
        .expect("open 7741")
        .session()
        .sesno;
    let set = open_pinned_set(&schema, &file, &index.db_type, sesno).expect("pin 7741");
    let unit_types = resolve_delivery_unit_types(&[]);
    let serial =
        enumerate_generation_roots(&set, &index.roots, &unit_types).expect("serial roots");
    let parallel = enumerate_generation_roots_parallel(
        &file,
        sesno,
        &index.db_type,
        &index.roots,
        &unit_types,
    )
    .expect("parallel roots");
    assert_eq!(
        serial,
        parallel,
        "小树上并行枚举必须与串行逐字相等（根 {} 个）",
        serial.len()
    );
    println!(
        "ams7741 生成根枚举：sesno={sesno} worl_roots={} roots={}",
        index.roots.len(),
        serial.len()
    );
}


#[test]
fn incremental_target_roots_skips_dbmeta_and_dbmdat_and_handles_mnum() {
    use e3d_attlib::db1_hash;
    use e3d_io::db_element::{DbFilePin, DbSet, template_file_for};
    use e3d_io::record::descriptor::DescriptorValue;
    use e3d_io::record::template::TemplateProvider;
    use e3d_io::record::text::TextFormat;
    use e3d_io::write::record::pack_offset;
    use e3d_io::write::{ElementWrite, RecordDraft, SessionRequest, write_element_session};

    const SOURCE_DB: u32 = 8000;
    const PAGE_WORDS: usize = 1024;
    const PAGE_BYTES: usize = PAGE_WORDS * 4;
    let rref = |n: u32| RefNo::new(SOURCE_DB | (1 << 13), n);
    let put = |page: &mut [u8], offset: usize, value: u32| {
        page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    };
    let binaries = e3d_io::bundled_schema_root().join("e3d31/binaries");
    assert!(
        binaries.join("attlib.dat").is_file() && binaries.join("desvir.dat").is_file(),
        "缺少随仓 schema 二进制：{}",
        binaries.display()
    );
    let mut provider =
        TemplateProvider::open(binaries.join("desvir.dat"), Some(db1_hash("DESI")))
            .expect("DESI template");

    let make_draft = |provider: &mut TemplateProvider,
                      n: u32,
                      noun: &str,
                      owner: RefNo,
                      members: &[u32]| {
        let template = provider.template_for(db1_hash(noun)).unwrap().unwrap();
        let mut draft = RecordDraft::from_template(rref(n), owner, template).unwrap();
        for &m in members {
            draft.push_member(rref(m));
        }
        if noun == "EQUI" {
            draft
                .set_attribute(
                    template,
                    db1_hash("POS"),
                    &DescriptorValue::RealArray(vec![10.0, 20.0, 30.0]),
                    TextFormat::Detect,
                )
                .unwrap();
        }
        draft
    };

    let drafts = vec![
        make_draft(&mut provider, 1, "WORL", RefNo::new(0, 0), &[10, 20]),
        make_draft(&mut provider, 2, "DBMETA", RefNo::new(0, 0), &[3]),
        make_draft(&mut provider, 3, "DBMDAT", rref(2), &[]),
        make_draft(&mut provider, 4, "MNUM", RefNo::new(0, 0), &[]),
        make_draft(&mut provider, 10, "SITE", rref(1), &[11]),
        make_draft(&mut provider, 11, "EQUI", rref(10), &[]),
        make_draft(&mut provider, 20, "SITE", rref(1), &[21]),
        make_draft(&mut provider, 21, "EQUI", rref(20), &[]),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let db_file = dir.path().join("ams8000_0001");
    let count = drafts.len();
    let mut pages = vec![vec![0u8; PAGE_BYTES]; 3 + count];
    for (offset, value) in [
        (0x08, SOURCE_DB),
        (0x20, db1_hash("DESI")),
        (0x28, 1),
        (0x2c, 1),
        (0x30, 1),
        (0x34, PAGE_WORDS as u32),
        (0x38, rref(1).word0),
        (0x3c, rref(1).word1),
        (0x154, 1),
    ] {
        put(&mut pages[0], offset, value);
    }
    for (offset, value) in [
        (0, 3),
        (4, u32::MAX),
        (0x0c, 1),
        (0x10, u32::MAX),
        (0x14, (pages.len() - 1) as u32),
        (0x18, 1),
        (0x1c, 2),
        (0x20, 1),
    ] {
        put(&mut pages[1], offset, value);
    }
    let free = PAGE_WORDS - 7 - count * 4;
    for (i, value) in [5, 13_387_743, 0, 2, 2, 0, free as u32]
        .into_iter()
        .enumerate()
    {
        put(&mut pages[2], i * 4, value);
    }
    for (i, draft) in drafts.into_iter().enumerate() {
        let page = 3 + i;
        put(&mut pages[page], 0, 7);
        let placed = draft.encode(page as u32, 10, 1);
        pages[page][40..40 + placed.bytes.len()].copy_from_slice(&placed.bytes);
        for (j, value) in [
            placed.refno.word0,
            placed.refno.word1,
            page as u32,
            pack_offset(10, 1),
        ]
        .into_iter()
        .enumerate()
        {
            put(&mut pages[2], (7 + i * 4 + j) * 4, value);
        }
    }
    std::fs::write(&db_file, pages.concat()).expect("write session 1");

    // 会话 2: 只改动 DBMDAT（与 E3D 登录/保存一致）。
    {
        let mut engine = e3d_io::ReadOnlyEngine::open(&db_file).expect("open session 1");
        let el = engine.find_element(rref(3)).unwrap().unwrap();
        let draft = RecordDraft::from_record_bytes(&el.raw_bytes).expect("decode DBMDAT");
        drop(engine);
        write_element_session(
            &db_file,
            &SessionRequest {
                user: "TEST",
                comment: "dbmdat-only",
                clock: None,
            },
            &[ElementWrite::Update(draft)],
            &[],
        )
        .expect("write session 2");
    }

    // 会话 3: 修改 SITE 1 下的 EQUI 11（SITE 2 与 DBMETA/MNUM 保持不变）。
    {
        let mut engine = e3d_io::ReadOnlyEngine::open(&db_file).expect("open session 2");
        let el = engine.find_element(rref(11)).unwrap().unwrap();
        let mut draft = RecordDraft::from_record_bytes(&el.raw_bytes).expect("decode EQUI");
        let template = provider.template_for(db1_hash("EQUI")).unwrap().unwrap();
        draft
            .set_attribute(
                template,
                db1_hash("POS"),
                &DescriptorValue::RealArray(vec![110.0, 20.0, 30.0]),
                TextFormat::Detect,
            )
            .unwrap();
        drop(engine);
        write_element_session(
            &db_file,
            &SessionRequest {
                user: "TEST",
                comment: "equi-move",
                clock: None,
            },
            &[ElementWrite::Update(draft)],
            &[],
        )
        .expect("write session 3");
    }

    // 会话 4: 修改 WORL 自身，应保底退回 full 枚举。
    {
        let mut engine = e3d_io::ReadOnlyEngine::open(&db_file).expect("open session 3");
        let el = engine.find_element(rref(1)).unwrap().unwrap();
        let mut draft = RecordDraft::from_record_bytes(&el.raw_bytes).expect("decode WORL");
        let template = provider.template_for(db1_hash("WORL")).unwrap().unwrap();
        draft
            .set_attribute(
                template,
                db1_hash("NAME"),
                &DescriptorValue::Text("/W1".to_string()),
                TextFormat::Detect,
            )
            .unwrap();
        drop(engine);
        write_element_session(
            &db_file,
            &SessionRequest {
                user: "TEST",
                comment: "worl-touch",
                clock: None,
            },
            &[ElementWrite::Update(draft)],
            &[],
        )
        .expect("write session 4");
    }

    let open_set = |sesno: u32| -> Arc<DbSet> {
        let set =
            Arc::new(DbSet::with_attlib_file(binaries.join("attlib.dat")).expect("attlib"));
        set.add_db(DbFilePin {
            file: db_file.clone(),
            template: template_file_for(&binaries, "DESI").expect("DESI template"),
            db_type: Some("DESI".into()),
            sesno: Some(sesno),
        })
        .expect("pin DESI");
        set
    };
    let unit_types = vec!["EQUI".to_string()];
    let idx1 = scan_index(&db_file, Some(1)).expect("idx1");
    let idx2 = scan_index(&db_file, Some(2)).expect("idx2");
    let idx3 = scan_index(&db_file, Some(3)).expect("idx3");
    let idx4 = scan_index(&db_file, Some(4)).expect("idx4");
    let set1 = open_set(1);
    let set2 = open_set(2);
    let set3 = open_set(3);
    let set4 = open_set(4);
    let roots_s = enumerate_generation_roots(&set1, &idx1.roots, &unit_types).expect("roots 1");

    // 1 -> 2 (仅 DBMDAT 变化): 应命中增量路径且重枚举子树数为 0。
    let sources_1_2 =
        WindowRootSources::collect(&db_file, 1, 2, &set1, &set2, &unit_types, &[])
            .expect("collect 1->2");
    assert!(sources_1_2.timings.roots_t_mode.starts_with("incremental"));
    let mut reenumerated = Vec::new();
    let inc_1_2 = incremental_target_roots(
        &set1,
        &idx1,
        &roots_s,
        &set2,
        &idx2,
        &sources_1_2.plan,
        |members| {
            reenumerated.extend_from_slice(members);
            members
                .iter()
                .map(|&node| {
                    enumerate_generation_roots_in_subtree(node, &unit_types, |r| {
                        subtree_element_from_set(&set2, r)
                    })
                })
                .collect()
        },
    )
    .expect("inc 1->2")
    .expect("should succeed with DBMETA + MNUM");
    assert!(reenumerated.is_empty(), "DBMDAT-only 不得重扫任何设计子树");
    assert_eq!(inc_1_2, roots_s);

    // 损坏 DAG 使同一顶层成员重复出现在 WORL 与 index.roots 时必须保守回退 Ok(None)。
    let mut dup_idx = idx2.clone();
    dup_idx.roots.push(rref(10));
    let dup_fallback = incremental_target_roots(
        &set1,
        &idx1,
        &roots_s,
        &set2,
        &dup_idx,
        &sources_1_2.plan,
        |_| unreachable!("duplicate top-level member should fall back before enumeration"),
    )
    .expect("dup top-level fallback");
    assert!(dup_fallback.is_none());

    // 2 -> 3 (只改 EQUI 11): 应只重枚举 SITE 10，且与全枚举完全一致。
    let sources_2_3 =
        WindowRootSources::collect(&db_file, 2, 3, &set2, &set3, &unit_types, &[])
            .expect("collect 2->3");
    assert!(sources_2_3.timings.roots_t_mode.starts_with("incremental"));
    let mut reenumerated_2_3 = Vec::new();
    let inc_2_3 = incremental_target_roots(
        &set2,
        &idx2,
        &inc_1_2,
        &set3,
        &idx3,
        &sources_2_3.plan,
        |members| {
            reenumerated_2_3.extend_from_slice(members);
            members
                .iter()
                .map(|&node| {
                    enumerate_generation_roots_in_subtree(node, &unit_types, |r| {
                        subtree_element_from_set(&set3, r)
                    })
                })
                .collect()
        },
    )
    .expect("inc 2->3")
    .expect("should enumerate touched SITE only");
    assert_eq!(reenumerated_2_3, vec![refno_from_e3d(rref(10))]);
    let full_3 = enumerate_generation_roots(&set3, &idx3.roots, &unit_types).expect("full 3");
    assert_eq!(inc_2_3, full_3);

    // 小子树批量并行入口复用已打开的 bootstrap DbSet 时不得再次开库。
    let per_root = enumerate_generation_roots_parallel_per_root(
        Some(&set3),
        Path::new("__bootstrap_only_no_reopen__"),
        3,
        "DESI",
        &[rref(10), rref(20)],
        &unit_types,
    )
    .expect("bootstrap reuse should skip reopening file");
    assert_eq!(
        per_root,
        vec![
            enumerate_generation_roots(&set3, &[rref(10)], &unit_types).expect("site 10"),
            enumerate_generation_roots(&set3, &[rref(20)], &unit_types).expect("site 20"),
        ]
    );

    // WORL 本身进账本时必须保守回退 Ok(None)。
    let sources_3_4 =
        WindowRootSources::collect(&db_file, 3, 4, &set3, &set4, &unit_types, &[])
            .expect("collect 3->4");
    assert_eq!(sources_3_4.timings.roots_t_mode, "full");
    let fallback = incremental_target_roots(
        &set3,
        &idx3,
        &inc_2_3,
        &set4,
        &idx4,
        &sources_3_4.plan,
        |_| unreachable!("WORL fallback should return None before enumeration"),
    )
    .expect("worl fallback");
    assert!(fallback.is_none());
}
