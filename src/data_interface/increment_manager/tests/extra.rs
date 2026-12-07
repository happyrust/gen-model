#[cfg(test)]
mod transform_subtree_tests {
    use super::super::super::*;

}

/// 指针批量 UPDATE 用 `SUL_DB.query` 直写持久层——窗口计算期间持久层被写入
#[cfg(test)]
mod staged_transform_write_routing_tests {
    use super::super::super::*;

    /// 「回退即红」源码钉：变换产物刷新的函数体内不得出现 SUL_DB 直连，指针
    /// 批量 UPDATE 必须经 execute_model_write 路由。函数嵌着窗口设施与实库
    #[test]
    fn transform_pointer_updates_route_through_execute_model_write() {
        let src = include_str!("../../increment_manager.rs");
        let body = src
            .split_once(concat!("pub(crate) async fn ", "refresh_world_transform_products("))
            .expect("refresh_world_transform_products 必须存在").1.split_once("#[cfg(test)]").expect("函数体到下一个测试模块为止").0;
        assert!(!body.contains(concat!("SUL", "_DB")), "变换产物刷新不得出现任何 SUL_DB 直连（2026-08-07 P0）");
        assert!(body.contains("execute_model_write"), "world_trans 指针 UPDATE 必须经 execute_model_write 路由");
    }
}

/// 重扫跳过分支的源码钉（2026-08-17 审核 P1/P2）。
#[cfg(test)]
mod sweep_skip_blocker_pins {
    /// 重扫路径上「跳过一个候选」必须留下阶段 blocker，不许无声。
    /// 会话号读失败若只 warn+continue，ADR-025 的清单会在缺着这个库的情况下
    #[test]
    fn sweep_skips_always_leave_a_phase_blocker() {
        let source = include_str!("../../increment_manager.rs");
        let sweep = source
            .split_once(concat!("async fn ", "sweep_dirs("))
            .expect("sweep_dirs 必须存在").1.split_once(concat!("fn ", "reinit_batch(")).expect("sweep_dirs 之后是 reinit_batch").0;
        let sesno_err = sweep.split_once(concat!("无法读取最新会话", "的数据库文件")).expect("会话号读失败分支必须存在").1;
        let blocker_at = sesno_err.find(concat!("phase_blockers", ".push")).expect("会话号读失败必须记阶段 blocker");
        let continue_at = sesno_err.find(concat!("continue", ";")).expect("随后跳过该候选");
        assert!(blocker_at < continue_at, "blocker 必须在 continue 之前");
        let parked = sweep.split_once(concat!("batch_failure", "_parked(")).expect("连败 park 检查必须在重扫路径上").1;
        let blocker_at = parked.find(concat!("phase_blockers", ".push")).expect("park 的跳过必须记阶段 blocker");
        let continue_at = parked.find(concat!("continue", ";")).expect("随后跳过该候选");
        assert!(blocker_at < continue_at, "park blocker 必须在 continue 之前");

        // park 检查必须在两条入队分支（reinit / discover_batch）之前——
        let park_at = sweep.find(concat!("batch_failure", "_parked(")).unwrap();
        // 调用可能被 rustfmt 断行（`self\n.discover_batch(`），marker 不带接收者。
        let reinit_at = sweep.find(concat!(".reinit", "_batch(")).expect("reinit 入队分支");
        let discover_at = sweep.find(concat!(".discover", "_batch(")).expect("discover 入队分支");
        assert!(park_at < reinit_at && park_at < discover_at, "park 检查必须先于任何入队分支");
    }
}
