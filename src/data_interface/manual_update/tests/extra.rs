#[cfg(test)]
mod preview_session_tests {
    use super::super::super::*;

    /// 空保存与净抵消会话没有操作 key，但仍属于冻结会话页清单；preview 不得漏掉。
    #[test]
    fn preview_sessions_come_from_the_frozen_session_page_list() {
        let mut preview = DbnumPreview::default();
        let details = fill_change_summary(&mut preview, &BTreeMap::new(), &[25, 26]);
        assert!(details.is_empty());
        assert_eq!(
            preview
                .sessions
                .iter()
                .map(|session| (
                    session.sesno,
                    session.added,
                    session.modified,
                    session.deleted,
                ))
                .collect::<Vec<_>>(),
            vec![(25, 0, 0, 0), (26, 0, 0, 0)]
        );
    }
}

/// 预览的 `model_affecting` 与 direct 窗口规划器同口径（2026-09-08）。
///
/// 回执里 `details` 说「这次变更影响不影响模型」，`units` 说「这个根会不会重生成」。
/// 两句话出自两个判据时就会打架：元数据门接线之前，一次改名在 `details` 里是
/// 「不影响」、在 `units` 里是 `will_generate = true`。
#[cfg(test)]
mod metadata_gate_caliber_tests {
    use super::super::super::*;
    use crate::data_interface::ele_ops::ModifiedElement;
    use aios_core::NamedAttrValue;

    /// 窗口里被改的那个 ELBO，与它的 BRAN 属主（`units` 侧要有个交付单元可落）。
    const ELBO: RefU64 = RefU64((24384u64 << 32) | 1);
    const BRAN: RefU64 = RefU64((24384u64 << 32) | 2);

    /// 一窗一个元素，只改给定的这几个属性（结构不动）。
    fn window(attr_names: &[&str]) -> BTreeMap<u32, Vec<EleOperationData>> {
        let mut modified_attrs = HashMap::new();
        for name in attr_names {
            modified_attrs.insert(
                (*name).to_string(),
                (
                    NamedAttrValue::StringType("old".into()),
                    NamedAttrValue::StringType("new".into()),
                ),
            );
        }
        BTreeMap::from([(
            25,
            vec![EleOperationData::new(
                ELBO,
                25,
                EleOperationDetail::Modified(ModifiedElement {
                    current_data: Default::default(),
                    added_attrs: Default::default(),
                    deleted_attrs: Default::default(),
                    modified_attrs,
                    added_explicit_attrs: Default::default(),
                    deleted_explicit_attrs: Default::default(),
                    modified_explicit_attrs: Default::default(),
                    added_uda_attrs: Default::default(),
                    deleted_uda_attrs: Default::default(),
                    modified_uda_attrs: Default::default(),
                    noun: "ELBO".into(),
                    children_changed: None,
                }),
            )],
        )])
    }

    fn affecting(attr_names: &[&str], metadata_gate: bool) -> bool {
        let details = merge_net_change_details_with(&window(attr_names), metadata_gate);
        assert_eq!(details.len(), 1);
        details[0].model_affecting
    }

    /// `ELBO` 挂在 `BRAN` 底下，别的什么都没有。
    fn snapshot() -> OwnershipSnapshot {
        let node = |owner: Option<RefU64>, noun: &str| OwnerNode {
            owner: owner.map(RefnoEnum::from),
            noun: noun.to_string(),
            name: String::new(),
        };
        OwnershipSnapshot {
            base: HashMap::from([
                (RefnoEnum::from(ELBO), node(Some(BRAN), "ELBO")),
                (RefnoEnum::from(BRAN), node(None, "BRAN")),
            ]),
            ..Default::default()
        }
    }

