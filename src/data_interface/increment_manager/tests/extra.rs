#[cfg(test)]
mod transform_subtree_tests {
    use super::super::super::*;

    #[tokio::test]
    #[ignore = "manual live: requires the configured AvevaMarineSample Surreal database"]
    async fn live_transform_branch_includes_known_model_child() {
        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");
        let manager = AiosDBManager::init_form_config()
            .await
            .expect("init manager");
        let branch = RefnoEnum::from("24381/100817");
        let damp = RefnoEnum::from("24381/100819");
        let nodes = manager
            .get_inst_relate_nodes_in_subtree(&HashSet::from([branch]))
            .await
            .expect("collect model nodes in BRAN subtree");
        assert!(nodes.contains(&damp));
        manager
            .update_world_transforms(&HashSet::from([branch]))
            .await
            .expect("refresh BRAN subtree transforms");
    }
}

/// 2026-08-07 审核 P0 的回归：暂存窗口内纯位姿 Transform 的写路由。
///
/// 此前 `run_staged_non_regen_work` → `update_world_transforms` 的 world_trans
/// 指针批量 UPDATE 用 `SUL_DB.query` 直写持久层——窗口计算期间持久层被写入
/// 指向暂存专属 trans 记录的悬空指针，且暂存里的旧指针让窗口内 AABB 刷新拿
/// 旧位置算包围盒、房间变更判定失灵。该路径此前没有任何测试覆盖。
#[cfg(test)]
mod staged_transform_write_routing_tests {
    use super::super::super::*;

    /// 「回退即红」源码钉：变换产物刷新的函数体内不得出现 SUL_DB 直连，指针
    /// 批量 UPDATE 必须经 execute_model_write 路由。函数嵌着窗口设施与实库
    /// 查询、无法用纯函数钉住，与本文件其余源码钉同一手法（marker 用 `concat!`
    /// 拼接，避免本测试自己的字面量先于真函数被命中）。
    #[test]
    fn transform_pointer_updates_route_through_execute_model_write() {
        let src = include_str!("../../increment_manager.rs");
        let body = src
            .split_once(concat!(
                "pub(crate) async fn ",
                "refresh_world_transform_products("
            ))
            .expect("refresh_world_transform_products 必须存在")
            .1
            .split_once("#[cfg(test)]")
            .expect("函数体到下一个测试模块为止")
            .0;
        assert!(
            !body.contains(concat!("SUL", "_DB")),
            "变换产物刷新不得出现任何 SUL_DB 直连（2026-08-07 P0）"
        );
        assert!(
            body.contains("execute_model_write"),
            "world_trans 指针 UPDATE 必须经 execute_model_write 路由"
        );
    }
}

/// 重扫跳过分支的源码钉（2026-08-17 审核 P1/P2）。
///
/// marker 一律用 `concat!` 拼接：本模块自己的字面量不许先于真代码被
/// `split_once` / `find` 命中（同文件 `transform_pointer_updates_...` 的手法）。
#[cfg(test)]
mod sweep_skip_blocker_pins {
    /// 重扫路径上「跳过一个候选」必须留下阶段 blocker，不许无声。
    ///
    /// 会话号读失败若只 warn+continue，ADR-025 的清单会在缺着这个库的情况下
    /// 宣告 data_ready、模型门照开，而库持续读不动时外面没有任何痕迹；连败
    /// park 的跳过分支同理。回退到静默跳过就红。
    #[test]
    fn sweep_skips_always_leave_a_phase_blocker() {
        let source = include_str!("../../increment_manager.rs");
        let sweep = source
            .split_once(concat!("async fn ", "sweep_dirs("))
            .expect("sweep_dirs 必须存在")
            .1
            .split_once(concat!("fn ", "reinit_batch("))
            .expect("sweep_dirs 之后是 reinit_batch")
            .0;

        let sesno_err = sweep
            .split_once(concat!("无法读取最新会话", "的数据库文件"))
            .expect("会话号读失败分支必须存在")
            .1;
        let blocker_at = sesno_err
            .find(concat!("phase_blockers", ".push"))
            .expect("会话号读失败必须记阶段 blocker");
        let continue_at = sesno_err
            .find(concat!("continue", ";"))
            .expect("随后跳过该候选");
        assert!(blocker_at < continue_at, "blocker 必须在 continue 之前");

        let parked = sweep
            .split_once(concat!("batch_failure", "_parked("))
            .expect("连败 park 检查必须在重扫路径上")
            .1;
        let blocker_at = parked
            .find(concat!("phase_blockers", ".push"))
            .expect("park 的跳过必须记阶段 blocker");
        let continue_at = parked
            .find(concat!("continue", ";"))
            .expect("随后跳过该候选");
        assert!(
            blocker_at < continue_at,
            "park blocker 必须在 continue 之前"
        );

        // park 检查必须在两条入队分支（reinit / discover_batch）之前——
        // 它拦的是「再跑一遍注定失败的批次」，放行后再拦等于没拦。
        let park_at = sweep.find(concat!("batch_failure", "_parked(")).unwrap();
        // 调用可能被 rustfmt 断行（`self\n.discover_batch(`），marker 不带接收者。
        let reinit_at = sweep
            .find(concat!(".reinit", "_batch("))
            .expect("reinit 入队分支");
        let discover_at = sweep
            .find(concat!(".discover", "_batch("))
            .expect("discover 入队分支");
        assert!(
            park_at < reinit_at && park_at < discover_at,
            "park 检查必须先于任何入队分支"
        );
    }
}
