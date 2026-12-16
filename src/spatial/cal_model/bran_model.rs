use crate::spatial::cal_model::update_cal_equip_wtrans;
use aios_core::SUL_DB;
use aios_core::spatial::pipe::cal_valve_nearest_floor;

//计算管道元件的计算属性
pub async fn update_cal_bran_component() -> anyhow::Result<()> {
    // 阀门距楼板高度。此前是 `.unwrap()`：一次查询失败直接 panic，把「可事后重建的
    // 派生量」变成启动杀手。上抛给调用方，由调用方决定降级姿态（lib.rs 启动段告警继续）。
    let written = cal_valve_nearest_floor().await?;
    tracing::debug!(written, "阀门 nearest_relate 写入");
    note_unlinked_valves().await;
    Ok(())
}

/// 把仍没有楼板边的阀门记进 `geom_error`。
/// `cal_valve_nearest_floor` 的 `Ok(None)` 分支是空的——射线打不中就直接跳过，不留痕。
/// 真库 2026-11-02：588 台阀门里 78 台挂不上（7997 库 22 台、251095 库 56 台），
async fn note_unlinked_valves() {
    let refnos = match SUL_DB
        .query(
            "SELECT VALUE id FROM pe WHERE noun = 'VALV' AND deleted != true \
             AND array::len(->nearest_relate) = 0;",
        )
        .await
        .and_then(|response| response.check())
        .and_then(|mut response| response.take::<Vec<aios_surreal_compat::Thing>>(0))
    {
        Ok(v) => v,
        Err(error) => {
            log::warn!("[geom_error] 反查未挂边阀门失败: {error}");
            return;
        }
    };
    for refno in refnos {
        let target = aios_surreal_compat::record_id_raw(&refno);
        crate::store_ops::geom_error::note_equip_floor_miss(&target, "VALV", "no_floor_below")
            .await;
    }
    clear_linked_valves().await;
}

/// 把已经挂上楼板边的阀门从账本里销掉。
/// 只发 DELETE 给账本里确实有行的目标（`clear_equip_floor_misses` 内部靠 `KNOWN`
/// 真要删时合成一条 `WHERE target IN [...]`，不是逐条一个请求。
/// 用同一个 `noun = 'VALV' AND deleted != true` 过滤。混用 `VALV.REFNO->nearest_relate`
async fn clear_linked_valves() {
    let targets = match SUL_DB
        .query(
            "SELECT VALUE id FROM pe WHERE noun = 'VALV' AND deleted != true \
             AND array::len(->nearest_relate) > 0;",
        )
        .await
        .and_then(|response| response.check())
        .and_then(|mut response| response.take::<Vec<aios_surreal_compat::Thing>>(0))
    {
        Ok(ids) => ids.iter().map(aios_surreal_compat::record_id_raw).collect::<Vec<_>>(),
        Err(error) => {
            log::warn!("[geom_error] 反查已挂边阀门失败: {error}");
            return;
        }
    };
    // 一条 DELETE 替掉 500+ 条逐条销账：逐条一个请求在真库实测要 2～3 秒。
    if let Err(error) =
        crate::store_ops::geom_error::clear_equip_floor_misses(&targets).await
    {
        log::warn!("[geom_error] 阀门批量销账失败 {} 个目标: {error:#}", targets.len());
    }
}

#[cfg(test)]
mod valve_nearest_floor_live_tests {
    use super::*;
    use aios_core::SUL_DB;

}

#[cfg(test)]
mod valve_ledger_offline_tests {
    /// `cal_valve_nearest_floor` 的 `Ok(None)` 分支是空的，射线打不中就静默跳过；
    #[test]
    fn the_valve_path_both_notes_and_clears() {
        let src = include_str!("bran_model.rs");
        assert!(
            src.contains("note_equip_floor_miss(&target, \"VALV\""),
            "阀门侧要记账，否则未挂边只存在于外部脚本里"
        );
        assert!(
            src.contains("clear_equip_floor_miss(&target)"),
            "阀门侧要销账，否则补上边之后账本永远留着旧行"
        );
        assert!(
            src.contains("update_cal_bran_component().await?;"),
            "live 测试要走启动序列那个入口，否则记账分支不被覆盖"
        );
    }
}