    /// 门开着：放行的只有拿到两票（字典 DCHC=0 ∧ 生成器不读）的名字，与 `change_metadata_tier` 逐名相同——
    /// 老五个与 S6 新档（`DUTY`；`SCREF` 同样是字典 0 且生成器不读）都不影响模型。`HREF` 自 2026-11-04
    /// 起进了读取集合，门开着也要重算。戳 `CACHID` 字典按构造收不到，2026-09-17 Q6 起第一票由戳表给，
    /// 单独跳、跟着老名单跳都放行；读取集合里的 `DIR` 规划器照旧整根重算，预览也得这么说。
    #[test]
    fn with_the_gate_on_only_the_double_voted_names_are_not_model_affecting() {
        for name in [
            "NAME", "DESC", "PURP", "FUNC", "LCHKDA", "DUTY", "SCREF", "CACHID", "SPAMAP",
        ] {
            assert!(!affecting(&[name], true), "{name}");
        }
        for name in ["DIR", "HREF", "UDA:42"] {
            assert!(affecting(&[name], true), "{name}");
        }
        assert!(!affecting(&["NAME", "DESC"], true));
        assert!(!affecting(&["NAME", "DUTY"], true));
        assert!(!affecting(&["NAME", "CACHID"], true));
        assert!(affecting(&["NAME", "DIR"], true));
        assert!(affecting(&["CACHID", "DIR"], true));
        assert!(affecting(&["NAME", "DIAM"], true));
        // 位姿仍算影响模型：direct 上没有便宜路径，POS 变了那个根照样重算；戳跟着位姿一起变也一样。
        assert!(affecting(&["POS"], true));
        assert!(affecting(&["POS", "CACHID"], true));
    }

    /// 第二档没有自己的开关（S6 定稿，2026-09-17 退役了 `model_skip_unread_attribute_changes`）：
    /// 门开着它就在，判据与规划器那一侧同名同源——`SUPP` / `ACDATE` 字典说 0、生成侧没人按名字
    /// 读它，一律不影响模型；读取集合里的 `DIR` 照旧重算。整个门关上时它无从谈起。
    #[test]
    fn the_unread_attribute_tier_needs_no_switch_of_its_own() {
        for name in ["SUPP", "ACDATE"] {
            assert!(!affecting(&[name], true), "{name}: 门开着第二档就该放行");
            assert!(affecting(&[name], false), "{name}: 门关上就没有第二档");
        }
        assert!(affecting(&["DIR"], true));
        assert!(affecting(&["SUPP", "DIR"], true));
        assert!(affecting(&["SUPP", "DIAM"], true));
        // 老名单那一档与第二档同去向。
        assert!(!affecting(&["NAME"], true));
    }

    /// 门关上：规划器逐位回到「任何属性变了就整根重算」，于是这里一条 `Skip` 都不许剩，
    /// 否则关掉开关反而让预览开始说谎。
    #[test]
    fn with_the_gate_off_even_a_rename_is_model_affecting() {
        for name in ["NAME", "DESC", "PURP", "FUNC", "LCHKDA", "DUTY", "HREF"] {
            assert!(affecting(&[name], false), "{name}");
        }
    }

    /// 源码钉：对外那一层薄壳读的是同一个开关，不是自己另定一档默认。
    #[test]
    fn the_public_merge_reads_the_same_switch_as_the_window_planner() {
        let shell = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"))
            .split_once("pub fn merge_net_change_details(")
            .expect("merge shell exists")
            .1
            .split_once("pub fn merge_net_change_details_with(")
            .expect("merge shell boundary")
            .0;
        assert!(
            shell.contains("crate::options::model_skip_metadata_only_changes()"),
            "薄壳必须读窗口规划器那同一个开关: {shell}"
        );
        // 门只有这一个开关：第二档退役之后，薄壳再读第二个开关就是给它复活了一半。
        assert!(
            !shell.contains(concat!(
                "crate::options::model_skip_unread_",
                "attribute_changes()"
            )),
            "第二档没有开关可读（2026-09-17 退役）: {shell}"
        );
    }

