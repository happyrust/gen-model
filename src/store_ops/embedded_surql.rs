//! 内置 SurrealDB 函数集与架构版本入口（统一委托 `aios_core::function`）。
//! 全部 `.surql` 权威脚本已收口至 `aios_core/resource/surreal/` 并在 `aios_core` 编译期嵌入，
//! 本仓不再重复保存 `resource/surreal/` 副本。初始化时同时校验必需函数/表并将架构版本号与
//! 内嵌变更日志写入统一的 `storage_version:current`（`changelog` 数组字段）。

use aios_surreal_compat::TakeSerde;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

pub use aios_core::function::{
    CURRENT_SCHEMA_VERSION, EMBEDDED_SURQL, REQUIRED_FUNCTIONS, REQUIRED_TABLES, RoomCodeVariant,
    SCHEMA_CHANGELOG, SchemaChangelogEntry, SchemaCheckReport, SchemaCheckStatus,
    SchemaInitOptions, SchemaMetaRecord, StoredSchemaChangelog, check_surreal_schema,
    check_surreal_schema_on, embedded_script, embedded_scripts_sha256, init_surreal_schema,
    init_surreal_schema_on, read_schema_changelog, read_schema_changelog_on, read_schema_meta_on,
    replay_room_code_variant_on,
};

/// 只安装正式 schema 的表声明，供只测试读写、不调用库函数的隔离用例使用。
#[cfg(test)]
pub(crate) async fn define_test_tables(db: &Surreal<Any>) {
    let tables = embedded_script("common.surql").expect("common schema")
        .lines().map(str::trim)
        .filter(|line| line.starts_with("DEFINE TABLE IF NOT EXISTS ") && line.ends_with(';'))
        .collect::<Vec<_>>().join("\n");
    assert!(!tables.is_empty(), "common.surql 应包含正式表声明");
    db.query(tables).await.expect("install common tables").check().expect("define tables");
    define_local_tables_on(db).await.expect("install local tables");
}

/// SurrealDB 4 读取未声明的表会失败。启动时在首次查询之前建立本仓管理的业务表。
pub(crate) async fn define_local_tables_on(db: &Surreal<Any>) -> anyhow::Result<()> {
    db.query(
        "DEFINE TABLE IF NOT EXISTS room_build SCHEMALESS;
         DEFINE TABLE IF NOT EXISTS room_member_epoch SCHEMALESS;
         DEFINE TABLE IF NOT EXISTS pbs_build SCHEMALESS;
         DEFINE TABLE IF NOT EXISTS pbs SCHEMALESS;
         DEFINE TABLE IF NOT EXISTS pbs_owner SCHEMALESS;
         DEFINE TABLE IF NOT EXISTS ref_rev SCHEMALESS;
         DEFINE TABLE IF NOT EXISTS data_face_signature SCHEMALESS;
         DEFINE TABLE IF NOT EXISTS read_through_cache SCHEMALESS;
         DEFINE TABLE IF NOT EXISTS read_through_commit SCHEMALESS;
         DEFINE TABLE IF NOT EXISTS cata_dependency_state SCHEMALESS;
         DEFINE TABLE IF NOT EXISTS cross_db_handoff SCHEMALESS;
         DEFINE TABLE IF NOT EXISTS geom_error SCHEMALESS;
         DEFINE TABLE IF NOT EXISTS parse_error SCHEMALESS;
         DEFINE TABLE IF NOT EXISTS cal_equi SCHEMALESS;
         DEFINE TABLE IF NOT EXISTS nearest_relate SCHEMALESS;"
    ).await?.check()?;
    Ok(())
}

/// 把内置函数集灌进指定库，写入架构版本与变更日志，并执行初始化校验。
pub async fn define_embedded_functions_on(db: &Surreal<Any>) -> anyhow::Result<()> {
    init_surreal_schema_on(db, &SchemaInitOptions::embedded_only(RoomCodeVariant::default_for_build())).await?;
    define_local_tables_on(db).await
}

/// [`define_embedded_functions_on`] 的进程主库（`SUL_DB`）入口。
pub async fn define_embedded_functions() -> anyhow::Result<()> {
    define_embedded_functions_on(&aios_core::SUL_DB).await
}

/// 按当前构建特性重放 `hd` 版 `fn::room_code`（`project_hd` 未启用时为空操作）。
pub async fn replay_hd_room_code_on(db: &Surreal<Any>) -> anyhow::Result<()> {
    aios_core::function::replay_hd_room_code_on(db).await
}

/// 内置灌入后核验：返回缺失的必需函数名列表。空即健康。
pub async fn missing_embedded_functions_on(db: &Surreal<Any>) -> anyhow::Result<Vec<String>> {
    Ok(check_surreal_schema_on(db, RoomCodeVariant::default_for_build()).await?.missing_functions)
}

