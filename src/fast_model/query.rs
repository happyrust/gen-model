use aios_core::expression::query_cata::query_gm_param;
use aios_core::pdms_data::GmParam;
use aios_core::pdms_types::{PdmsGenericType, TOTAL_CATA_GEO_NOUN_NAMES};
use aios_core::{RefU64, RefnoEnum};
use std::str::FromStr;

pub async fn query_gm_params(refno: RefnoEnum) -> anyhow::Result<Vec<GmParam>> {
    let mut gms = vec![];
    let mut children = vec![];
    for c in aios_core::get_children_named_attmaps(refno).await? {
        if TOTAL_CATA_GEO_NOUN_NAMES.contains(&c.get_type_str()) {
            children.push(c.clone());
        }
        //有可能嵌套负实体
        for cc in aios_core::get_children_named_attmaps(c.get_refno_or_default()).await? {
            if TOTAL_CATA_GEO_NOUN_NAMES.contains(&cc.get_type_str()) {
                children.push(cc);
            }
        }
    }
    // dbg!(&children);
    for geo_am in children {
        //todo visible 不应该在这里执行过滤
        //后续如果需要使用这些不同等级的模型，需要切换
        // dbg!(&geo_am);
        if !geo_am.is_visible_by_level(None).unwrap_or(true) {
            continue;
        }
        let is_spro = geo_am.get_type_str() == "SPRO"; //todo add other types
        let geom = query_gm_param(&geo_am, is_spro).await.unwrap_or_default();
        // dbg!(&geom);

        gms.push(geom);
    }
    Ok(gms)
}

#[inline]
pub async fn get_generic_type(refno: RefnoEnum) -> anyhow::Result<PdmsGenericType> {
    let types = match indexed_ancestor_types(refno).await {
        Some(types) => types,
        None => aios_core::get_ancestor_types(refno).await?,
    };
    Ok(resolve_generic_type(types))
}

fn resolve_generic_type(types: impl IntoIterator<Item = String>) -> PdmsGenericType {
    for t in types {
        if let Ok(generic) = PdmsGenericType::from_str(&t) {
            return generic;
        }
    }
    PdmsGenericType::UNKOWN
}

/// 自己连同祖先的类型（自己在前），先走层级索引：不受 `fn::ancestor` 9 跳的限制，顶上的 WORL 不在里面。
/// 索引不能用、或在 staging 窗口里时回 `None`，调用方照旧问 aios_core。
async fn indexed_ancestor_types(refno: RefnoEnum) -> Option<Vec<String>> {
    if aios_core::rs_surreal::staging::active_staging_reads().is_some() {
        return None;
    }
    indexed_ancestor_types_on(&aios_core::SUL_DB, refno).await
}

async fn indexed_ancestor_types_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    refno: RefnoEnum,
) -> Option<Vec<String>> {
    if !(refno.is_valid() && refno.is_latest()) {
        return None;
    }
    match crate::data_interface::tree_idx::indexed_ancestors_on(db, refno.refno()).await {
        Ok(chain) => chain.map(|chain| chain.into_iter().map(|(_, noun)| noun).collect()),
        Err(error) => {
            log::warn!("[tree_idx] 按索引取 {refno} 的祖先类型出错，改问 aios_core: {error:#}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn indexed_ancestor_types_matches_fallback_and_handles_deep_chains() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem db");
        db.use_ns("query_test")
            .use_db("ancestors")
            .await
            .expect("use ns/db");

        crate::data_interface::embedded_surql::define_embedded_functions_on(&db)
            .await
            .expect("define embedded functions");

        let dbnum = 7997u32;
        let at = |extent: u32, ref1: u32| RefU64::from_two_nums(dbnum | (extent << 13), ref1);
        let world = at(1, 0);
        let site = at(2, 10);
        let zone = at(2, 20);
        let pipe = at(2, 30);
        let bran = at(2, 40);
        let elbo = at(2, 50);

        let mut stmts = vec![
            format!("UPSERT dbnum_watermark:{dbnum} SET dbnum = {dbnum}, db_type = 'DESI', applied_sesno = 5, sesno = 5;"),
            format!("CREATE {} SET dbnum = {dbnum}, noun = 'WORL', owner = NONE, deleted = false;", world.to_pe_key()),
            format!("CREATE {} SET dbnum = {dbnum}, noun = 'SITE', owner = {}, deleted = false;", site.to_pe_key(), world.to_pe_key()),
            format!("CREATE {} SET dbnum = {dbnum}, noun = 'ZONE', owner = {}, deleted = false;", zone.to_pe_key(), site.to_pe_key()),
            format!("CREATE {} SET dbnum = {dbnum}, noun = 'PIPE', owner = {}, deleted = false;", pipe.to_pe_key(), zone.to_pe_key()),
            format!("CREATE {} SET dbnum = {dbnum}, noun = 'BRAN', owner = {}, deleted = false;", bran.to_pe_key(), pipe.to_pe_key()),
            format!("CREATE {} SET dbnum = {dbnum}, noun = 'ELBO', owner = {}, deleted = false;", elbo.to_pe_key(), bran.to_pe_key()),
        ];

        // 11 层（超过 fn::ancestor 9 跳上限）
        let mut prev = zone;
        let mut deep_nodes = Vec::new();
        for i in 1..=9u32 {
            let node = at(3, i);
            let noun = if i == 1 {
                "PIPE"
            } else if i == 9 {
                "ELBO"
            } else {
                "SUBS"
            };
            stmts.push(format!(
                "CREATE {} SET dbnum = {dbnum}, noun = '{noun}', owner = {}, deleted = false;",
                node.to_pe_key(),
                prev.to_pe_key()
            ));
            deep_nodes.push(node);
            prev = node;
        }
        let deep_leaf = *deep_nodes.last().unwrap();

        db.query(stmts.join("\n"))
            .await
            .expect("seed")
            .check()
            .expect("seed check");

        assert_eq!(
            indexed_ancestor_types_on(&db, RefnoEnum::from(elbo)).await,
            None,
            "未建索引前返回 None"
        );

        let mut resp = db
            .query(format!("RETURN fn::ancestor({}).noun;", elbo.to_pe_key()))
            .await
            .expect("fallback")
            .check()
            .expect("fallback check");
        let mut fallback_types: Vec<String> = resp.take(0).expect("take fallback");
        if fallback_types.last().map(String::as_str) == Some("WORL") {
            fallback_types.pop();
        }

        crate::data_interface::tree_idx::reconcile_dbnum_on(&db, dbnum)
            .await
            .expect("reconcile");
        let indexed_types = indexed_ancestor_types_on(&db, RefnoEnum::from(elbo))
            .await
            .expect("indexed");
        assert_eq!(indexed_types, fallback_types);
        assert_eq!(
            resolve_generic_type(indexed_types),
            resolve_generic_type(fallback_types)
        );

        let deep_types = indexed_ancestor_types_on(&db, RefnoEnum::from(deep_leaf))
            .await
            .expect("deep indexed");
        assert_eq!(deep_types.len(), 11, "11 层祖先链不被 9 跳截断");
        assert_eq!(deep_types.first().map(String::as_str), Some("ELBO"));
        assert_eq!(deep_types.last().map(String::as_str), Some("SITE"));
        assert_eq!(resolve_generic_type(deep_types), PdmsGenericType::PIPE);
    }
}