    /// 整条链上钉一次，而不是两头各钉半条：`units` 的 `will_generate` 是
    /// [`build_unit_rollup`] 从 `details.model_affecting` 卷上来的，两句话同口径这件事
    /// 只有把一窗真的走完才看得见。计数不受门影响——门管的是生成不生成，不是数不数。
    #[test]
    fn the_details_verdict_and_the_unit_verdict_are_one_sentence() {
        let verdicts = |attr_names: &[&str], metadata_gate: bool| {
            let details = merge_net_change_details_with(&window(attr_names), metadata_gate);
            let (units, no_generation, warnings) =
                build_unit_rollup(&snapshot(), &details, &resolve_delivery_unit_types(&[]));
            assert_eq!(details.len(), 1);
            assert_eq!(units.len(), 1, "ELBO 落在它的 BRAN 上");
            assert_eq!(units[0].modified, 1, "改了就是改了，门不改计数");
            assert_eq!((no_generation, warnings.len()), (0, 0));
            (details[0].model_affecting, units[0].will_generate)
        };

        // 门开着：拿到两票的名字两边都说「不生成」。
        assert_eq!(verdicts(&["NAME"], true), (false, false));
        assert_eq!(verdicts(&["NAME", "DESC"], true), (false, false));
        assert_eq!(verdicts(&["NAME", "FUNC"], true), (false, false));
        // 戳（Q6，2026-09-17）第一票由戳表给：单独跳记第三档，跟着老名单跳记老档，两边都说「不生成」。
        assert_eq!(verdicts(&["CACHID"], true), (false, false));
        assert_eq!(verdicts(&["NAME", "CACHID"], true), (false, false));
        // 第二个戳（2026-09-19，`SPAMAP` 与 `CACHID` 同档）：同一句话。
        assert_eq!(verdicts(&["SPAMAP"], true), (false, false));
        assert_eq!(verdicts(&["CACHID", "SPAMAP"], true), (false, false));
        // 混进一个几何属性、或混进读取集合里的名字，两边都说「要生成」。
        assert_eq!(verdicts(&["NAME", "DIAM"], true), (true, true));
        assert_eq!(verdicts(&["CACHID", "DIR"], true), (true, true));
        // 门关上：规划器整根重算，两句话一起翻面。
        assert_eq!(verdicts(&["NAME"], false), (true, true));
        // 第二档也是整条链一句话，而且它没有自己的开关：`SUPP` 两边一起说「不生成」。
        assert_eq!(verdicts(&["SUPP"], true), (false, false));
        assert_eq!(verdicts(&["SUPP", "DIR"], true), (true, true));
    }
}

#[cfg(test)]
mod delete_propagation_tests {
    use super::super::super::*;

    fn refno(id: u64) -> RefnoEnum {
        RefnoEnum::from(RefU64((24384u64 << 32) | id))
    }

    fn detail(id: u64, net: NetOp, model_affecting: bool) -> NetChangeDetail {
        NetChangeDetail {
            refno: refno(id),
            net,
            model_affecting,
        }
    }

    /// 现场那一幕：子在 25 被改、父在 26 被删。不传播的话那个子会以「活的更新目标」
    /// 身份进计划，再被拿去文件里解祖先链——而它此刻已经随父一起消失了。
    #[test]
    fn a_child_modified_before_its_owner_was_deleted_becomes_a_delete() {
        let owners = HashMap::from([(refno(24779), refno(24778)), (refno(24778), refno(24775))]);
        let mut details = vec![
            detail(24779, NetOp::Modified, true),
            detail(24778, NetOp::Deleted, true),
        ];

        let folded = propagate_deletes_to_descendants(&mut details, |r| owners.get(&r).copied());

        assert_eq!(folded, 1);
        assert_eq!(details[0].net, NetOp::Deleted);
        assert!(details[0].model_affecting, "被删的子仍要清它的持久行");
        assert_eq!(details[1].net, NetOp::Deleted, "父自己不受影响");
    }

    /// 窗口内新建、又随父一起没了的子节点落到 `Cancelled`：它压根没落过库，
    /// 排一条清理是让下游去删一个从来不存在的东西。这一条靠的是既有的
    /// `(Added, Delete) => Cancelled`，不是新语义。
    #[test]
    fn a_child_added_inside_the_window_is_cancelled_with_its_owner() {
        let owners = HashMap::from([(refno(24779), refno(24778))]);
        let mut details = vec![
            detail(24779, NetOp::Added, true),
            detail(24778, NetOp::Deleted, true),
        ];

        propagate_deletes_to_descendants(&mut details, |r| owners.get(&r).copied());

        assert_eq!(details[0].net, NetOp::Cancelled);
        assert!(!details[0].model_affecting);
    }

    /// 隔代也要传：中间那层未必在本窗口里有任何操作。
    #[test]
    fn the_delete_reaches_grandchildren() {
        let owners = HashMap::from([(refno(3), refno(2)), (refno(2), refno(1))]);
        let mut details = vec![
            detail(3, NetOp::Modified, true),
            detail(1, NetOp::Deleted, true),
        ];

        propagate_deletes_to_descendants(&mut details, |r| owners.get(&r).copied());

        assert_eq!(details[0].net, NetOp::Deleted);
    }

    /// owner 链解不出来就停手：拿一条断链把活元素判成删除，比多做一次更新坏得多。
    #[test]
    fn an_unresolvable_owner_chain_leaves_the_change_alone() {
        let mut details = vec![
            detail(3, NetOp::Modified, true),
            detail(1, NetOp::Deleted, true),
        ];

        let folded = propagate_deletes_to_descendants(&mut details, |_| None);

        assert_eq!(folded, 0);
        assert_eq!(details[0].net, NetOp::Modified);
    }