/// [`missing_embedded_functions_on`] 的进程主库入口。
pub async fn missing_embedded_functions() -> anyhow::Result<Vec<String>> {
    missing_embedded_functions_on(&aios_core::SUL_DB).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `fn::room_code` 的返回值解成「首个房间码」。
    /// 契约是**数组**（消费方一律 `fn::room_code($pe)[0]`），rocksdb 引擎如约回
    /// `["1RX-R144"]`；但 mem 引擎会把 `RETURN [$x]` 的单元素数组扁平化成一个裸
    /// 字符串（2026-10-29 实测）。两种形状都接受，空/NONE 归一成 `None`。
    fn first_code(raw: &Option<serde_json::Value>) -> Option<String> {
        match raw {
            Some(serde_json::Value::Array(items)) => items
                .first().and_then(serde_json::Value::as_str).map(str::to_string),
            Some(serde_json::Value::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        }
    }

    #[tokio::test]
    async fn a_fresh_store_supports_first_reads_and_reinstall_preserves_rows() -> anyhow::Result<()> {
        let db = surrealdb::engine::any::connect("mem://").await?;
        db.use_ns("test").use_db("local_schema").await?;
        define_local_tables_on(&db).await?;
        db.query(
            "SELECT * FROM data_face_signature;
             SELECT * FROM read_through_cache;
             SELECT * FROM read_through_commit;
             SELECT * FROM cata_dependency_state;
             SELECT * FROM cross_db_handoff;
             SELECT * FROM geom_error;
             SELECT * FROM parse_error;
             SELECT * FROM cal_equi;
             SELECT * FROM nearest_relate;
             CREATE read_through_cache:7 SET cache_epoch = 11;"
        ).await?.check()?;
        define_local_tables_on(&db).await?;
        let mut rows = db.query("SELECT VALUE cache_epoch FROM ONLY read_through_cache:7;").await?.check()?;
        assert_eq!(rows.take::<Option<i64>>(0)?, Some(11));
        Ok(())
    }

    /// 权威 SurrealQL 脚本已统一收口至 `aios_core`，本仓根下不再重复维护 `resource/surreal/*.surql`。
    #[test]
    fn the_embedded_set_mirrors_the_resource_directory() {
        let local_surql: Vec<_> = std::fs::read_dir("resource/surreal")
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("surql"))
            .collect();
        assert!(
            local_surql.is_empty(),
            "gen-model 仓下不应再保留重复的 resource/surreal/*.surql，权威脚本统一放在 aios_core，发现: {local_surql:?}"
        );
        assert_eq!(EMBEDDED_SURQL.len(), 8);
        assert!(embedded_script("common.surql").is_some());
        assert!(embedded_script("gy_common.surql").is_some());
        assert_eq!(
            SCHEMA_CHANGELOG.last().map(|entry| entry.version),
            Some(CURRENT_SCHEMA_VERSION)
        );
    }

    /// 老运行环境的现场重演：库里已经站着一个旧语义的 `fn::room_code`（部署 exe
    /// （2）`fn::room_code` 被抬到当前语义——hd 构建读 `fn::room_relate_of` 的
    /// 排序边，hh 构建读 `fn::room_num_of`。
    #[tokio::test]
    async fn an_old_database_is_lifted_to_the_current_function_set() {
        use surrealdb::engine::any::connect;
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test").use_db("embedded_surql").await.expect("select fixture db");
        db.query("DEFINE FUNCTION fn::room_code($pe: record) { RETURN NONE; };")
            .await.expect("stale define reaches db").check().expect("stale room_code defined");
        define_embedded_functions_on(&db).await.expect("embedded load succeeds");
        let missing = missing_embedded_functions_on(&db).await.expect("marquee probe runs");
        assert!(missing.is_empty(), "内置灌入后仍缺: {missing:?}");
        let report = check_surreal_schema_on(&db, RoomCodeVariant::default_for_build()).await.expect("schema check runs");
        assert_eq!(report.status, SchemaCheckStatus::Ready, "{report:?}");
        assert_eq!(
            report.db_meta.as_ref().map(|m| m.version),
            Some(CURRENT_SCHEMA_VERSION)
        );
        let changelog = read_schema_changelog_on(&db).await.expect("read changelog");
        assert_eq!(changelog.len(), SCHEMA_CHANGELOG.len());
        let mut response = db.query("INFO FOR DB;").await.expect("info reaches db").check().expect("info statement");
        let info: Option<serde_json::Value> = response.take_serde(0).expect("decode info");
        let tables = info
            .as_ref()
            .and_then(|v| v.get("tables"))
            .and_then(serde_json::Value::as_object).expect("tables object");
        assert!(
            tables.contains_key(aios_core::model_storage::STORAGE_VERSION_TABLE),
            "INFO FOR DB 必须包含统一版本表 storage_version"
        );
        assert!(!tables.contains_key("surreal_schema_meta"), "旧表 surreal_schema_meta 必须已被清理");
        assert!(!tables.contains_key("surreal_schema_changelog"), "旧表 surreal_schema_changelog 必须已被清理");
        let room_code = info
            .as_ref()
            .and_then(|v| v.get("functions"))
            .and_then(|f| f.get("room_code"))
            .and_then(serde_json::Value::as_str).unwrap_or_default().to_string();
        assert!(!room_code.is_empty(), "room_code 在内置灌入后必须存在");
        // hd 版经 `fn::single_room_code` → `fn::room_relate_of` 取最强边；
        // hh 版直接读 `fn::room_num_of`，并带 `$uda_room` 标记。
        #[cfg(feature = "project_hd")]
        {
            assert!(
                room_code.contains("single_room_code"),
                "hd 版 room_code 必须经 fn::single_room_code 读 ADR-010 §5 的最强边，实际: {room_code}"
            );
            assert!(
                !room_code.contains("$uda_room"),
                "project_hd 构建的 room_code 不应是 hh 版（$uda_room 是 hh 独有标记），实际: {room_code}"
            );
        }
        #[cfg(not(feature = "project_hd"))]
        {
            assert!(room_code.contains("room_num_of"), "hh 版 room_code 必须经 fn::room_num_of，实际: {room_code}");
            assert!(room_code.contains("$uda_room"), "非 hd 构建的 room_code 应是 hh 版，实际: {room_code}");
        }
    }

    /// rs-server 起来时按目录序把磁盘脚本整套重灌，hh 排在 hd 后面，库里留下 hh 版 `fn::room_code`。
    /// hh 版的房间码不带厂房前缀（`R512` 对 `1RX-R512`），构件会全挂在不存在的父节点上。
    #[cfg(feature = "project_hd")]
    #[tokio::test]
    async fn replaying_hd_room_code_undoes_a_directory_order_reload() {
        use surrealdb::engine::any::connect;
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test").use_db("embedded_surql_replay_hd").await.expect("select fixture db");
        for (name, text) in EMBEDDED_SURQL {
            db.query(*text)
                .await
                .unwrap_or_else(|error| panic!("{name} 送达库: {error}"));
        }
        assert!(room_code_definition_on(&db).await.contains("$uda_room"), "按目录序整套灌完应是 hh 版（$uda_room 是 hh 独有标记）");
        replay_hd_room_code_on(&db).await.expect("replay reaches db");
        let room_code = room_code_definition_on(&db).await;
        assert!(room_code.contains("single_room_code") && !room_code.contains("$uda_room"), "重放之后应是 hd 版，实际: {room_code}");
    }

    async fn room_code_definition_on(db: &Surreal<Any>) -> String {
        let mut response = db.query("INFO FOR DB;").await.expect("info reaches db").check().expect("info statement");
        let info: Option<serde_json::Value> = response.take_serde(0).expect("decode info");
        info.as_ref()
            .and_then(|v| v.get("functions"))
            .and_then(|f| f.get("room_code"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string()
    }

    /// 主房间口径（Q2）：`fn::room_relate_of` 先比重叠体积占比，缺占比的老边排最后，
    /// 再比 `inside_count`——与 `room_membership_api::edge_cmp` 同序，材料表房号才和 API 一致。
    #[tokio::test]
    async fn room_relate_of_prefers_the_larger_overlap_fraction_and_puts_missing_fractions_last() {
        use surrealdb::engine::any::connect;
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test").use_db("embedded_surql_room_relate_of").await.expect("select fixture db");
        define_embedded_functions_on(&db).await.expect("embedded load succeeds");
        db.query(
            "CREATE pe:⟨9_1⟩ SET noun = 'PANE'; CREATE pe:⟨9_2⟩ SET noun = 'PANE'; CREATE pe:⟨9_3⟩ SET noun = 'PANE';
             CREATE pe:⟨9_10⟩ SET noun = 'TUBI'; CREATE pe:⟨9_11⟩ SET noun = 'TUBI';
             -- 9_10：八角全在内但只占 20%，对两角在内却占 70%，再加一条缺占比的老边。
             RELATE pe:⟨9_1⟩->room_relate->pe:⟨9_10⟩ SET room_num = 'R1', inside_count = 8, center_dist = 10.0, overlap_fraction = 0.2;
             RELATE pe:⟨9_2⟩->room_relate->pe:⟨9_10⟩ SET room_num = 'R2', inside_count = 2, center_dist = 90.0, overlap_fraction = 0.7;
             RELATE pe:⟨9_3⟩->room_relate->pe:⟨9_10⟩ SET room_num = 'R0', inside_count = 8, center_dist = 1.0;
             -- 9_11：贴面（占比 0）仍排在缺占比的老边前面。
             RELATE pe:⟨9_1⟩->room_relate->pe:⟨9_11⟩ SET room_num = 'R1', inside_count = 8, center_dist = 1.0;
             RELATE pe:⟨9_2⟩->room_relate->pe:⟨9_11⟩ SET room_num = 'R2', inside_count = 0, center_dist = 99.0, overlap_fraction = 0.0;",
        )
        .await.expect("fixture reaches db").check().expect("fixture statements");
        let mut response = db
            .query("RETURN fn::room_relate_of(pe:⟨9_10⟩).room_num; RETURN fn::room_relate_of(pe:⟨9_11⟩).room_num;")
            .await.expect("query reaches db").check().expect("room_relate_of runs");
        let first: Option<String> = response.take_serde(0).expect("decode 9_10");
        let second: Option<String> = response.take_serde(1).expect("decode 9_11");
        assert_eq!(first.as_deref(), Some("R2"), "占比 0.7 应压过 inside_count 8");
        assert_eq!(second.as_deref(), Some("R2"), "缺占比的老边应排在占比 0 之后");
    }

    /// hd 版 `fn::room_code` 对挂着 `room_relate` 边的构件必须回出「前缀-房间号」。
    /// 2026-09-16 rocksdb 真库上它对每个构件都回 NONE：函数体用 `{ $code = …; }` 给变量
    /// 2026-10-29 起 `fn::room_code` 统一返回**数组**（与 hh 版、与 core 的
    /// `fn::room_code(pe)[0]` 消费方式一致），所以这里按数组解码、取首个元素。
    #[cfg(feature = "project_hd")]
    #[tokio::test]
    async fn hd_room_code_returns_prefix_and_room_number_for_a_member_with_an_edge() {
        use surrealdb::engine::any::connect;
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test").use_db("embedded_surql_room_code").await.expect("select fixture db");
        define_embedded_functions_on(&db).await.expect("embedded load succeeds");
        db.query(
            "CREATE FLOOR:⟨2_72903⟩ SET TYPE = 'FLOOR';
             CREATE FLOOR:⟨2_72904⟩ SET TYPE = 'FLOOR';
             CREATE FLOOR:⟨2_72905⟩ SET TYPE = 'FLOOR';
             -- 房间码前缀取「面板属主名字的第一段」。层级与真库一致：
             -- 楼层面板(FLOOR) ← SBFR ← 房间面板(PANE)，边的 in 端是房间面板。
             -- 真库样例：room_relate:24381_34862_15516_10 的 in 是 pe:24381_34862（PANE，
             -- owner 是 SBFR pe:24381_34850），out 是构件 pe:15516_10。
             CREATE pe:⟨1_1440⟩ SET noun = 'FLOOR', name = '/1RX-RM01';
             CREATE pe:⟨1_1444⟩ SET noun = 'SBFR', name = '/1RX-RM01-R144-VOLU', owner = pe:⟨1_1440⟩;
             CREATE pe:⟨1_1445⟩ SET noun = 'PANE', name = '', owner = pe:⟨1_1444⟩;
             -- 房间面板：owner 指向 SBFR，single_room_code 会再上一层取楼名。
             CREATE pe:⟨2_72903⟩ SET noun = 'PANE', name = '', owner = pe:⟨1_1444⟩;
             CREATE pe:⟨2_72904⟩ SET noun = 'PANE', name = '', owner = pe:⟨1_1444⟩;
             -- 无房间边的对照件
             CREATE pe:⟨2_72905⟩ SET noun = 'TUBI', name = 'TUBI-1';
             -- 边的方向与真库一致：in = 面板，out = 构件。
             RELATE pe:⟨2_72903⟩->room_relate->pe:⟨1_1445⟩ SET room_num = 'R144', inside_count = 8, center_dist = 2960.4;
             RELATE pe:⟨2_72904⟩->room_relate->pe:⟨1_1445⟩ SET room_num = 'R0144', inside_count = 8, center_dist = 2960.4;",
        )
        .await.expect("fixture reaches db").check().expect("fixture rows created");

        // 构件侧取码：PANE 走 room_code 的 else 分支 → [fn::single_room_code($pe)]。
        // room_num asc 让 R0144 排前 → 归一化后两者都是 1RX-R144，结果确定。
        let mut response = db
            .query(
                "RETURN fn::room_code(pe:⟨1_1445⟩);
                 RETURN fn::single_room_code(pe:⟨1_1445⟩);
                 RETURN fn::room_code(pe:⟨2_72905⟩);",
            )
            .await.expect("room_code reaches db").check().expect("room_code statements");
        // mem 引擎会把 `RETURN [$x]` 的单元素数组扁平化成一个字符串，rocksdb 不会
        // （8009 真库上 `fn::room_code` 回 `["1RX-R144"]`）。两种形状都解，取首个元素。
        let raw: Option<serde_json::Value> = response.take_serde(0).expect("decode room code");
        let code = first_code(&raw);
        let single: Option<String> = response.take_serde(1).expect("decode single_room_code");
        let raw_none: Option<serde_json::Value> = response.take_serde(2).expect("decode member without edge");
        assert_eq!(code.as_deref(), Some("1RX-R144"), "房间码：面板属主名前缀 + 房间号（四字 R144 与五字 R0144 归一后同形），实际: {raw:?}");
        assert_eq!(single.as_deref(), Some("1RX-R144"), "五字房间号 R0144 → 去掉第二位；四字 R144 原样");
        assert_eq!(first_code(&raw_none), None, "没有 room_relate 边的构件仍回 NONE，实际: {raw_none:?}");
    }

    /// 跨两房构件：`room_code` / `get_room_number` 必须取 ADR-010 §5 的最强边
    /// （inside_count desc, center_dist asc, room_num asc），不是存储序首条。
    /// 真库 pe:15516_10 的两条边是 R301（inside 8 / center 1081.16）与
    #[tokio::test]
    async fn cross_room_member_takes_the_strongest_edge_not_the_first_stored() {
        use surrealdb::engine::any::connect;
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test").use_db("embedded_surql_cross_room").await.expect("select fixture db");
        define_embedded_functions_on(&db).await.expect("embedded load succeeds");
        db.query(
            "CREATE FLOOR:⟨9_1⟩ SET TYPE = 'FLOOR';
             CREATE FLOOR:⟨9_2⟩ SET TYPE = 'FLOOR';
             CREATE pe:⟨9_100⟩ SET noun = 'FLOOR', name = '/1RX-RM01';
             CREATE pe:⟨9_10⟩ SET noun = 'SBFR', name = '/1RX-RM01-R201-VOLU', owner = pe:⟨9_100⟩;
             CREATE pe:⟨9_20⟩ SET noun = 'SBFR', name = '/1RX-RM01-R301-VOLU', owner = pe:⟨9_100⟩;
             CREATE pe:⟨9_30⟩ SET noun = 'PANE', name = '', owner = pe:⟨9_10⟩;
             -- 两个房间面板（边的 in 端），owner 各指向对应的 SBFR：
             -- 前缀由 SBFR 的上一层楼名给出，房间号由边上的 room_num 给出。
             CREATE pe:⟨9_11⟩ SET noun = 'PANE', name = '', owner = pe:⟨9_10⟩;
             CREATE pe:⟨9_21⟩ SET noun = 'PANE', name = '', owner = pe:⟨9_20⟩;
             CREATE pe:⟨9_1⟩ SET noun = 'FLOOR', refno = FLOOR:⟨9_1⟩;
             CREATE pe:⟨9_2⟩ SET noun = 'FLOOR', refno = FLOOR:⟨9_2⟩;
             -- 先写弱边（center_dist 大），再写强边：存储序与强度相反
             -- 方向与真库一致：in = 面板，out = 构件。
             RELATE pe:⟨9_11⟩->room_relate->pe:⟨9_30⟩ SET room_num = 'R201', inside_count = 8, center_dist = 2053.8074;
             RELATE pe:⟨9_21⟩->room_relate->pe:⟨9_30⟩ SET room_num = 'R301', inside_count = 8, center_dist = 1081.1567;",
        )
        .await.expect("fixture reaches db").check().expect("fixture rows created");
        let mut response = db
            .query(
                "RETURN fn::room_relate_of(pe:⟨9_30⟩).room_num;
                 RETURN fn::room_num_of(pe:⟨9_30⟩);
                 RETURN fn::get_room_number(pe:⟨9_30⟩);
                 RETURN fn::room_code(pe:⟨9_30⟩);",
            )
            .await.expect("cross-room probes reach db").check().expect("cross-room probes execute");
        let strongest: Option<String> = response.take_serde(0).expect("decode strongest edge");
        let num: Option<String> = response.take_serde(1).expect("decode room_num_of");
        let number: Option<String> = response.take_serde(2).expect("decode get_room_number");
        let code_raw: Option<serde_json::Value> = response.take_serde(3).expect("decode room_code");
        assert_eq!(strongest.as_deref(), Some("R301"), "最强边 = center_dist 更小的 R301（inside_count 相同时比 center_dist）");
        assert_eq!(num.as_deref(), Some("R301"), "fn::room_num_of 走同一条边");
        assert_eq!(number.as_deref(), Some("R301"), "fn::get_room_number 必须走 fn::room_num_of，不能按存储序取首条");
        // `fn::room_code` 的返回形状随构建口径不同，两边都必须取到**同一条最强边**
        // - hd 版经 `fn::single_room_code` 读面板属主的名字，拼出 `1RX-R301`；
        // - hh 版直接读 `fn::room_num_of`（并带 `$uda_room` 标记），只回 `R301`。
        #[cfg(feature = "project_hd")]
        let expected_code = "1RX-R301";
        #[cfg(not(feature = "project_hd"))]
        let expected_code = "R301";
        assert_eq!(
            first_code(&code_raw).as_deref(),
            Some(expected_code),
            "fn::room_code 同样取最强边（口径期望 {expected_code}），实际: {code_raw:?}"
        );
    }

    /// 每件一票投给自己的最强边；同票依次比 inside_count 合计、center_dist 合计、房间码。
    #[cfg(feature = "project_hd")]
    #[tokio::test]
    async fn owners_take_the_room_most_members_vote_for() {
        use surrealdb::engine::any::connect;
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test").use_db("embedded_surql_room_vote").await.expect("select fixture db");
        define_embedded_functions_on(&db).await.expect("embedded load succeeds");
        let mut fixture = String::from(
            "CREATE pe:⟨5_100⟩ SET noun = 'FLOOR', name = '/1RX-RM01';
             CREATE pe:⟨5_10⟩ SET noun = 'SBFR', name = '/1RX-RM01-R201-VOLU', owner = pe:⟨5_100⟩;
             CREATE pe:⟨5_20⟩ SET noun = 'SBFR', name = '/1RX-RM01-R301-VOLU', owner = pe:⟨5_100⟩;
             CREATE pe:⟨5_30⟩ SET noun = 'SBFR', name = '/1RX-RM01-R401-VOLU', owner = pe:⟨5_100⟩;
             CREATE pe:⟨5_11⟩ SET noun = 'PANE', name = '', owner = pe:⟨5_10⟩;
             CREATE pe:⟨5_12⟩ SET noun = 'PANE', name = '', owner = pe:⟨5_10⟩;
             CREATE pe:⟨5_21⟩ SET noun = 'PANE', name = '', owner = pe:⟨5_20⟩;
             CREATE pe:⟨5_31⟩ SET noun = 'PANE', name = '', owner = pe:⟨5_30⟩;
             CREATE pe:⟨5_1000⟩ SET noun = 'EQUI', name = '/E1';
             CREATE pe:⟨5_2000⟩ SET noun = 'EQUI', name = '/E2';
             CREATE pe:⟨5_3000⟩ SET noun = 'STRU', name = '/S3';
             CREATE pe:⟨5_4000⟩ SET noun = 'REST', name = '/R4';
             CREATE pe:⟨5_5000⟩ SET noun = 'EQUI', name = '/E5';
             CREATE pe:⟨5_5100⟩ SET noun = 'SUBE', name = '/E5/SUB';
             RELATE pe:⟨5_5100⟩->pe_owner->pe:⟨5_5000⟩;
             CREATE pe:⟨5_6000⟩ SET noun = 'BRAN', name = '/P6/B1';
             CREATE pe:⟨5_7000⟩ SET noun = 'ZONE', name = '/Z7';
             CREATE pe:⟨5_7100⟩ SET noun = 'PIPE', name = '/P7';
             CREATE pe:⟨5_7110⟩ SET noun = 'BRAN', name = '/P7/B1';
             RELATE pe:⟨5_7100⟩->pe_owner->pe:⟨5_7000⟩;
             RELATE pe:⟨5_7110⟩->pe_owner->pe:⟨5_7100⟩;
             CREATE pe:⟨5_8000⟩ SET noun = 'SUPPO', name = '/H8';
             CREATE pe:⟨5_8100⟩ SET noun = 'FRMW', name = '/H8/F';
             CREATE pe:⟨5_8110⟩ SET noun = 'SBFR', name = '/H8/F/S';
             RELATE pe:⟨5_8100⟩->pe_owner->pe:⟨5_8000⟩;
             RELATE pe:⟨5_8110⟩->pe_owner->pe:⟨5_8100⟩;
             CREATE pe:⟨5_9000⟩ SET noun = 'EQUI', name = '/E9';
             CREATE pe:⟨5_9001⟩ SET noun = 'BOX', name = '';
             RELATE pe:⟨5_9001⟩->pe_owner->pe:⟨5_9000⟩;
             CREATE pe:⟨5_9500⟩ SET noun = 'EQUI', name = '/E95';\n",
        );
        // (属主, 成员, 面板, 房间号, inside_count, center_dist)
        let members: &[(&str, &str, &str, &str, u8, f32)] = &[
            ("5_1000", "5_1001", "5_21", "R301", 8, 10.0),
            ("5_1000", "5_1002", "5_11", "R201", 8, 900.0),
            ("5_1000", "5_1003", "5_11", "R201", 4, 950.0),
            // 同票比 inside_count 合计：R301(8) 胜 R201(6)。
            ("5_2000", "5_2001", "5_21", "R301", 8, 900.0),
            ("5_2000", "5_2002", "5_11", "R201", 6, 100.0),
            ("5_3000", "5_3001", "5_21", "R301", 8, 500.0),
            ("5_3000", "5_3002", "5_11", "R201", 8, 200.0),
            ("5_4000", "5_4001", "5_21", "R301", 8, 300.0),
            ("5_4000", "5_4002", "5_11", "R201", 8, 300.0),
            ("5_5000", "5_5001", "5_11", "R201", 8, 10.0),
            ("5_5100", "5_5101", "5_31", "R401", 8, 900.0),
            ("5_5100", "5_5102", "5_31", "R401", 8, 900.0),
            ("5_6000", "5_6001", "5_11", "R201", 8, 500.0),
            ("5_6000", "5_6002", "5_31", "R401", 8, 900.0),
            ("5_6000", "5_6003", "5_31", "R401", 8, 900.0),
            ("5_6000", "5_6004", "5_21", "R301", 8, 100.0),
            ("5_7110", "5_7111", "5_11", "R201", 8, 10.0),
            ("5_7110", "5_7112", "5_21", "R301", 8, 900.0),
            ("5_7110", "5_7113", "5_21", "R301", 8, 900.0),
            ("5_8110", "5_8111", "5_31", "R401", 8, 10.0),
            ("5_9500", "5_9501", "5_11", "R201", 4, 900.0),
            ("5_9500", "5_9502", "5_12", "R201", 4, 900.0),
            ("5_9500", "5_9503", "5_21", "R301", 8, 1.0),
        ];
        for (owner, member, panel, room_num, inside, dist) in members {
            fixture.push_str(&format!(
                "CREATE pe:⟨{member}⟩ SET noun = 'BOX', name = '';
                 RELATE pe:⟨{member}⟩->pe_owner->pe:⟨{owner}⟩;
                 RELATE pe:⟨{panel}⟩->room_relate->pe:⟨{member}⟩
                     SET room_num = '{room_num}', inside_count = {inside}, center_dist = {dist};\n"
            ));
        }
        db.query(fixture).await.expect("fixture reaches db").check().expect("fixture rows created");
        let owners = ["5_1000", "5_2000", "5_3000", "5_4000", "5_5000", "5_7000", "5_8000", "5_9000", "5_9500",];
        let sql = owners
            .iter()
            .map(|key| format!("RETURN fn::room_code(pe:⟨{key}⟩);"))
            .chain(std::iter::once("RETURN fn::room_code(pe:⟨5_6000⟩);".to_string()))
            .collect::<Vec<_>>()
            .join("\n");
        let mut response = db.query(sql).await.expect("room vote probes reach db").check().expect("room vote probes execute");
        let mut codes = Vec::new();
        for index in 0..owners.len() {
            let raw: Option<serde_json::Value> = response.take_serde(index).expect("decode room code");
            codes.push(first_code(&raw));
        }
        let bran: Vec<String> = response.take_serde(owners.len()).expect("decode bran room codes");
        let expected = [
            Some("1RX-R201"),
            Some("1RX-R301"),
            Some("1RX-R201"),
            Some("1RX-R201"),
            Some("1RX-R401"),
            Some("1RX-R301"),
            Some("1RX-R401"),
            None,
            Some("1RX-R201"),
        ];
        for ((owner, code), want) in owners.iter().zip(&codes).zip(expected) {
            assert_eq!(code.as_deref(), want, "pe:{owner} 的房间码");
        }
        assert_eq!(bran, vec!["1RX-R401", "1RX-R301", "1RX-R201"], "BRAN 的房间按名次排");
    }

    /// `fn::room_height` / `fn::room_top_height` 必须读到面板的 aabb 真值。
    /// 旧写法 `<-room_relate.in.id->inst_relate.aabb.d.mins[2]` 把 inst_relate 当成
    /// 从 pe 出去的边，而它是普通表（`inst_relate:⟨ref0_ref1⟩`），整条链恒 NONE：
    /// 真库上 `room_height(pe:15516_10)` 回 `[null]`，core 按 `Vec<f32>` 解码失败后
    #[tokio::test]
    async fn room_height_reads_the_panel_aabb_by_key() {
        use surrealdb::engine::any::connect;
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test").use_db("embedded_surql_room_height").await.expect("select fixture db");
        define_embedded_functions_on(&db).await.expect("embedded load succeeds");
        db.query(
            "DEFINE TABLE IF NOT EXISTS STRU SCHEMALESS;
             DEFINE TABLE IF NOT EXISTS TUBI SCHEMALESS;
             CREATE FLOOR:⟨8_1⟩ SET TYPE = 'FLOOR';
             CREATE pe:⟨8_1⟩ SET noun = 'FLOOR', refno = FLOOR:⟨8_1⟩;
             CREATE pe:⟨8_100⟩ SET noun = 'STRU', refno = STRU:⟨8_100⟩;
             CREATE pe:⟨8_200⟩ SET noun = 'TUBI', refno = TUBI:⟨8_200⟩;
             CREATE pe:⟨8_300⟩ SET noun = 'TUBI', refno = TUBI:⟨8_300⟩;
             CREATE inst_relate:⟨8_1⟩ SET in = pe:⟨8_1⟩,
                 aabb_d = { mins: [0.0, 0.0, -20.0], maxs: [6000.0, 4000.0, 2705.0] },
                 world_trans_d = { translation: [0.0, 0.0, 0.0] };
             CREATE inst_relate:⟨8_100⟩ SET in = pe:⟨8_100⟩,
                 aabb_d = { mins: [10.0, 10.0, 225.0], maxs: [20.0, 20.0, 300.0] },
                 world_trans_d = { translation: [-50.0, 0.0, 262.5] };
             RELATE pe:⟨8_1⟩->room_relate->pe:⟨8_100⟩ SET room_num = 'R301', inside_count = 8, center_dist = 1081.1567;",
        )
        .await.expect("fixture reaches db").check().expect("fixture rows created");
        let mut response = db
            .query(
                "RETURN fn::room_height(pe:⟨8_100⟩);
                 RETURN fn::room_top_height(pe:⟨8_100⟩);
                 RETURN fn::room_height(pe:⟨8_200⟩);
                 RETURN fn::get_world_pos(pe:⟨8_100⟩);
                 RETURN fn::get_world_pos(pe:⟨8_300⟩);",
            )
            .await.expect("geometry probes reach db").check().expect("geometry probes execute");
        let bottom: Vec<f32> = response.take_serde(0).expect("decode room_height");
        let top: Vec<f32> = response.take_serde(1).expect("decode room_top_height");
        let orphan: Vec<f32> = response.take_serde(2).expect("decode room_height without edge");
        let pos: Vec<Vec<f32>> = response.take_serde(3).expect("decode get_world_pos");
        let no_pos: Vec<Vec<f32>> = response.take_serde(4).expect("decode get_world_pos without geometry");
        assert_eq!(bottom, vec![-20.0], "底标高 = 面板 aabb_d.mins[2]");
        assert_eq!(top, vec![2705.0], "顶标高 = 面板 aabb_d.maxs[2]");
        assert!(orphan.is_empty(), "没有 room_relate 边的件回空数组（不能混 NONE，否则 Vec<f32> 解码整体失败）");
        assert_eq!(pos, vec![vec![-50.0, 0.0, 262.5]], "get_world_pos 按键读 world_trans_d，形状仍是 [[x,y,z]]");
        assert!(
            no_pos.is_empty() || no_pos == vec![Vec::<f32>::new()],
            "缺几何的件回 [[]]（与旧写法形状一致），不能回 NONE：{no_pos:?}"
        );
    }

    /// 跨两房构件的 `room_height` / `room_top_height` 必须是**确定性**顺序。
    /// 2026-10-30 真库实测：`pe:15516_104` 回 `[-280.0, -20.0]`，而同样落在这两间房的
    /// `pe:15516_15` / `pe:15516_4` 回 `[-20.0, -280.0]`。原因是旧实现用
    /// 第一次出现的顺序去重。消费方 `fn::room_height(id)[0]`（core
    /// `aios_mgr.rs:91` 的 `query_own_room_panel_elevations`）因此取到哪间房全凭运气；
    #[tokio::test]
    async fn multi_room_elevations_are_ordered_by_panel_not_by_storage() {
        use surrealdb::engine::any::connect;
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test").use_db("embedded_surql_multi_room_order").await.expect("select fixture db");
        define_embedded_functions_on(&db).await.expect("embedded load succeeds");

        // 两块面板：pe:⟨7_1⟩ 底 -20 / 顶 2705（低房间），pe:⟨7_2⟩ 底 -280 / 顶 3500。
        // 若 `fn::room_panels_of` 退化成按存储序，结果会是 [7_2, 7_1]。
        // 直接测 `fn::room_panels_of` 而不是 `room_height`：后者要先按
        // `$pe.refno.TYPE` 选分支，而 mem 引擎上 `CREATE` 出来的 `refno` 表记录
        // 读不到 `TYPE`（真库 rocksdb 上正常），会让测试落进 else 分支而测不到多值。
        // 排序逻辑本体在 room_panels_of 里，room_height/top_height 只是把它的输出
        // 各自映射一次，所以这里钉住 room_panels_of 就钉住了顺序契约。
        db.query(
            "CREATE pe:⟨7_1⟩ SET noun = 'PANE', name = '';
             CREATE pe:⟨7_2⟩ SET noun = 'PANE', name = '';
             CREATE pe:⟨7_301⟩ SET noun = 'TUBI', refno = TUBI:⟨7_301⟩;
             CREATE pe:⟨7_302⟩ SET noun = 'TUBI', refno = TUBI:⟨7_302⟩;
             CREATE inst_relate:⟨7_1⟩ SET in = pe:⟨7_1⟩,
                 aabb_d = { mins: [0.0, 0.0, -20.0], maxs: [6000.0, 4000.0, 2705.0] };
             CREATE inst_relate:⟨7_2⟩ SET in = pe:⟨7_2⟩,
                 aabb_d = { mins: [0.0, 0.0, -280.0], maxs: [6000.0, 4000.0, 3500.0] };
             -- 先写 id 大的面板（pe:7_2，高房间）挂到 7_302，再写 id 小的
             -- （pe:7_1，低房间）挂到 7_301
             RELATE pe:⟨7_2⟩->room_relate->pe:⟨7_302⟩ SET room_num = 'R201', inside_count = 8, center_dist = 2053.8074;
             RELATE pe:⟨7_1⟩->room_relate->pe:⟨7_301⟩ SET room_num = 'R301', inside_count = 8, center_dist = 1081.1567;",
        )
        .await.expect("fixture reaches db").check().expect("fixture rows created");

        let panels: Vec<surrealdb::types::RecordId> = db
            .query("RETURN fn::room_panels_of([pe:⟨7_301⟩, pe:⟨7_302⟩]);")
            .await.expect("panel ids reach db").check().expect("panel ids execute").take(0).expect("decode panel ids");
        assert_eq!(panels, ["7_1", "7_2"].map(|id| surrealdb::types::RecordId::new("pe", id)),
            "面板按记录 id 升序，与边的写入顺序无关（写入是 7_2 在前）");

        // 配对校验：把面板按 room_panels_of 的顺序映射成标高，bottom[i] 与 top[i]
        let mut response = db
            .query(
                "RETURN array::map(fn::room_panels_of([pe:⟨7_301⟩, pe:⟨7_302⟩]),
                    |$p| type::record('inst_relate', record::id($p)).aabb_d.mins[2]);
                 RETURN array::map(fn::room_panels_of([pe:⟨7_301⟩, pe:⟨7_302⟩]),
                    |$p| type::record('inst_relate', record::id($p)).aabb_d.maxs[2]);",
            )
            .await.expect("elevation probes reach db").check().expect("elevation probes execute");
        let bottom: Vec<f32> = response.take_serde(0).expect("decode bottom");
        let top: Vec<f32> = response.take_serde(1).expect("decode top");
        assert_eq!(bottom, vec![-20.0, -280.0], "底标高顺序跟随面板 id 序：7_1(-20) 在前，7_2(-280) 在后");
        assert_eq!(top, vec![2705.0, 3500.0], "顶标高与底标高同序，bottom[i] 与 top[i] 是同一块面板");
        for (i, (b, t)) in bottom.iter().zip(top.iter()).enumerate() {
            let clear = t - b;
            assert!(
                (clear - 2725.0).abs() < 0.01 || (clear - 3780.0).abs() < 0.01,
                "第 {i} 对净高 {clear} 不是任一房间的真实净高（2725 / 3780），说明 bottom 与 top 配错了面板"
            );
        }
    }

    /// 已删除构件（`pe.deleted = true`）的 `room_relate` 边不算房间归属。
    /// 2026-10-30 真库实测：库里 164 行 `deleted = true`，其中 196 条 `room_relate`
    /// 边的 `out` 端就是这些已删件（BEND 44 / FTUB 152），且它们都没有 `inst_relate`
    /// 几何。旧 `fn::room_relate_of` 不过滤 `deleted`，这些边会以「房间成员」身份被
    /// 读到，成员数虚高、标高取不到。过滤条件写成 `out.deleted != true` 而不是
    /// `!out.deleted`：大量老边的 `deleted` 是 NONE，`!NONE` 在 mem 引擎上不是 true。
    #[tokio::test]
    async fn deleted_members_do_not_count_as_room_occupancy() {
        use surrealdb::engine::any::connect;
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test").use_db("embedded_surql_deleted_member").await.expect("select fixture db");
        define_embedded_functions_on(&db).await.expect("embedded load succeeds");
        db.query(
            "CREATE pe:⟨6_1⟩ SET noun = 'PANE', name = '';
             -- 活件：只有 deleted = false 的老记录形态（真库里多数行就是 false）
             CREATE pe:⟨6_100⟩ SET noun = 'TUBI', refno = TUBI:⟨6_100⟩, deleted = false;
             -- 已删件：deleted = true，且没有 inst_relate 几何
             CREATE pe:⟨6_200⟩ SET noun = 'BEND', refno = BEND:⟨6_200⟩, deleted = true;
             -- 老边形态：deleted 字段压根不存在（NONE）
             CREATE pe:⟨6_300⟩ SET noun = 'TUBI', refno = TUBI:⟨6_300⟩;
             RELATE pe:⟨6_1⟩->room_relate->pe:⟨6_100⟩ SET room_num = 'R301', inside_count = 8, center_dist = 1081.1567;
             RELATE pe:⟨6_1⟩->room_relate->pe:⟨6_200⟩ SET room_num = 'R301', inside_count = 8, center_dist = 1100.0;
             RELATE pe:⟨6_1⟩->room_relate->pe:⟨6_300⟩ SET room_num = 'R301', inside_count = 8, center_dist = 1120.0;",
        )
        .await.expect("fixture reaches db").check().expect("fixture rows created");
        let mut response = db
            .query(
                "RETURN fn::room_relate_of(pe:⟨6_100⟩).room_num;
                 RETURN fn::room_relate_of(pe:⟨6_200⟩);
                 RETURN fn::room_num_of(pe:⟨6_200⟩);
                 RETURN fn::room_relate_of(pe:⟨6_300⟩).room_num;",
            )
            .await.expect("deleted probes reach db").check().expect("deleted probes execute");
        let alive: Option<String> = response.take_serde(0).expect("decode alive member");
        let deleted_edge: Option<serde_json::Value> = response.take_serde(1).expect("decode deleted edge");
        let deleted_num: Option<String> = response.take_serde(2).expect("decode deleted room_num");
        let legacy: Option<String> = response.take_serde(3).expect("decode legacy member");
        assert_eq!(alive.as_deref(), Some("R301"), "活件照常取到房间");
        assert!(deleted_edge.is_none(), "已删件（deleted = true）不再有房间归属，实际: {deleted_edge:?}");
        assert!(deleted_num.is_none(), "已删件的 room_num_of 也必须是 NONE，实际: {deleted_num:?}");
        assert_eq!(legacy.as_deref(), Some("R301"), "deleted 字段为 NONE 的老记录不能被一起滤掉（`!deleted` 会误杀）");
    }

    /// (a) 当房间库（如 7997）尚未执行属性与模型入库（`pe` 无面板/FRMW 行、`inst_relate` 无面板行）时，
    ///     仅凭常驻模型同步的 `room_panel_anchor` + 构件库（如 8000）的 `room_relate`，
    ///     `fn::room_code`、`fn::room_height`、`fn::room_top_height` 即可返回准确的房间码与标高；
    /// (b) 一旦 7997 完成入库（包含 `0.0` 标高的 `inst_relate` 以及 `/BPENCODEID` UDA 覆盖），
    ///     实时 `pe` 与 `inst_relate` 完全优先于锚点回退。
    #[cfg(feature = "project_hd")]
    #[tokio::test]
    async fn uninitialized_room_library_falls_back_to_panel_anchor_and_yields_to_live_pe_when_loaded()
    {
        use crate::room::anchor_sync::sync_room_anchors_on;
        use crate::room::model::room_panel_map_from_groups;
        use crate::room::resident::{ MeshCache, ResidentForm, ResidentManifest, ResidentRoomModel, };
        use crate::room::topology::RoomGroup;
        use aios_core::{GeomInstQuery, ModelHashInst, RefnoEnum};
        use bevy_transform::components::Transform;
        use parry3d::bounding_volume::Aabb;
        use parry3d::math::Point;
        use std::sync::Arc;
        use surrealdb::engine::any::connect;
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test").use_db("embedded_surql_anchor_fallback").await.expect("select fixture db");
        define_embedded_functions_on(&db).await.expect("embedded load succeeds");
        let room = RefnoEnum::from("24381_100");
        let panel = RefnoEnum::from("24381_101");
        let panel_no_geom = RefnoEnum::from("24381_102");
        let groups = vec![RoomGroup { room, name: "/1RX-RM01-R144-VOLU".into(), panels: vec![panel, panel_no_geom], }];
        let map = room_panel_map_from_groups(
            vec![(room, "R144".to_string(), vec![panel, panel_no_geom])],
            |_| true,
        );
        let model = ResidentRoomModel::assemble(
            ResidentManifest { form: ResidentForm::Published, key: "k-anchor".into(), },
            groups,
            map,
            vec![GeomInstQuery {
                refno: panel,
                old_refno: None,
                owner: room,
                world_aabb: Aabb::new(Point::new(0.0, 0.0, -20.0), Point::new(5000.0, 4000.0, 2705.0)),
                world_trans: Transform::IDENTITY,
                insts: vec![ModelHashInst { geo_hash: "box".into(), transform: Transform::IDENTITY,..Default::default() }],
                has_neg: false,
                generic: "PANE".into(),
                pts: None,
                date: None,
            }],
            Arc::new(MeshCache::default()),
        );
        sync_room_anchors_on(&db, &model).await.expect("sync anchors");

        // (a) 7997 (24381_*) 在 `pe` 与 `inst_relate` 中均 0 行；只写入 8000 (24384_*) 构件及 `room_relate`。
        db.query(
            "CREATE pe:⟨24384_500⟩ SET dbnum = 8000, noun = 'TUBI', name = '/8000-T1';
             CREATE pe:⟨24384_600⟩ SET dbnum = 8000, noun = 'EQUI', name = '/8000-E1';
             CREATE pe:⟨24384_601⟩ SET dbnum = 8000, noun = 'BOX', name = '';
             RELATE pe:⟨24384_601⟩->pe_owner->pe:⟨24384_600⟩;
             CREATE pe:⟨24384_700⟩ SET dbnum = 8000, noun = 'TUBI', name = '/8000-T2';
             RELATE pe:⟨24381_101⟩->room_relate->pe:⟨24384_500⟩
                 SET room_num = 'R144', inside_count = 8, center_dist = 120.0;
             RELATE pe:⟨24381_101⟩->room_relate->pe:⟨24384_601⟩
                 SET room_num = 'R144', inside_count = 8, center_dist = 80.0;
             RELATE pe:⟨24381_102⟩->room_relate->pe:⟨24384_700⟩
                 SET room_num = 'R144', inside_count = 8, center_dist = 90.0;",
        )
        .await.expect("8000 fixture transport").check().expect("8000 fixture statements");
        let mut phase_a = db
            .query(
                "RETURN fn::room_code(pe:⟨24384_500⟩);
                 RETURN fn::room_code(pe:⟨24384_600⟩);
                 RETURN fn::room_height(pe:⟨24384_500⟩);
                 RETURN fn::room_top_height(pe:⟨24384_500⟩);
                 RETURN fn::room_height(pe:⟨24384_700⟩);",
            )
            .await.expect("phase a probes reach db").check().expect("phase a probes execute");
        let leaf_code: Option<serde_json::Value> = phase_a.take_serde(0).unwrap();
        let equi_code: Option<serde_json::Value> = phase_a.take_serde(1).unwrap();
        let bottom: Vec<f32> = phase_a.take_serde(2).unwrap();
        let top: Vec<f32> = phase_a.take_serde(3).unwrap();
        let missing_geom_bottom: Vec<f32> = phase_a.take_serde(4).unwrap();
        assert_eq!(first_code(&leaf_code).as_deref(), Some("1RX-R144"));
        assert_eq!(first_code(&equi_code).as_deref(), Some("1RX-R144"));
        assert_eq!(bottom, vec![-20.0]);
        assert_eq!(top, vec![2705.0]);
        assert!(missing_geom_bottom.is_empty(), "无几何面板的 NONE 必须被滤掉，保证 Vec<f32> 解码成功");

        // (b1) 7997 入库：实时 `pe` 名称与 `inst_relate`（刻意测 0.0 底标高不被 `??` 误当空值跳过）优先于锚点。
        db.query(
            "CREATE pe:⟨24381_100⟩ SET dbnum = 7997, noun = 'FRMW', name = '/2AB-RM01-R144-VOLU';
             CREATE pe:⟨24381_101⟩ SET dbnum = 7997, noun = 'PANE', name = '', owner = pe:⟨24381_100⟩;
             CREATE inst_relate:⟨24381_101⟩ SET in = pe:⟨24381_101⟩, dbnum = 7997,
                 aabb_d = { mins: [0.0, 0.0, 0.0], maxs: [5000.0, 4000.0, 3100.0] };",
        )
        .await.expect("7997 live rows transport").check().expect("7997 live rows statements");
        let mut phase_b1 = db
            .query(
                "RETURN fn::room_code(pe:⟨24384_500⟩);
                 RETURN fn::room_height(pe:⟨24384_500⟩);
                 RETURN fn::room_top_height(pe:⟨24384_500⟩);",
            )
            .await.unwrap().check().unwrap();
        let live_code: Option<serde_json::Value> = phase_b1.take_serde(0).unwrap();
        let live_bottom: Vec<f32> = phase_b1.take_serde(1).unwrap();
        let live_top: Vec<f32> = phase_b1.take_serde(2).unwrap();
        assert_eq!(first_code(&live_code).as_deref(), Some("2AB-R144"), "7997 入库后实时 pe 属主名优先于 room_panel_anchor");
        assert_eq!(live_bottom, vec![0.0], "7997 入库后 inst_relate 的 0.0 标高优先于锚点的 -20.0");
        assert_eq!(live_top, vec![3100.0]);

        // (b2) 7997 FRMW 挂 `/BPENCODEID` UDA 时，UDA 完全优先。
        db.query(
            "CREATE UDA:⟨bpencodeid⟩ SET NAME = '/BPENCODEID', UHIDE = false;
             CREATE ATT_UDA:⟨24381_100⟩ SET udas = [{ u: UDA:⟨bpencodeid⟩, v: { UTEXT: 'UDA-R999' } }];",
        )
        .await.unwrap().check().unwrap();
        let mut phase_b2 = db.query("RETURN fn::room_code(pe:⟨24384_500⟩);").await.unwrap().check().unwrap();
        let uda_code: Option<serde_json::Value> = phase_b2.take_serde(0).unwrap();
        assert_eq!(first_code(&uda_code).as_deref(), Some("UDA-R999"), "/BPENCODEID UDA 优先于属主名与锚点");
    }
}