    /// 数据异常造出环时必须收敛，不能挂住整条增量。
    #[test]
    fn an_owner_cycle_terminates() {
        let owners = HashMap::from([(refno(1), refno(2)), (refno(2), refno(1))]);
        let mut details = vec![detail(1, NetOp::Modified, true)];

        propagate_deletes_to_descendants(&mut details, |r| owners.get(&r).copied());

        assert_eq!(details[0].net, NetOp::Modified);
    }
}


#[cfg(test)]
mod live_tests {
    use super::super::super::*;

    #[tokio::test]
    #[ignore = "manual live: initialize real design-db baselines"]
    async fn live_manual_baseline_all_design_dbnums() {
        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");
        let project = crate::test_support::manual_update_project().await;
        let mgr = AiosDBManager::init_form_config()
            .await
            .expect("init manager");

        let dbnums = std::env::var("AIOS_MANUAL_UPDATE_DBNUM")
            .map(|value| {
                vec![
                    value
                        .parse::<u32>()
                        .expect("AIOS_MANUAL_UPDATE_DBNUM must be u32"),
                ]
            })
            .unwrap_or_else(|_| vec![7997, 7999, 8000]);
        for dbnum in dbnums {
            let count = mgr
                .initialize_project_dbnum_baseline(&project, dbnum)
                .await
                .unwrap_or_else(|error| panic!("initialize dbnum={dbnum}: {error:#}"));
            assert!(count > 0, "dbnum={dbnum} baseline must not be empty");
            assert!(
                DbnumState::applied_sesno(dbnum)
                    .await
                    .expect("read applied sesno")
                    > 0,
                "dbnum={dbnum} watermark must advance after a complete baseline"
            );
        }
    }

    /// Manual end-to-end update against the configured local E3D project.
    ///
    /// 合流之后手动触发只入队（ADR-011），执行走与 worker 相同的消费循环：
    /// 入队 → `drain_queue_until_empty` → 从任务注册表核对每个批次的终态。
    ///
    /// Example:
    /// `AIOS_MANUAL_UPDATE_PROJECT=AvevaMarineSample cargo test
    /// live_manual_update_project -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "manual live: execute incremental data/model update"]
    async fn live_manual_update_project() {
        use crate::data_interface::task_registry::{TASK_KIND_DATA_BATCH, TaskRegistry, TaskState};

        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");
        let project = crate::test_support::manual_update_project().await;
        let mgr = Arc::new(
            AiosDBManager::init_form_config()
                .await
                .expect("init manager"),
        );

        let preview = mgr
            .preview_manual_update(&project, None)
            .await
            .expect("preview manual update");
        println!(
            "preview = {}",
            serde_json::to_string_pretty(&preview).expect("serialize preview")
        );

        let receipt = mgr.enqueue_manual_update(&project, None, None).await;
        println!(
            "receipt = {}",
            serde_json::to_string_pretty(&receipt).expect("serialize receipt")
        );
        // `watch_dbnums` 限定模式会带一条**告知性** warning（「只处理 watch_dbnums
        // 里的库，这是被显式收窄的范围」）。它说的是配置事实，不是失败信号——原来
        // 用 `warnings.is_empty()` 一并当红，会让任何收窄了范围的部署都跑不过。
        // 真正要防的是别的 warning，所以按内容放行这一条。
        let unexpected: Vec<&String> = receipt
            .warnings
            .iter()
            .filter(|warning| !warning.contains("watch_dbnums"))
            .collect();
        assert!(
            unexpected.is_empty(),
            "enqueue 出现预期外的 warning（watch_dbnums 限定模式那条是告知性的，已放行）: {unexpected:?}"
        );

        let ran = crate::data_interface::batch_worker::drain_queue_until_empty(&mgr).await;
        println!("ran {ran} batch task(s)");
        assert_eq!(ran, receipt.enqueued.len(), "每条入队回执都要被消费");

        for info in &receipt.enqueued {
            let entry = TaskRegistry::global()
                .get(&info.task_id)
                .expect("task entry exists");
            assert_eq!(entry.kind, TASK_KIND_DATA_BATCH);
            assert_eq!(
                entry.state,
                TaskState::Succeeded,
                "batch dbnum={:?} did not succeed: {:?}",
                entry.dbnum,
                entry.result
            );
        }
    }

    /// 回退与幽灵水位的端到端（live，ADR-021 / ADR-023）：三幕都必须落到**首次导入基线**，
    /// 而不是增量窗口。
    ///
    /// 幕一（回退默认整库重建）：把库侧水位抬到文件之上 → 手动入队。断言三件事：
    /// 回执不 blocked、warnings 点名「整库重建」、**入队阶段不删数据**（清库归
    /// worker）。随后 worker 消费：冻结点复核仍判回退 → `wipe_dbnum_for_reinit` →
    /// 首次导入基线，终态水位 == 文件水位、批次 warnings 带「检测到回退」与
    /// 「已整库清空」、batch.message 是「首次按需初始化完成」。
    ///
    /// 幕二（水位非零而库里零行）：删光该库 pe 行、把水位压到文件之下（有增量窗口
    /// 可走的形状）→ 旧判据会走增量把 `1..applied` 永远漏掉；新判据（数据支撑）
    /// 必须路由到基线，批次 warnings 带「水位与数据不一致」。
    ///
    /// 幕三把水位设为**恰好等于**文件水位后删光 `pe`，钉住 ADR-023 的启动形态：
    /// 数值上没有增量窗口，仍必须以 applied=0 的普通窗口入队并完成基线；只有
    /// Rollback 使用 `reinitialize` 控制意图。
    ///
    /// 环境：configured Surreal（指 pytest 沙箱即可）+ `AIOS_MANUAL_UPDATE_PROJECT`；
    /// 靶库 `AIOS_MANUAL_UPDATE_DBNUM`（默认 7998，最小设计库）。**本用例会物理
    /// 清空并重建该库**，别指向在乎数据的库。
    #[tokio::test]
    #[ignore = "manual live: wipes and rebuilds AIOS_MANUAL_UPDATE_DBNUM (default 7998)"]
    async fn live_rollback_and_ghost_watermark_reinit_end_to_end() {
        use crate::data_interface::task_registry::{TASK_KIND_DATA_BATCH, TaskRegistry, TaskState};

        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");
        let project = crate::test_support::manual_update_project().await;
        let dbnum: u32 = std::env::var("AIOS_MANUAL_UPDATE_DBNUM")
            .map(|value| value.parse().expect("AIOS_MANUAL_UPDATE_DBNUM must be u32"))
            .unwrap_or(7998);
        let mgr = Arc::new(
            AiosDBManager::init_form_config()
                .await
                .expect("init manager"),
        );

        // 前置：先有一份真实基线（第一次对全新沙箱跑时顺手建）。
        if DbnumState::applied_sesno(dbnum)
            .await
            .expect("read applied")
            == 0
        {
            mgr.initialize_project_dbnum_baseline(&project, dbnum)
                .await
                .unwrap_or_else(|error| panic!("establish baseline dbnum={dbnum}: {error:#}"));
        }
        let file_latest = DbnumState::read(dbnum)
            .await
            .expect("read state")
            .expect("registered state")
            .file_latest_sesno;
        assert!(file_latest > 0, "前置基线必须留下文件观察");

        // 收口一幕的公共断言：消费到终态、数据半边完成（水位对齐文件、库里有行）。
        async fn drain_and_assert(
            mgr: &Arc<AiosDBManager>,
            dbnum: u32,
            file_latest: i32,
            task_id: &str,
            wants: &[&str],
        ) {
            let ran = crate::data_interface::batch_worker::drain_queue_until_empty(mgr).await;
            assert!(ran >= 1, "重建批次必须被消费");
            let entry = TaskRegistry::global()
                .get(task_id)
                .expect("task entry exists");
            assert_eq!(entry.kind, TASK_KIND_DATA_BATCH);
            assert_ne!(
                entry.state,
                TaskState::Failed,
                "重建批次不得失败: {:?}",
                entry.result
            );
            let rendered = serde_json::to_string(&entry.result).expect("render result");
            for want in wants {
                assert!(
                    rendered.contains(want),
                    "任务终态必须带证据「{want}」: {rendered}"
                );
            }
            assert_eq!(
                DbnumState::applied_sesno(dbnum)
                    .await
                    .expect("read applied"),
                file_latest,
                "重建后水位必须对齐文件水位"
            );
            assert!(
                dbnum_has_any_pe_row(dbnum).await.expect("probe"),
                "重建后库里必须有数据"
            );
        }

        // ── 幕一：回退 ──────────────────────────────────────────────────────
        SUL_DB
            .query(format!(
                "UPDATE dbnum_watermark:{dbnum} SET applied_sesno = {0}, sesno = {0};",
                file_latest + 7
            ))
            .await
            .expect("seed rollback")
            .check()
            .expect("valid rollback seed");

        let receipt = mgr
            .enqueue_manual_update(&project, None, Some(&[dbnum]))
            .await;
        assert!(
            receipt.blocked.is_empty(),
            "回退不再阻断: {:?}",
            receipt.blocked
        );
        assert!(
            receipt
                .warnings
                .iter()
                .any(|warning| warning.contains("整库重建")),
            "入队回执必须点名重建: {:?}",
            receipt.warnings
        );
        assert_eq!(receipt.enqueued.len(), 1, "恰好一条重建批次");
        assert!(
            dbnum_has_any_pe_row(dbnum).await.expect("probe"),
            "入队阶段不得清库（清库归 worker 执行体）"
        );
        drain_and_assert(
            &mgr,
            dbnum,
            file_latest,
            &receipt.enqueued[0].task_id,
            // 断言的是实现实际产出的证据片段：回退判定（`ReinitWipeDecision::Wipe`
            // 的文案是「检测到回退（…）」）加上清库动作（「已整库清空 N 行 PE」）。
            // 原先这里写「回退重建：已整库清空」——那是更早的措辞，实现改过之后
            // 这条断言再没跟上来，一直红着。
            &["检测到回退", "已整库清空", "首次按需初始化完成"],
        )
        .await;

        // ── 幕二：幽灵水位（applied>0、pe 零行、file>applied）──────────────
        SUL_DB
            .query(format!(
                "DELETE pe WHERE dbnum = {dbnum}; \
                 UPDATE dbnum_watermark:{dbnum} SET applied_sesno = {0}, sesno = {0};",
                (file_latest - 2).max(1)
            ))
            .await
            .expect("seed ghost watermark")
            .check()
            .expect("valid ghost seed");
        assert!(
            !dbnum_has_any_pe_row(dbnum).await.expect("probe"),
            "幽灵水位夹具要求 pe 零行"
        );

        let receipt = mgr
            .enqueue_manual_update(&project, None, Some(&[dbnum]))
            .await;
        assert!(
            receipt.blocked.is_empty(),
            "幽灵水位不是异常，不得阻断: {:?}",
            receipt.blocked
        );
        assert_eq!(receipt.enqueued.len(), 1, "恰好一条批次");
        drain_and_assert(
            &mgr,
            dbnum,
            file_latest,
            &receipt.enqueued[0].task_id,
            &["水位与数据不一致", "首次按需初始化完成"],
        )
        .await;

        // ── 幕三：追平幽灵水位（file == applied、pe 零行）──────────────────
        SUL_DB
            .query(format!(
                "DELETE pe WHERE dbnum = {dbnum}; \
                 UPDATE dbnum_watermark:{dbnum} SET applied_sesno = {file_latest}, \
                 sesno = {file_latest}, confirmed_empty_baseline_sesno = NONE;"
            ))
            .await
            .expect("seed caught-up ghost watermark")
            .check()
            .expect("valid caught-up ghost seed");
        let receipt = mgr
            .enqueue_manual_update(&project, None, Some(&[dbnum]))
            .await;
        assert!(receipt.blocked.is_empty(), "追平幽灵水位不得阻断");
        assert_eq!(
            receipt.enqueued.len(),
            1,
            "追平幽灵水位必须形成一条重建批次"
        );
        assert_eq!(
            receipt.enqueued[0].intent, "apply_window",
            "幽灵水位按首次导入窗口入队，不能冒充 Rollback 控制意图"
        );
        drain_and_assert(
            &mgr,
            dbnum,
            file_latest,
            &receipt.enqueued[0].task_id,
            &["水位与数据不一致", "首次按需初始化完成"],
        )
        .await;
    }

    /// Read-only live self-check for the ADR-003 reverse index (needs local Surreal).
    ///
    /// Validates the one thing the pure unit tests cannot: the real `ref_rev`
    /// SurrealQL round-trip and `pe → RefnoEnum` deserialization through the
    /// production adapter [`load_ref_reversal`]. Writes nothing (safe to re-run).
    /// Populate the index first with an increment
    /// (`increment_pipeline::live_tests::force_init_watcher_incr_once`).
    ///
    /// Run: `cargo test -p aios-database live_ref_rev_roundtrip_selfcheck -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "manual live: verify ref_rev round-trips against local Surreal"]
    async fn live_ref_rev_roundtrip_selfcheck() {
        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");

        #[derive(serde::Deserialize)]
        struct Cnt {
            count: i64,
        }
        let mut resp = SUL_DB
            .query("SELECT count() AS count FROM ref_rev GROUP ALL;")
            .await
            .expect("ref_rev count query must execute");
        let rows: Vec<Cnt> = resp.take(0).unwrap_or_default();
        let n = rows.first().map(|c| c.count).unwrap_or(0);
        println!("ref_rev rows = {n}");
        if n == 0 {
            println!("(ref_rev 为空：先跑 force_init_watcher_incr_once 触发增量落库再验证)");
            return;
        }

        // The risky path: deserialize an edge's `out` pe-link back into RefnoEnum.
        let mut resp = SUL_DB
            .query("SELECT VALUE out FROM ref_rev WHERE out != NONE LIMIT 1;")
            .await
            .expect("sample query must execute");
        let sample: Vec<Thing> = resp
            .take(0)
            .expect("edge `out` must deserialize into Thing");
        let seed = pe_thing_to_refno(sample.into_iter().next().expect("one sampled referenced"))
            .expect("edge `out` must contain a valid PE refno");

        // Full round-trip through the production query adapter.
        let mut seeds = HashSet::new();
        seeds.insert(seed);
        let map = load_ref_reversal(&seeds)
            .await
            .expect("production reverse-index query must succeed");
        let referrers = map.get(&seed).map(|v| v.len()).unwrap_or(0);
        println!(
            "load_ref_reversal({}) -> {} referrer(s)",
            seed.to_pdms_str(),
            referrers
        );
        assert!(
            map.contains_key(&seed),
            "round-trip: a referenced element must map back to >= 1 referrer"
        );
    }

    /// Full-backfill regression for the shared HVAC catalogue component used
    /// by the dbnum-7997 test data. Before the fix this is red: the live DAMP
    /// table has 72 consumers while `ref_rev` contains only two incrementally
    /// touched rows.
    #[tokio::test]
    #[ignore = "manual live: rebuild complete ref_rev from current Surreal data"]
    async fn live_rebuild_ref_rev_covers_shared_spco_consumers() {
        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");

        let report = rebuild_reverse_index()
            .await
            .expect("full reverse-index rebuild");
        println!(
            "rebuild = {}",
            serde_json::to_string_pretty(&report).expect("serialize report")
        );

        let shared_spco = RefnoEnum::from("23274/295504");
        let mut response = SUL_DB
            .query(
                "SELECT VALUE REFNO FROM DAMP \
                 WHERE SPRE = pe:23274_295504;",
            )
            .await
            .expect("query real DAMP consumers");
        let consumers: Vec<RefnoEnum> = response.take(0).expect("decode DAMP consumers");
        // 消费者总数是店切面相关的（写死 72 钉的是当年那份切面；2026-08-13 testbed
        // 出清 + bran 重生成把子树 DAMP 行补齐后是 75）。结构断言只要求「确实共享」，
        // 精确数走 env 钉——与 resolves_the_real_mdb_declaration 同款拆层。
        assert!(
            consumers.len() >= 2,
            "shared SPCO must have multiple live consumers, got {}",
            consumers.len()
        );
        if let Ok(expected) = std::env::var("AIOS_EXPECT_SPCO_CONSUMERS") {
            let expected: usize = expected
                .parse()
                .expect("AIOS_EXPECT_SPCO_CONSUMERS must be a number");
            assert_eq!(
                consumers.len(),
                expected,
                "shared-SPCO consumer count drifted"
            );
        }

        let reversal = load_ref_reversal(&HashSet::from([shared_spco]))
            .await
            .expect("load rebuilt shared-SPCO reversal");
        let indexed: HashSet<RefnoEnum> = reversal
            .get(&shared_spco)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect();
        let missing = consumers
            .into_iter()
            .filter(|consumer| !indexed.contains(consumer))
            .collect::<Vec<_>>();
        assert!(
            missing.is_empty(),
            "shared SPCO consumers missing after full rebuild: {missing:?}"
        );
    }

    #[tokio::test]
    #[ignore = "manual live: verify shared SPCO expands to real generation roots"]
    async fn live_shared_spco_expands_to_generation_roots() {
        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");

        // ref_rev 是重建产物而非基线副产品——自足重建，不依赖兄弟用例的执行
        // 顺序（B2 首轮本用例先跑，读到的是只有 2 行增量痕迹的 ref_rev，展开 0 根）。
        rebuild_reverse_index()
            .await
            .expect("rebuild reverse index before expansion");

        let mut response = SUL_DB
            .query(
                "SELECT VALUE REFNO FROM DAMP \
                 WHERE SPRE = pe:23274_295504;",
            )
            .await
            .expect("query live DAMP consumers");
        let consumers: Vec<RefnoEnum> = response.take(0).expect("decode DAMP consumers");
        assert!(
            consumers.len() >= 2,
            "shared SPCO must have multiple live consumers, got {}",
            consumers.len()
        );

        let roots =
            expand_live_reverse_cascade(TaskEnv::process(), RefnoEnum::from("23274/295504"))
                .await
                .expect("expand shared-SPCO cascade");
        println!(
            "shared SPCO generation roots = {:?}",
            roots
                .iter()
                .map(|root| (root.root.to_pdms_str(), &root.noun, root.kind))
                .collect::<Vec<_>>()
        );
        // 展开的正文是「归并成交付根」：根数非零、不超过消费者数（多个 DAMP 同属
        // 一根 BRAN 时归并掉）。精确根数与店切面绑定（旧 72→67），走 env 钉。
        assert!(!roots.is_empty(), "shared SPCO expanded to zero roots");
        assert!(
            roots.len() <= consumers.len(),
            "delivery roots ({}) must not exceed live consumers ({})",
            roots.len(),
            consumers.len()
        );
        if let Ok(expected) = std::env::var("AIOS_EXPECT_SPCO_ROOTS") {
            let expected: usize = expected
                .parse()
                .expect("AIOS_EXPECT_SPCO_ROOTS must be a number");
            assert_eq!(roots.len(), expected, "shared-SPCO root count drifted");
        }
        assert!(
            roots.iter().all(|root| {
                root.noun == "BRAN"
                    && root.kind
                        == crate::data_interface::generation_root::GenerationRootKind::DeliveryUnit
            }),
            "shared SPCO must regenerate BRAN delivery units only"
        );
    }

    #[test]
    fn startup_room_dbnum_action_covers_fresh_ghost_behind_model_only_and_uptodate() {
        assert_eq!(
            super::super::super::startup_room_dbnum_action(false, 0, 0, 50, false, None),
            super::super::super::StartupRoomDbnumAction::ApplyWindow { applied_sesno: 0 }
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_action(true, 30, 30, 50, true, None),
            super::super::super::StartupRoomDbnumAction::ApplyWindow { applied_sesno: 30 }
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_action(true, 50, 50, 50, false, None),
            super::super::super::StartupRoomDbnumAction::ApplyWindow { applied_sesno: 0 }
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_action(true, 50, 30, 50, true, None),
            super::super::super::StartupRoomDbnumAction::ModelOnly {
                model_start_sesno: 30
            }
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_action(true, 50, 50, 50, true, None),
            super::super::super::StartupRoomDbnumAction::SkipUpToDate
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_action(true, 50, 50, 50, false, Some(50)),
            super::super::super::StartupRoomDbnumAction::SkipUpToDate
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_action(false, 0, 0, 0, false, None),
            super::super::super::StartupRoomDbnumAction::SkipUpToDate
        );
    }

    #[test]
    fn startup_room_dbnum_skip_respects_watch_scope_debug_scope_and_parked_ledger() {
        assert_eq!(
            super::super::super::startup_room_dbnum_skip_with(7997, 517, |id| id == 8000, |_| true, |_, _| None),
            Some(super::super::super::StartupRoomDbnumSkip::OutOfWatchScope)
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_skip_with(7997, 517, |_| true, |id| id == 8000, |_, _| None),
            Some(super::super::super::StartupRoomDbnumSkip::OutOfDebugScope)
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_skip_with(
                8000,
                725,
                |_| true,
                |_| true,
                |id, end| (id == 8000 && end == 725).then(|| "whole_library_retry_limit".to_owned()),
            ),
            Some(super::super::super::StartupRoomDbnumSkip::Parked {
                cause: "whole_library_retry_limit".to_owned(),
            })
        );
        assert_eq!(
            super::super::super::startup_room_dbnum_skip_with(
                8000,
                726,
                |_| true,
                |_| true,
                |id, end| (id == 8000 && end == 725).then(|| "whole_library_retry_limit".to_owned()),
            ),
            None
        );
    }
}
