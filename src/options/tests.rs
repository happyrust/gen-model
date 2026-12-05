use super::*;

#[test]
fn explicit_e3d_version_is_read_from_the_selected_toml() {
    let (_dir, path) = write_probe_config("custom.toml", "e3d_version = \"e3d210\"\n");
    let fields = read_ext_fields(Some(path.into())).unwrap();
    assert_eq!(fields.e3d_version.as_deref(), Some("e3d210"));
    let (_dir, path) = write_probe_config("missing-key.toml", "startup_autorun = false\n");
    assert!(
        read_ext_fields(Some(path.into()))
            .unwrap()
            .e3d_version
            .is_none()
    );
    let (_dir, path) = write_probe_config("bad.toml", "e3d_version = []\n");
    assert!(read_ext_fields(Some(path.into())).is_err());
}

#[test]
fn data_batch_worker_limit_defaults_and_clamps_to_supported_range() {
    assert_eq!(effective_data_batch_workers(None), 1);
    assert_eq!(effective_data_batch_workers(Some(0)), 1);
    assert_eq!(effective_data_batch_workers(Some(4)), 4);
    assert_eq!(effective_data_batch_workers(Some(32)), 8);
}

/// `AIOS_STARTUP_CAL_EQUIP` 缺省必须是**开**——这两张表此前因为调用被误删
/// （`a8c0f9cb7`）一直是空的，缺省关掉的话新库永远补不上。
///
/// 这里只钉 `parse_bool_flag` 的解析口径，不去改进程环境（`set_var` 在
/// 2024 edition 是数据竞争，同 [`AutoInitializeNewDbnumsOverride`] 的理由）。
#[test]
fn startup_cal_equip_flag_parses_the_documented_spellings() {
    for on in ["1", "true", "TRUE", "yes", "on", " on "] {
        assert_eq!(parse_bool_flag(on), Some(true), "{on} 该被认成开");
    }
    for off in ["0", "false", "FALSE", "no", "off", " off "] {
        assert_eq!(parse_bool_flag(off), Some(false), "{off} 该被认成关");
    }
    for junk in ["", "2", "maybe", "enable"] {
        assert_eq!(parse_bool_flag(junk), None, "{junk} 该被当成没设");
    }
}

#[test]
fn model_concurrency_mode_defaults_to_adaptive_and_legacy_is_explicit() {
    assert_eq!(
        effective_model_concurrency_mode(None),
        ModelConcurrencyMode::Adaptive
    );
    assert_eq!(
        effective_model_concurrency_mode(Some("legacy")),
        ModelConcurrencyMode::Legacy
    );
    assert_eq!(
        effective_model_concurrency_mode(Some(" bounded ")),
        ModelConcurrencyMode::Bounded
    );
    assert_eq!(
        effective_model_concurrency_mode(Some("unknown")),
        ModelConcurrencyMode::Adaptive
    );
}

#[test]
fn file_identity_conflicts_are_record_only_by_default() {
    assert!(!effective_block_file_identity_conflicts(None));
    assert!(!effective_block_file_identity_conflicts(Some(false)));
    assert!(effective_block_file_identity_conflicts(Some(true)));
}

/// 缺配置就是「全范围」：这个字段的形状与坑过人的 `manual_db_nums` 一样，
/// 一旦默认值不是空表，服务看起来一切正常，只是永远不处理别的库。
#[test]
fn a_missing_watch_dbnum_list_narrows_nothing() {
    assert!(normalise_watch_dbnums(None).is_empty());
    assert!(normalise_watch_dbnums(Some(&[])).is_empty());
}

/// 写重了不算配置错误，但回执里的名单不该看着像两个库。
#[test]
fn a_configured_watch_dbnum_list_is_deduplicated_in_order() {
    assert_eq!(
        normalise_watch_dbnums(Some(&[8000, 7998, 8000])),
        vec![8000, 7998]
    );
}

/// 补充成员缺省即空表、不出声；写了就去重保序，并且启动时必须出声。
#[test]
fn extra_element_dbnums_default_to_nothing_and_speak_when_set() {
    assert!(extra_element_dbnums_notice(None).is_none());
    assert!(extra_element_dbnums_notice(Some(&[])).is_none());
    let notice =
        extra_element_dbnums_notice(Some(&[251095, 251137, 251095])).expect("非空名单必须出声");
    assert!(notice.contains("补充成员生效"), "{notice}");
    assert!(notice.contains("251095,251137"), "{notice}");
    assert!(notice.contains("2 个"), "{notice}");
}

/// 补充成员走扩展表反序列化：键名就是字段名。
#[test]
fn extra_element_dbnums_deserialize_from_the_config_key() {
    let fields: DbOptionExtFields =
        toml::from_str("extra_element_dbnums = [251095, 251137]").expect("合法配置");
    assert_eq!(
        fields.extra_element_dbnums.as_deref(),
        Some(&[251095, 251137][..])
    );
}

#[test]
fn rvm_check_section_deserializes_without_credentials() {
    let fields: DbOptionExtFields = toml::from_str(
        r#"
        [rvm_check]
        gen_ams_exe = "D:/tools/gen_ams.exe"
        e3d_launcher = "D:/tools/run.bat"
        timeout_secs = 90
        "#,
    )
    .expect("旧配置里留着的 gen_ams_exe 照样读得动");
    let section = fields.rvm_check.expect("rvm_check");
    assert_eq!(section.e3d_launcher.as_deref(), Some("D:/tools/run.bat"));
    assert_eq!(section.timeout_secs, Some(90));
    assert_eq!(section.work_dir, None);
}

/// ADR-023：缺配置按自动执行；显式 false 仍保留冷启动检查能力。
#[test]
fn startup_autorun_is_on_unless_someone_turns_it_off() {
    assert!(effective_startup_autorun(None, None));
    assert!(!effective_startup_autorun(Some(false), None));
    assert!(effective_startup_autorun(Some(true), None));
}

/// 缺省自动入队；要拦下新库得**显式**说 false（配置键或环境变量），
/// 而且认不出的环境变量值按「没设」处理，不许静默变成关。
#[test]
fn new_dbnum_initialization_is_automatic_unless_explicitly_refused() {
    assert!(effective_auto_initialize_new_dbnums(None, None));
    assert!(effective_auto_initialize_new_dbnums(None, Some("typo")));
    assert!(!effective_auto_initialize_new_dbnums(Some(false), None));
    assert!(!effective_auto_initialize_new_dbnums(None, Some("off")));
    assert!(effective_auto_initialize_new_dbnums(Some(true), None));
    assert!(effective_auto_initialize_new_dbnums(
        Some(false),
        Some("on")
    ));
    assert!(!effective_auto_initialize_new_dbnums(
        Some(true),
        Some("off")
    ));
    let fields: DbOptionExtFields =
        toml::from_str("auto_initialize_new_dbnums = true").unwrap();
    assert_eq!(fields.auto_initialize_new_dbnums, Some(true));
}

/// Spec 041：缺省关；配置键能开；环境变量两个方向都压过配置；认不出的环境变量值按没设。
#[test]
fn node_generate_data_ingest_is_off_unless_configured() {
    assert!(!effective_node_generate_data_ingest(None, None));
    assert!(!effective_node_generate_data_ingest(None, Some("typo")));
    assert!(effective_node_generate_data_ingest(Some(true), None));
    assert!(effective_node_generate_data_ingest(
        Some(true),
        Some("typo")
    ));
    assert!(effective_node_generate_data_ingest(None, Some("on")));
    assert!(effective_node_generate_data_ingest(
        Some(false),
        Some("true")
    ));
    assert!(!effective_node_generate_data_ingest(
        Some(true),
        Some("off")
    ));
    let fields: DbOptionExtFields = toml::from_str("node_generate_data_ingest = true").unwrap();
    assert_eq!(fields.node_generate_data_ingest, Some(true));
    assert_eq!(DbOptionExtFields::default().node_generate_data_ingest, None);
}

#[test]
fn node_generate_data_ingest_override_pins_both_directions() {
    {
        let _on = NodeGenerateDataIngestOverride::set(true);
        assert!(node_generate_data_ingest());
    }
    let _off = NodeGenerateDataIngestOverride::set(false);
    assert!(!node_generate_data_ingest());
}

/// 环境变量压过配置，两个方向都要能压——只认「设了就是开」的话，配置里
/// 写死 `true` 的部署就没有一次性冷启动的办法了。
#[test]
fn the_startup_autorun_env_override_wins_in_both_directions() {
    assert!(effective_startup_autorun(Some(false), Some("1")));
    assert!(effective_startup_autorun(None, Some("TRUE")));
    assert!(!effective_startup_autorun(Some(true), Some("off")));
    assert!(!effective_startup_autorun(Some(true), Some(" no ")));
}

/// 认不出的值退回配置值，而不是当成开或关：`AIOS_STARTUP_AUTORUN=ture`
/// 这种拼错要么被当成开（悄悄自动跑起来）、要么被当成关（悄悄什么都不干），
/// 两种静默都比「按配置来」坏。
#[test]
fn an_unrecognised_env_value_falls_back_to_the_configured_value() {
    assert!(effective_startup_autorun(Some(true), Some("ture")));
    assert!(!effective_startup_autorun(Some(false), Some("ture")));
    assert!(effective_startup_autorun(None, Some("")));
}

/// 2026-09-08（refactor plan S4 / Q24）：数据面只剩 direct 一条读路由。`direct` 与不设
/// 同义；`db` 不再是一档形态，与拼错的值同一待遇——认不出。
#[test]
fn direct_is_the_only_read_route_and_db_is_no_longer_recognised() {
    assert_eq!(parse_data_read_mode(None), None);
    assert_eq!(parse_data_read_mode(Some("direct")), Some(()));
    assert_eq!(parse_data_read_mode(Some(" DIRECT ")), Some(()));
    assert_eq!(parse_data_read_mode(Some("db")), None);
    assert_eq!(parse_data_read_mode(Some(" Db ")), None);
    assert_eq!(parse_data_read_mode(Some("")), None);
    assert_eq!(parse_data_read_mode(Some("dierct")), None);
}

/// 认不出的读模式值走默认但必须出声；没设、设 `direct`、设成空白都不吵。`db` 要出声，
/// 且那句话得说清「已退役、照常 direct、去掉变量」——写着它的部署不能以为自己回到了 legacy。
#[test]
fn an_unrecognised_read_mode_value_is_announced_not_swallowed() {
    assert_eq!(data_read_mode_notice_for(None), None);
    assert_eq!(data_read_mode_notice_for(Some("direct")), None);
    assert_eq!(data_read_mode_notice_for(Some("  ")), None);
    let notice = data_read_mode_notice_for(Some("dierct")).expect("拼错要出声");
    assert!(
        notice.contains("dierct") && notice.contains("direct") && !notice.contains("=db"),
        "{notice}"
    );
    let retired = data_read_mode_notice_for(Some(" Db ")).expect("退役的值要出声");
    assert!(
        retired.contains("退役") && retired.contains("direct") && retired.contains("去掉"),
        "{retired}"
    );
}

/// 三段增量缺配置都保持历史行为；显式关闭必须生效。
#[test]
fn data_and_model_incremental_are_on_unless_explicitly_disabled() {
    assert!(effective_incremental_stage(None, None));
    assert!(!effective_incremental_stage(Some(false), None));
    assert!(effective_incremental_stage(Some(true), None));
}

/// 数据与模型使用同一套严格布尔覆盖规则：双向可压，拼错回落配置。
#[test]
fn data_and_model_incremental_env_overrides_are_strict_and_bidirectional() {
    assert!(effective_incremental_stage(Some(false), Some("on")));
    assert!(!effective_incremental_stage(Some(true), Some("0")));
    assert!(effective_incremental_stage(None, Some("yes")));
    assert!(effective_incremental_stage(Some(true), Some("ture")));
    assert!(!effective_incremental_stage(Some(false), Some("ture")));
    assert!(effective_incremental_stage(None, Some("ture")));
}

fn owned(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

/// 缺配置就是「不限类型」：这个键收窄的是模型消费，一旦默认值不是空表，
/// 服务看起来一切正常，只是某些类型的模型永远不更新。显式空表同样是不限定。
#[test]
fn a_missing_model_type_list_narrows_nothing() {
    assert_eq!(
        effective_model_incremental_types(None, None),
        (vec![], false)
    );
    assert_eq!(
        effective_model_incremental_types(Some(&[]), None),
        (vec![], false)
    );
    assert_eq!(
        effective_model_incremental_types(Some(&owned(&["", "  "])), None),
        (vec![], false)
    );
}

/// 配置里的名单 trim + 大写 + 去重、保序：`bran` 与 `BRAN` 是同一个意图。
#[test]
fn a_configured_model_type_list_is_normalised_in_order() {
    assert_eq!(
        effective_model_incremental_types(Some(&owned(&[" bran ", "EQUI", "Bran", ""])), None),
        (owned(&["BRAN", "EQUI"]), false)
    );
}

/// 环境变量非空时压过配置（逗号分隔、允许空白）并自报来源；空白的环境变量当没设，
/// 既不清空配置名单，也不被当成「什么都不放行」。
#[test]
fn the_model_type_env_override_wins_only_when_it_names_something() {
    assert_eq!(
        effective_model_incremental_types(Some(&owned(&["BRAN"])), Some(" hang , suppo ")),
        (owned(&["HANG", "SUPPO"]), true)
    );
    assert_eq!(
        effective_model_incremental_types(None, Some("EQUI,EQUI")),
        (owned(&["EQUI"]), true)
    );
    assert_eq!(
        effective_model_incremental_types(Some(&owned(&["BRAN"])), Some("")),
        (owned(&["BRAN"]), false)
    );
    assert_eq!(
        effective_model_incremental_types(Some(&owned(&["BRAN"])), Some(" , ")),
        (owned(&["BRAN"]), false)
    );
}

/// **默认是 `rocksdb`**（ADR-083 D6，2026-09-18 当日把 ADR-074 D3 的 `mem` 翻过来）：环境变量
/// 没设、空白、或拼错，一律落到落盘那一档。
///
/// 翻的理由是两种漏法的代价不对等，不是哪一档更常用：兜底 `mem` 时服务照常起、模型照常对，
/// 只有属性行一直不进库、校审域整域 503——2026-09-18 现场为此查了半天；兜底 `rocksdb` 时
/// 地址上没库就当场 `SurrealDB 连接失败` 退出，一眼就知道漏了什么。默认要落在会喊的那一侧。
/// 「解压即跑」改由 `Start-AMS.ps1` 显式回填 `AIOS_STORE_MODE=mem` 保住（ADR-083 D5），
/// 不再靠这个默认兜着。
#[test]
fn the_default_store_mode_is_rocksdb() {
    assert_eq!(effective_store_mode(None, None), StoreMode::RocksDb);
    assert_eq!(effective_store_mode(Some(""), None), StoreMode::RocksDb);
    assert_eq!(
        effective_store_mode(Some("   "), Some("  ")),
        StoreMode::RocksDb
    );
    assert_eq!(
        effective_store_mode(Some("mem"), None),
        StoreMode::Mem,
        "内存档仍然可显式选择——它只是不再是漏设时的那一档"
    );
}

#[test]
fn model_cache_policy_is_an_incremental_overlay_and_rejects_database_backfill() {
    assert_eq!(parse_model_cache_mode(None), None);
    assert_eq!(
        parse_model_cache_mode(Some(" memory_first ")),
        Some(ModelCacheMode::IncrementalOverlay)
    );
    assert_eq!(parse_model_cache_mode(Some("DATABASE-FIRST")), None);
    assert_eq!(
        parse_model_cache_mode(Some("write-behind")),
        Some(ModelCacheMode::IncrementalOverlay)
    );
    assert_eq!(
        ModelCacheMode::IncrementalOverlay.as_str(),
        "incremental-overlay"
    );
}

/// 三层裁决（ADR-083 修订，2026-10）：**环境变量 > 配置文件 `store_mode` > 默认**。
/// 环境变量是启动命令那一层的显式覆盖——开发隔离与运维 pin 都走它；配置文件里
/// 是配置向导第②步落盘的用户选择，环境变量没说（或认不出）时按它跑。
/// 下划线与大小写都认（`ROCKSDB` 是环境变量里最自然的写法）。
#[test]
fn the_store_mode_layers_are_env_then_file_then_default() {
    // 环境变量压过文件——包括两边是相反档。
    assert_eq!(
        effective_store_mode(Some("ROCKSDB"), Some("mem")),
        StoreMode::RocksDb
    );
    assert_eq!(
        effective_store_mode(Some(" Mem "), Some("rocksdb")),
        StoreMode::Mem
    );
    // 环境变量没说，或说了但认不出：文件那一层说了算（向导持久化的选择）。
    assert_eq!(effective_store_mode(None, Some("mem")), StoreMode::Mem);
    assert_eq!(
        effective_store_mode(Some("mem_"), Some("mem")),
        StoreMode::Mem
    );
    assert_eq!(
        effective_store_mode(None, Some("external")),
        StoreMode::RocksDb,
        "退役别名在文件里同样认"
    );
    // 两边都认不出 → 默认。
    assert_eq!(
        effective_store_mode(Some("mem_"), Some("bad")),
        StoreMode::RocksDb
    );
}

/// 拼错的值当没设 —— 但必须出声。静默换掉持久层介质是本仓最贵的那类沉默：
/// 一个 `memm` 的错字会让部署以为自己在内存形态，实际连着昨天那台落盘库。
#[test]
fn an_unrecognised_store_mode_is_ignored_but_never_silent() {
    assert_eq!(effective_store_mode(Some("memm"), None), StoreMode::RocksDb);
    assert_eq!(
        effective_store_mode(Some("memm"), Some("mem")),
        StoreMode::Mem,
        "环境变量认不出时落给文件那一层，不是直接落默认"
    );
    let notices = store_mode_notices_for(Some("memm"), None, None, None);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("memm"), "{notices:?}");
    assert!(notices[0].contains("mem / rocksdb"), "{notices:?}");
    assert!(store_mode_notices_for(Some("rocksdb"), None, None, None).is_empty());
    assert!(store_mode_notices_for(Some("  "), None, None, None).is_empty());
    assert!(store_mode_notices_for(None, None, None, None).is_empty());
}

/// 退役的四个旧字面值仍然解析得出来，但**落到的介质变了**，不许静默改道。
///
/// 最危险的是 `spawned-rocksdb`：它以前会自己把库拉起来，现在只连。照抄了几年的
/// 现场配置如果一声不响地改道，现象是启动就连不上，而没有任何一行说出为什么。
#[test]
fn a_retired_store_mode_still_parses_but_says_what_it_became() {
    assert_eq!(
        parse_store_mode(Some("spawned-mem")),
        Some(StoreMode::Mem),
        "有端口的内存库退役，落到进程内嵌那一档"
    );
    assert_eq!(
        parse_store_mode(Some("SPAWNED_ROCKSDB")),
        Some(StoreMode::RocksDb),
        "自带落盘退役，落到「连配置指的那台」"
    );
    assert_eq!(parse_store_mode(Some("external")), Some(StoreMode::RocksDb));
    assert_eq!(parse_store_mode(Some("embedded-mem")), Some(StoreMode::Mem));
    assert_eq!(parse_store_mode(Some("kv-mem")), Some(StoreMode::Mem));

    let notices = store_mode_notices_for(Some("spawned-rocksdb"), None, None, None);
    assert_eq!(
        notices.len(),
        1,
        "退役写法必须出声，且只这一条：{notices:?}"
    );
    let notice = &notices[0];
    assert!(notice.contains("spawned-rocksdb"), "{notice}");
    assert!(notice.contains("rocksdb"), "{notice}");
    assert!(
        notice.contains("不再拉起"),
        "必须说出行为变了，不能只说改名：{notice}"
    );
    assert!(
        notice.contains("AIOS_STORE_MODE=rocksdb"),
        "要给出该改成的写法——改的是环境变量，不是配置文件：{notice}"
    );
    let notices = store_mode_notices_for(Some("spawned-mem"), None, None, None);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains("没有端口"),
        "丢端口这件事必须当场说：{notices:?}"
    );
    // 新写法不吵。
    assert!(store_mode_notices_for(Some("mem"), None, None, None).is_empty());
    assert!(store_mode_notices_for(Some("rocksdb"), None, None, None).is_empty());
}

/// 文件层的退役写法同样点名——向导只写规范值，这一行只可能来自手改；
/// 静默按新含义跑（`spawned-rocksdb` 从「自己拉一台」变「只连」）正是要消灭的那类沉默。
#[test]
fn a_retired_store_mode_in_the_config_file_is_named_too() {
    let notices = store_mode_notices_for(None, Some("spawned-rocksdb"), None, None);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("spawned-rocksdb"), "{notices:?}");
    assert!(notices[0].contains("不再拉起"), "{notices:?}");
    assert!(
        notices[0].contains(r#"store_mode = "rocksdb""#),
        "给的是文件层的改法（改这行 / 向导向导重写），不是只指环境变量：{notices:?}"
    );
    let notices = store_mode_notices_for(None, Some("external"), None, None);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("external"), "{notices:?}");
    // 环境变量压了它时：退役点名与「两边不是同一档」并排念，一条不丢。
    let notices = store_mode_notices_for(Some("mem"), Some("external"), None, None);
    assert_eq!(notices.len(), 2, "{notices:?}");
    // 规范值不吵。
    assert!(store_mode_notices_for(None, Some("rocksdb"), None, None).is_empty());
    assert!(store_mode_notices_for(None, Some("mem"), None, None).is_empty());
}

/// 配置文件 `store_mode` 是向导持久化的那一层（ADR-083 修订，2026-10）：环境变量没说时
/// 按它跑，不吵；环境变量说了且不同档——2026-09-18 现场踩过的静默覆盖形状——必须
/// 把两边并排念出来。
#[test]
fn the_persisted_store_mode_is_quiet_until_the_env_overrides_it() {
    // 环境变量没说，文件说了算：这是向导选完保存后的正常形态，一声不出。
    assert!(store_mode_notices_for(None, Some("mem"), None, None).is_empty());
    assert!(store_mode_notices_for(None, Some("rocksdb"), None, None).is_empty());
    // 两边同档：不吵。
    assert!(store_mode_notices_for(Some("rocksdb"), Some("rocksdb"), None, None).is_empty());
    // 环境变量压了文件的档：点名「两边不是同一档」并给出该去掉的环境变量。
    let notices = store_mode_notices_for(Some("mem"), Some("rocksdb"), None, None);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains(r#"store_mode = "rocksdb""#),
        "{notices:?}"
    );
    assert!(notices[0].contains("两边不是同一档"), "{notices:?}");
    assert!(notices[0].contains("AIOS_STORE_MODE"), "{notices:?}");
    // 文件里那句认不出：当没设，但要出声。
    let notices = store_mode_notices_for(None, Some("external-db"), None, None);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("认不出来"), "{notices:?}");
    // 文件里没这一行（或只是空白）：不吵。
    assert!(store_mode_notices_for(Some("mem"), None, None, None).is_empty());
    assert!(store_mode_notices_for(Some("mem"), Some("  "), None, None).is_empty());
}

/// 横幅要说得出「这一档是谁定的」：环境变量、配置文件（向导持久化），或都没说时的默认。
#[test]
fn the_effective_store_mode_can_name_who_decided_it() {
    assert_eq!(
        store_mode_source_for(Some("rocksdb"), Some("mem")),
        "环境变量 AIOS_STORE_MODE"
    );
    assert_eq!(
        store_mode_source_for(Some("MEM"), None),
        "环境变量 AIOS_STORE_MODE"
    );
    assert!(store_mode_source_for(None, Some("mem")).contains("配置文件"));
    assert!(store_mode_source_for(None, None).contains("默认"));
    // 认不出的值按没设处理，来源跟着退到下一层（与 effective_store_mode 同一口径）。
    assert!(store_mode_source_for(Some("memm"), Some("mem")).contains("配置文件"));
    assert!(store_mode_source_for(Some("memm"), Some("bad")).contains("默认"));
}

/// 更老的那个开关（配置 `in_memory_db` / 环境变量 `AIOS_IN_MEMORY_DB`）同样不再决定介质，
/// 但写了就要点名——旧配置里那句 `in_memory_db = true` 会让读配置的人得出相反的结论。
#[test]
fn the_legacy_in_memory_db_switch_is_named_not_swallowed() {
    let notices = store_mode_notices_for(Some("rocksdb"), None, Some(true), None);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("in_memory_db = true"), "{notices:?}");
    assert!(
        notices[0].contains("rocksdb"),
        "要把实际跑的那档念出来：{notices:?}"
    );
    assert!(
        notices[0].contains("AIOS_STORE_MODE"),
        "要指路：{notices:?}"
    );
    let notices = store_mode_notices_for(None, None, None, Some("1"));
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("AIOS_IN_MEMORY_DB"), "{notices:?}");
    assert!(notices[0].contains("AIOS_STORE_MODE"), "{notices:?}");
    // 几个过期来源同时在场：一条一条都要念，不许只挑一条。文件里那句
    // `store_mode = "rocksdb"` 是生效层（环境变量认不出、落给文件），不是过期来源。
    let notices = store_mode_notices_for(Some("memm"), Some("rocksdb"), Some(false), Some("0"));
    assert_eq!(notices.len(), 3, "{notices:?}");
}

/// `rocksdb` 的行活得过进程重启，`mem` 的活不过。
///
/// 「别人连不连得上」原本是另一个谓词（`has_endpoint()`）：自带存储两档在时它与
/// durable 分得开。两档退役之后两个问题合一，谓词只剩一个——**再加回第二个恒等的
/// 谓词就是退步**，下一个人会以为它们还能分开。
#[test]
fn only_the_disk_backed_store_is_durable() {
    assert!(StoreMode::RocksDb.is_durable());
    assert!(!StoreMode::Mem.is_durable());
    assert_eq!(StoreMode::RocksDb.as_str(), "rocksdb");
    assert_eq!(StoreMode::Mem.as_str(), "mem");
}

/// 内存形态不摄入属性；落盘部署必须做完整基线与增量备份。
#[test]
fn data_face_follows_storage_backup_scope() {
    assert_eq!(data_face_for_store(StoreMode::RocksDb), DataFace::Ingest);
    assert_eq!(data_face_for_store(StoreMode::Mem), DataFace::ReadThrough);
    assert!(DataFace::ReadThrough.is_read_through());
    assert!(!DataFace::Ingest.is_read_through());
    assert_eq!(DataFace::Ingest.as_str(), "ingest");
    assert_eq!(DataFace::ReadThrough.as_str(), "read-through");
}

/// 旧配置仍可解析，用于报告与启动介质冲突的设置。
#[test]
fn legacy_data_face_values_are_recognised() {
    assert_eq!(parse_data_face(Some("INGEST")), Some(DataFace::Ingest));
    assert_eq!(
        parse_data_face(Some(" Read_Through ")),
        Some(DataFace::ReadThrough)
    );
    assert_eq!(
        parse_data_face(Some("readthrough")),
        Some(DataFace::ReadThrough)
    );
}

/// 拼错的值当没设——但必须出声：静默换掉数据面形态，症状是「摄入部署开机后 pe 一行
/// 都不进」，看上去像解析坏了而不是配置错了。
#[test]
fn an_unrecognised_data_face_is_ignored_but_never_silent() {
    assert_eq!(parse_data_face(Some("ingset")), None);
    let notice =
        data_face_notice_for(Some("ingset"), None).expect("认不出的 data_face 必须出声");
    assert!(notice.contains("ingset"), "{notice}");
    assert!(notice.contains("ingest"), "{notice}");
    let notice =
        data_face_notice_for(None, Some("read-thru")).expect("认不出的环境变量必须出声");
    assert!(notice.contains(DATA_FACE_ENV), "{notice}");
    assert!(data_face_notice_for(Some("ingest"), None).is_none());
    assert!(data_face_notice_for(None, Some("  ")).is_none());
    assert!(data_face_notice_for(None, None).is_none());
}

/// **形态键不许出现在仓内夹具里的护栏。** `store_mode` 在文件里是生效层（向导持久化，
/// ADR-083 修订）——夹具里预置一行就是给所有用这份配置跑的进程**静默定介质**：
/// 开发环境与测试进程没设环境变量时会被悄悄换成夹具写的档。文件层归用户现场写，
/// 仓内出厂模板与夹具一律不许带——缺省走默认与启动器回填。
///
/// 仓根 `DbOption.toml`、`db_options/`、出厂模板一起扫；注释掉的行放过（历史与说明都靠注释留）。
/// 只认 `key =` 这一形状：`store_mode_xxx` 之类别的键不在此列。
#[test]
fn no_db_option_fixture_still_carries_a_store_mode_key() {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offending = Vec::new();
    let mut checked = 0;
    for dir in [
        repo.to_path_buf(),
        repo.join("db_options"),
        repo.join("scripts").join("templates"),
    ] {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("DbOption") || !name.ends_with(".toml") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            checked += 1;
            for key in ["store_mode", "in_memory_db", "room_membership"] {
                let assigns = |line: &str| {
                    let line = line.trim_start();
                    !line.starts_with('#')
                        && line.starts_with(key)
                        && line[key.len()..].trim_start().starts_with('=')
                };
                if let Some(line) = text.lines().find(|line| assigns(line)) {
                    offending.push(format!("{name}: {}", line.trim()));
                }
            }
        }
    }
    assert!(checked > 0, "一份夹具配置都没扫到，护栏的路径写错了");
    assert!(
        offending.is_empty(),
        "这些配置里还写着形态键或退役键（ADR-083 修订：store_mode 是生效层，夹具预置 = \
         替所有用它跑的进程静默定介质；in_memory_db 已退役；room_membership 2026-10-23 起恒开、已退役）：{offending:?}"
    );
}

/// ADR-073 D7 / 源码钉 6：房间阶段的开关随流程退役，配置结构里不再有这两个键；
/// `data_incremental` / `model_incremental` 不动。
#[test]
fn the_room_stage_switches_are_gone_from_the_configuration() {
    let names = ext_field_names();
    for retired in [
        concat!("room_", "incremental"),
        concat!("room_", "resident_model"),
    ] {
        assert!(
            !names.iter().any(|name| name == retired),
            "`{retired}` 随房间流程退役，配置结构里不该再有它: {names:?}"
        );
    }
    for kept in ["data_incremental", "model_incremental"] {
        assert!(names.iter().any(|name| name == kept), "{kept} 不动");
    }
    let source = include_str!("../options.rs");
    for retired in [
        concat!("AIOS_ROOM_", "INCREMENTAL"),
        concat!("AIOS_ROOM_", "RESIDENT_MODEL"),
    ] {
        assert_eq!(
            source.matches(retired).count(),
            0,
            "环境变量 `{retired}` 随房间流程退役（ADR-073 源码钉 6）"
        );
    }
}

/// 元数据门默认开（2026-09-08 用户拍板接线）；它是「少算」方向的开关，关的位置必须留着，
/// 两个方向都要能被环境变量压住，拼错的值退回配置值。
#[test]
fn the_metadata_only_gate_is_on_by_default_and_can_be_shut() {
    assert!(effective_model_skip_metadata_only_changes(None, None));
    assert!(!effective_model_skip_metadata_only_changes(
        Some(false),
        None
    ));
    assert!(!effective_model_skip_metadata_only_changes(
        Some(true),
        Some("0")
    ));
    assert!(effective_model_skip_metadata_only_changes(
        Some(false),
        Some("on")
    ));
    assert!(!effective_model_skip_metadata_only_changes(
        Some(false),
        Some("maybe")
    ));
}

/// 生成器变了就整库重排默认开（GitHub #73）；配置能关、环境变量两个方向都能压，拼错的值退回配置值。
#[test]
fn rebuild_on_generator_change_is_on_by_default_and_can_be_shut() {
    assert!(effective_model_rebuild_on_generator_change(None, None));
    assert!(!effective_model_rebuild_on_generator_change(
        Some(false),
        None
    ));
    assert!(!effective_model_rebuild_on_generator_change(
        Some(true),
        Some("0")
    ));
    assert!(effective_model_rebuild_on_generator_change(
        Some(false),
        Some("on")
    ));
    assert!(!effective_model_rebuild_on_generator_change(
        Some(false),
        Some("maybe")
    ));
}

/// 刚体前移便宜路径**默认开**（ADR-066 D7，2026-10-14 翻默认，Issue #36），配置能关、环境变量
/// 两个方向都能压，拼错的值退回配置值。
#[test]
fn the_transform_cheap_path_is_on_by_default_and_can_be_turned_off() {
    assert!(effective_model_transform_cheap_path(None, None));
    assert!(effective_model_transform_cheap_path(Some(true), None));
    assert!(!effective_model_transform_cheap_path(Some(false), None));
    assert!(!effective_model_transform_cheap_path(Some(true), Some("0")));
    assert!(effective_model_transform_cheap_path(
        Some(false),
        Some("on")
    ));
    assert!(!effective_model_transform_cheap_path(
        Some(false),
        Some("maybe")
    ));
    assert!(effective_model_transform_cheap_path(
        Some(true),
        Some("maybe")
    ));
}

/// 单元级发布**默认开**（ADR-080 D9，2026-10-14 翻默认，Issue #50），走默认开开关的统一
/// 取值规则；键在扩展字段名单里，配置读坏时的告警点得到它。
#[test]
fn the_unit_level_publish_switch_is_on_by_default_and_listed_as_an_ext_field() {
    assert!(
        effective_default_on_switch(None, None),
        "没配置、没环境变量就是开"
    );
    assert!(
        !effective_default_on_switch(Some(false), None),
        "配置 false 显式关"
    );
    assert!(
        !effective_default_on_switch(Some(true), Some("0")),
        "环境变量 0 压过配置"
    );
    assert!(
        ext_field_names()
            .iter()
            .any(|name| name == "model_unit_level_publish"),
        "新键要进配置读坏时的告警名单"
    );
    assert_eq!(
        MODEL_UNIT_LEVEL_PUBLISH_ENV,
        "AIOS_MODEL_UNIT_LEVEL_PUBLISH"
    );
}

/// 房间归属不再是开关（2026-10-23）：算得了房间的进程恒开，配置键与环境变量都不再参与裁决；
/// `AIOS_SPATIAL_COMPUTE` 也已退役，空间计算恒开，能力门只剩编译期 `project_hd` / `project_hh` 特性。
/// 退役的键还得留在结构里，老配置才不会进「未知键」告警。
#[test]
fn room_membership_is_always_on_for_a_process_that_can_compute_rooms() {
    assert!(spatial_compute());
    assert_eq!(room_membership_capable(), ROOM_HIERARCHY_COMPILED);
    assert!(
        ext_field_names()
            .iter()
            .any(|name| name == "room_membership"),
        "退役键留在结构里，老配置读得进、不进未知键告警"
    );
}

/// 算不了房间的进程（没编房间层级特性 `project_hd` / `project_hh`）常驻房间模型根本不建，原因要说得出来；
/// 算得了就没有原因。`AIOS_SPATIAL_COMPUTE` 已退役，不再作为不可用原因出现。
#[test]
fn the_room_unavailable_reason_names_which_gate_is_shut() {
    assert_eq!(room_unavailable_reason_for(true, true), None);
    let no_feature = room_unavailable_reason_for(false, true).expect("没编特性要有原因");
    assert!(no_feature.contains("project_hd"), "{no_feature}");
    assert!(
        !no_feature.contains("AIOS_SPATIAL_COMPUTE"),
        "已退役变量不应再作为房间不可用原因: {no_feature}"
    );
    let site_off = room_unavailable_reason_for(true, false).expect("站点关了房间要有原因");
    assert!(site_off.contains("room_enabled = false"), "{site_off}");
    assert_eq!(
        room_unavailable_reason_for(false, false),
        Some(no_feature),
        "两道门都关时先说编译期那道"
    );
    assert!(room_membership_off_reason().starts_with("本进程算不了房间"));
}

/// 横幅：正常运行不出声；退役的 `room_membership` 键 / `AIOS_ROOM_MEMBERSHIP` /
/// `AIOS_SPATIAL_COMPUTE` 还写着就逐条点名（连实际按哪档跑一起念出来）；算不了房间另点名原因。
/// 写了却不生效的配置不许被默默吞掉。
#[test]
fn the_retired_room_membership_switch_is_named_not_swallowed() {
    assert!(room_membership_notices_for(None, None, None, true, true).is_empty());
    assert!(
        room_membership_notices_for(None, Some("  "), None, true, true).is_empty(),
        "空白的 AIOS_ROOM_MEMBERSHIP 不算写了"
    );

    let from_config = room_membership_notices_for(Some(false), None, None, true, true);
    assert_eq!(from_config.len(), 1, "{from_config:?}");
    assert!(
        from_config[0].contains("room_membership = false"),
        "{from_config:?}"
    );
    assert!(from_config[0].contains("已退役"), "{from_config:?}");
    assert!(
        from_config[0].contains("按开跑"),
        "要把实际跑的那档念出来：{from_config:?}"
    );

    let from_env = room_membership_notices_for(None, Some("0"), None, true, true);
    assert_eq!(from_env.len(), 1, "{from_env:?}");
    assert!(from_env[0].contains("AIOS_ROOM_MEMBERSHIP"), "{from_env:?}");

    let from_spatial_env =
        room_membership_notices_for(None, None, Some(OsStr::new("0")), true, true);
    assert_eq!(from_spatial_env.len(), 1, "{from_spatial_env:?}");
    assert!(
        from_spatial_env[0].contains("AIOS_SPATIAL_COMPUTE"),
        "{from_spatial_env:?}"
    );
    assert!(
        from_spatial_env[0].contains("已退役"),
        "{from_spatial_env:?}"
    );
    assert!(
        from_spatial_env[0].contains("按开启运行"),
        "{from_spatial_env:?}"
    );

    let everything = room_membership_notices_for(
        Some(true),
        Some("1"),
        Some(OsStr::new("off")),
        false,
        true,
    );
    assert_eq!(everything.len(), 4, "{everything:?}");
    assert!(everything[0].contains("按关跑"), "{everything:?}");
    assert!(
        everything[2].contains("AIOS_SPATIAL_COMPUTE")
            && everything[2].contains("空间树按开启运行"),
        "{everything:?}"
    );
    assert!(everything[3].contains("project_hd"), "{everything:?}");
}

/// 出厂模板（`scripts/templates/DbOption.factory.toml`，向导与本地发布的起点）不许再写退役的
/// `room_membership`（写了只会让每次启动都点名）。2026-09-15 部署事故的教训反过来留着：模板里写的值
/// 必须就是代码默认。顺带钉住 ADR-078 的 `project_search_paths` 键在模板里。
#[test]
fn factory_template_drops_the_retired_room_membership_key() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/scripts/templates/DbOption.factory.toml"
    );
    let text = std::fs::read_to_string(path).expect("出厂模板可读");
    let document = toml::from_str::<toml::Value>(&text).expect("出厂模板是合法 TOML");
    let table = document.as_table().expect("顶层是表");
    assert!(
        table.get("room_membership").is_none(),
        "出厂模板还写着退役的 room_membership（2026-10-23 起房间归属恒开）"
    );
    assert_eq!(
        table.get("room_enabled").and_then(toml::Value::as_bool),
        Some(true),
        "出厂模板写站点的房间开关，值就是代码默认（有房间）"
    );
    let search_paths = table
        .get("project_search_paths")
        .and_then(toml::Value::as_array)
        .expect("模板写了 project_search_paths（ADR-078）");
    assert!(search_paths.is_empty(), "出厂模板的搜索根应为空数组");
    // 四道按数量的内存闸（ADR-082 / ADR-084 / 内存控制计划 P4）：模板写的值必须就是代码默认，
    // 不然「模板起的现场」与「没写键的现场」两套行为——2026-09-15 那次事故的同一种分叉。
    for (key, default) in [
        ("model_overlay_max_roots", MODEL_OVERLAY_MAX_ROOTS_DEFAULT),
        (
            "model_element_cache_max_entries",
            MODEL_ELEMENT_CACHE_MAX_ENTRIES_DEFAULT,
        ),
        (
            "model_generation_input_max_dbnums",
            MODEL_GENERATION_INPUT_MAX_DBNUMS_DEFAULT,
        ),
        (
            "model_historical_snapshots_max",
            MODEL_HISTORICAL_SNAPSHOTS_MAX_DEFAULT,
        ),
    ] {
        let configured = table
            .get(key)
            .and_then(toml::Value::as_integer)
            .unwrap_or_else(|| panic!("模板写了 {key}"));
        assert_eq!(
            configured, default as i64,
            "出厂模板的 {key} 与代码默认分叉了"
        );
    }
}

/// 工程里没有房间的站点在 `DbOption.toml` 写 `room_enabled = false`：走「算不了房间」那条路，横幅点名是
/// 站点配置关的、按关处理；退役键那句也念出实际按关跑。不写或写 `true` 的正常站点一句不出。
#[test]
fn a_site_that_turned_rooms_off_is_named_and_runs_without_rooms() {
    let parsed: DbOptionExtFields =
        toml::from_str("room_enabled = false\n").expect("room_enabled 是布尔");
    assert_eq!(parsed.room_enabled, Some(false));
    assert!(
        ext_field_names().iter().any(|name| name == "room_enabled"),
        "站点开关要进扩展字段名单"
    );

    assert!(room_membership_notices_for(None, None, None, true, true).is_empty());
    let off = room_membership_notices_for(None, None, None, true, false);
    assert_eq!(off.len(), 1, "{off:?}");
    assert!(off[0].contains("room_enabled = false"), "{off:?}");
    assert!(off[0].contains("按关处理"), "{off:?}");

    let retired_too = room_membership_notices_for(Some(true), None, None, true, false);
    assert_eq!(retired_too.len(), 2, "{retired_too:?}");
    assert!(retired_too[0].contains("按关跑"), "{retired_too:?}");
}

/// 测试覆盖两个方向都得能摁住，且离开作用域即恢复「按配置来」。
#[test]
fn the_room_membership_override_pins_both_branches_and_releases() {
    {
        let _off = RoomMembershipOverride::set(false);
        assert!(!room_membership());
    }
    {
        let _on = RoomMembershipOverride::set(true);
        assert!(room_membership());
    }
    assert_eq!(
        ROOM_MEMBERSHIP_OVERRIDE.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "守卫落下后必须回到「按配置来」"
    );
}

#[test]
fn spatial_compute_is_always_on_and_retired_env_is_named_not_swallowed() {
    assert!(spatial_compute());
    assert_eq!(retired_spatial_compute_notice_for(None, true), None);
    assert_eq!(retired_spatial_compute_notice_for(None, false), None);

    for raw in ["0", "false", "off", "1", ""] {
        let notice = retired_spatial_compute_notice_for(Some(OsStr::new(raw)), true)
            .expect("设着 AIOS_SPATIAL_COMPUTE 就要出声点名");
        assert!(notice.contains(SPATIAL_COMPUTE_ENV), "{notice}");
        assert!(notice.contains("已退役"), "{notice}");
        assert!(notice.contains("恒开"), "{notice}");
        assert!(notice.contains("按开启运行"), "{notice}");
        assert!(
            notice.contains(&format!("{:?}", OsStr::new(raw))),
            "{notice}"
        );
        let banner_notices =
            room_membership_notices_for(None, None, Some(OsStr::new(raw)), true, true);
        assert_eq!(banner_notices, vec![notice]);
    }

    let no_feature = retired_spatial_compute_notice_for(Some(OsStr::new("0")), false)
        .expect("没编特性也要点名退役环境变量");
    assert!(no_feature.contains(SPATIAL_COMPUTE_ENV), "{no_feature}");
    assert!(no_feature.contains("已退役"), "{no_feature}");
    assert!(no_feature.contains("空间树按开启运行"), "{no_feature}");
    assert!(no_feature.contains("project_hd"), "{no_feature}");
}

#[cfg(windows)]
#[test]
fn retired_spatial_compute_probe_reports_a_non_unicode_environment_value() {
    use std::os::windows::ffi::OsStringExt;

    let raw = OsString::from_wide(&[0xD800]);
    let notice = retired_spatial_compute_notice_for(Some(raw.as_os_str()), true)
        .expect("非 Unicode 环境变量也算已设置");
    assert!(notice.contains(SPATIAL_COMPUTE_ENV), "{notice}");
    assert!(notice.contains("已退役"), "{notice}");
    assert!(notice.contains("按开启运行"), "{notice}");
}

/// 三个 P2 灰度开关（T2.2 XGEOMETRY 门、T2b significant 压过 point、T2c
/// 无几何入口丢弃）都必须
/// 默认关：它们各自改变一类工作项的产生，「没人点头就跟引入前一字不差」是
/// 计划（每步单独可上线、单独可回滚）的前提。环境变量双向可压、拼错回落配置，
/// 与其余布尔开关同一套规则。
#[test]
fn the_p2_switches_stay_off_until_someone_turns_them_on() {
    assert!(!effective_default_off_switch(None, None));
    assert!(effective_default_off_switch(Some(true), None));
    assert!(!effective_default_off_switch(Some(false), None));
    assert!(effective_default_off_switch(Some(false), Some("on")));
    assert!(!effective_default_off_switch(Some(true), Some("0")));
    assert!(effective_default_off_switch(None, Some("yes")));
    assert!(effective_default_off_switch(Some(true), Some("ture")));
    assert!(!effective_default_off_switch(None, Some("ture")));
}

/// 池级元素缓存默认开，只留一个环境变量的关位：没设、设空、拼错都算「没说话」，
/// 回默认开——拼错的 `AIOS_MODEL_ELEMENT_CACHE=flase` 不该悄悄把它关掉，
/// 那是一场慢 19 倍的生成。
#[test]
fn the_element_cache_is_on_unless_someone_spells_the_switch_right() {
    assert!(effective_model_element_cache(None));
    assert!(effective_model_element_cache(Some("")));
    assert!(effective_model_element_cache(Some("flase")));
    assert!(effective_model_element_cache(Some("1")));
    assert!(!effective_model_element_cache(Some("false")));
    assert!(!effective_model_element_cache(Some("0")));
    assert!(!effective_model_element_cache(Some("off")));
}

/// 测试覆盖守卫的两个方向都要真的压得住取值函数，且离开作用域即恢复。
#[test]
fn the_p2_switch_test_overrides_win_and_reset() {
    {
        let _on = XgeometryGateOverride::set(true);
        assert!(model_xgeometry_gate());
    }
    {
        let _off = XgeometryGateOverride::set(false);
        assert!(!model_xgeometry_gate());
    }
    {
        let _on = SignificantOverPointOverride::set(true);
        assert!(model_significant_over_point());
    }
    {
        let _off = SignificantOverPointOverride::set(false);
        assert!(!model_significant_over_point());
    }
    {
        let _on = ModelEntryDropNoGeometryOverride::set(true);
        assert!(model_entry_drop_no_geometry());
    }
    {
        let _off = ModelEntryDropNoGeometryOverride::set(false);
        assert!(!model_entry_drop_no_geometry());
    }
    {
        let _on = StructuralConnectionCascadeOverride::set(true);
        assert!(model_structural_connection_cascade());
    }
    {
        let _off = StructuralConnectionCascadeOverride::set(false);
        assert!(!model_structural_connection_cascade());
    }
    {
        let _on = CableEndpointCascadeOverride::set(true);
        assert!(model_cable_endpoint_cascade());
    }
    {
        let _off = CableEndpointCascadeOverride::set(false);
        assert!(!model_cable_endpoint_cascade());
    }
    {
        let _on = DesignReferenceCascadeOverride::set(true);
        assert!(model_design_reference_cascade());
    }
    {
        let _off = DesignReferenceCascadeOverride::set(false);
        assert!(!model_design_reference_cascade());
    }
}

/// VAL-WIRE-003 / VAL-WIRE-004：`group_scosel` 默认开，环境变量双向压过配置，拼错退回配置值。
///
/// 配置侧「没写」这一格用 `effective_default_on_switch(None, None)` 断言：缺省、未写或写 `true`
/// 都求值；显式 `false` 或 `AIOS_GROUP_SCOSEL=0` / `false` 才关。与 `DbOption.toml` 里写死的
/// `group_scosel = true` 同口径（那一行由旁边那条用例钉住）。
#[test]
fn the_group_scosel_switch_is_on_by_default_unless_explicitly_closed() {
    assert!(
        effective_default_on_switch(None, None),
        "配置缺省、未写就是开"
    );
    assert!(
        effective_default_on_switch(Some(true), None),
        "写 true 就是开"
    );
    assert!(
        !effective_default_on_switch(Some(false), None),
        "显式 false 关掉"
    );
    assert!(!effective_default_on_switch(None, Some("0")));
    assert!(!effective_default_on_switch(None, Some("false")));
    assert!(!effective_default_on_switch(Some(true), Some("0")));
    assert!(!effective_default_on_switch(Some(true), Some("false")));
    assert!(!effective_default_on_switch(Some(true), Some("no")));
    assert!(!effective_default_on_switch(Some(true), Some("off")));
    assert!(effective_default_on_switch(Some(false), Some("1")));
    assert!(effective_default_on_switch(Some(false), Some("true")));
    assert!(effective_default_on_switch(Some(false), Some("yes")));
    assert!(effective_default_on_switch(Some(false), Some("on")));
    // 拼错的环境变量退回配置值；没配时退回默认开。
    assert!(effective_default_on_switch(Some(true), Some("ture")));
    assert!(!effective_default_on_switch(Some(false), Some("ture")));
    assert!(
        effective_default_on_switch(None, Some("ture")),
        "拼错且没配回默认开"
    );

    // getter 本身在没有进程内覆盖、也没设环境变量时必须是开（DbOption.toml 写 true；
    // 缺文件时 `group_scosel` 是 None，同样走默认开）。
    //
    // 「没有进程内覆盖」得自己保证：`handlers` / `group_membership` / `direct_tree` 里十几条用例会拿
    // `GroupScoselOverride` 把取值函数摁成开或关，并行跑时这里恰好读到那个值就红（2026-11-11 全量库单测里
    // 二十几次出一次）。拿同一把锁、不设覆盖：别人的守卫落下时先把覆盖清零再放锁，锁到手时取值函数
    // 一定是「按配置来」。
    let _nobody_overrides = GROUP_SCOSEL_OVERRIDE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if std::env::var(GROUP_SCOSEL_ENV).is_err() {
        assert!(
            group_scosel(),
            "没设环境变量时必须默认开（配置缺省、未写或写 true 都求值）"
        );
    }
}

/// 进程内覆盖守卫必须**两个方向都真的压得住取值函数**，且离开作用域即回到「按配置来」。
///
/// 为什么单独一条而不是塞进 `the_p2_switch_test_overrides_win_and_reset`：那条测的是
/// P2 灰度开关家族，`group_scosel` 是 M2 分组 G3 的开关，混在一起会让「谁的守卫漏了归零」
/// 定位不到人。这里同时钉住 `GROUP_SCOSEL_OVERRIDE` 落回 `0`——只断言「守卫内取值正确」
/// 的话，守卫 Drop 忘了清零也照样过，随后同进程里别的测试就会读到一个假的开/关。
///
/// 不用 `std::env::set_var`：lib 测试是多线程进程，2024 edition 起它已是 unsafe，且会与
/// 并发读环境变量的用例互相踩（`parse_bool_flag` 那组测试同样刻意不改进程环境）。
#[test]
fn the_group_scosel_override_pins_both_branches_and_releases() {
    // 「归零」要在没人拿着守卫的时候看：自己的守卫一落，别的用例随时会再设覆盖，不拿锁直接读就可能读到
    // 别人的 1 / 2。拿同一把锁读——守卫忘了清零的话，无论最后落下的是谁的，这里读到的都不是 0。
    let at_rest = || {
        let _nobody_overrides = GROUP_SCOSEL_OVERRIDE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        GROUP_SCOSEL_OVERRIDE.load(std::sync::atomic::Ordering::SeqCst)
    };
    {
        let _on = GroupScoselOverride::set(true);
        assert!(group_scosel(), "守卫设开时取值函数必须回 true");
    }
    assert_eq!(
        at_rest(),
        0,
        "守卫落下后必须回到「按配置来」，否则后续用例会读到一个假的开关值"
    );
    {
        let _off = GroupScoselOverride::set(false);
        assert!(!group_scosel(), "守卫设关时取值函数必须回 false");
    }
    assert_eq!(at_rest(), 0, "第二个守卫落下后同样必须归零");
}

/// VAL-WIRE-003 的配置文件那一半：仓库根 `DbOption.toml` 必须**生效地**写着 `group_scosel = true`。
///
/// 只断言 getter 默认 true 不够——那由 `effective_default_on_switch(None, None)` 决定，
/// 与配置文件写没写、写的是什么无关。契约要的是「默认开」这件事落在配置文件里，
/// 否则运维打开这份文件时会以为这个开关不存在，或仍按旧的默认关去读。逐行扫而不是 `toml::from_str`：
/// 本文件有大量注释段与历史遗留写法，同目录其它 `DbOption*.toml` 也未必都是合法 TOML，
/// 已有 `no_db_option_fixture_still_carries_a_store_mode_key` 就是逐行扫的先例。
///
/// 出厂模板（`scripts/templates/DbOption.factory.toml`）允许不写这个键（缺键 = 代码默认 true，
/// 与模板起的现场不分叉）；但只要写了就必须是 true，不许与代码默认分叉（2026-09-15 的教训）。
#[test]
fn the_group_scosel_key_is_written_on_in_the_repository_configuration() {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |relative: &str| {
        std::fs::read_to_string(repo.join(relative))
            .unwrap_or_else(|error| panic!("{relative} 必须可读：{error}"))
    };
    // 取生效行的值：跳过注释行，只认 `group_scosel` 后紧跟 `=` 的那一行。
    let live_value = |text: &str| {
        text.lines()
            .map(str::trim_start)
            .filter(|line| !line.starts_with('#'))
            .find_map(|line| {
                let rest = line.strip_prefix("group_scosel")?;
                let rest = rest.trim_start().strip_prefix('=')?;
                Some(rest.trim().to_owned())
            })
    };

    let root = read("DbOption.toml");
    assert_eq!(
        live_value(&root).as_deref(),
        Some("true"),
        "仓库根 DbOption.toml 必须生效地写着 group_scosel = true（默认开）"
    );

    if let Some(value) = live_value(&read("scripts/templates/DbOption.factory.toml")) {
        assert_eq!(
            value, "true",
            "出厂模板若写了 group_scosel，就必须与代码默认（开）一致"
        );
    }
}

/// GitHub #32：P4 设计引用级联翻成默认开——没配、没设环境变量就是开；配置 `false` 关得掉，
/// 环境变量双向压过配置，拼错的环境变量退回配置值（与默认关那一族同一个取值顺序，只是兜底是 `true`）。
#[test]
fn the_design_reference_cascade_defaults_on_and_stays_switchable() {
    assert!(effective_default_on_switch(None, None), "没配就是开");
    assert!(
        !effective_default_on_switch(Some(false), None),
        "配置关得掉"
    );
    assert!(effective_default_on_switch(Some(true), None));
    assert!(
        !effective_default_on_switch(Some(true), Some("0")),
        "环境变量压过配置"
    );
    assert!(effective_default_on_switch(Some(false), Some("1")));
    assert!(
        !effective_default_on_switch(Some(false), Some("ture")),
        "拼错回配置"
    );
    assert!(
        effective_default_on_switch(None, Some("ture")),
        "拼错且没配回默认开"
    );
    // 同一族的默认关开关不受影响。
    assert!(!effective_default_off_switch(None, None));
    // 出厂模板写的与代码默认（缺键时的取值）一致——room_membership 那次分叉的教训（2026-09-15）。
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/scripts/templates/DbOption.factory.toml"
    );
    let text = std::fs::read_to_string(path).expect("出厂模板可读");
    let document = toml::from_str::<toml::Value>(&text).expect("出厂模板是合法 TOML");
    let configured = document
        .get("model_design_reference_cascade")
        .and_then(toml::Value::as_bool)
        .expect("模板写了 model_design_reference_cascade");
    assert_eq!(configured, effective_default_on_switch(None, None));
    let cable_configured = document
        .get("model_cable_endpoint_cascade")
        .and_then(toml::Value::as_bool)
        .expect("模板写了 model_cable_endpoint_cascade");
    assert_eq!(cable_configured, effective_default_on_switch(None, None));
}

/// 缺配置文件走默认值，而且不出声。单测环境与最小部署都没有 `DbOption.toml`，
/// 把「没有配置」读成错误会让每一次启动都带一句假告警，真告警就没人看了。
#[test]
fn a_missing_config_file_yields_defaults_without_complaining() {
    let dir = tempfile::tempdir().expect("temp config dir");
    let missing = dir.path().join("missing-DbOption");
    let fields = read_ext_fields(Some(missing.into())).expect("缺配置不是错误");
    assert_eq!(fields.startup_autorun, None);
    assert_eq!(fields.watch_dbnums, None);
    assert_eq!(fields.data_batch_workers, None);
    assert_eq!(fields.http_api_addr, None);
    assert_eq!(fields.http_public_addr, None);
}

/// **本轮要修的就是这一条。** 一个字段类型写错，此前会让整张扩展表静默回落
/// 默认值：出错的那项失效是意料之中，可 `startup_autorun`、`watch_dbnums`、
/// `http_api_addr` 也会一起变回默认，而启动日志里一个字都没有。
///
/// 断言分两半，缺一不可：一是**必须报错**而不是交出一张默认表；二是错误里
/// 要指得出是哪个字段，否则运维只知道「配置没生效」，还得自己二分查找。
#[test]
fn a_field_of_the_wrong_type_is_loud_instead_of_silently_defaulting() {
    let (_dir, path) = write_probe_config(
        "wrong-type.toml",
        "data_batch_workers = \"many\"\n\
         startup_autorun = false\n\
         http_api_addr = \"0.0.0.0:8020\"\n",
    );
    let error = read_ext_fields(Some(path.into()))
        .expect_err("字段类型写错必须报错，不能交出一张默认表");
    assert!(error.contains("解析扩展配置"), "{error}");
    assert!(
        error.contains("data_batch_workers"),
        "错误要指得出是哪个字段：{error}"
    );
}

/// 未知字段照收不误，这是现状，写下来是为了让它成为一个**被选择**的行为而不是
/// 一个没人注意到的默认。整张表本来就只取 `aios_core::DbOption` 之外的部分，
/// 同一个文件里属于 `DbOption` 的键在这里全是「未知」的，所以
/// `deny_unknown_fields` 会让每一个正常配置都读不动。
///
/// 代价是拼错键名没人告诉你——`stratup_autorun` 会被安静忽略。退役键
/// `net_window_collection` 正因为这个代价才由独立探针单独盯着。
#[test]
fn an_unknown_field_is_ignored_and_does_not_cost_the_known_ones() {
    let (_dir, path) = write_probe_config(
        "unknown-field.toml",
        "startup_autorun = false\n\
         stratup_autorun = true\n\
         meshes_path = \"/srv/meshes\"\n\
         net_window_collection = false\n",
    );
    let fields = read_ext_fields(Some(path.into())).expect("未知字段不该让配置读不动");
    assert_eq!(
        fields.startup_autorun,
        Some(false),
        "拼对的那个必须生效——拼错的兄弟键不能把它顶掉"
    );
}

/// 合法配置照常读出来，四个被点名的字段各取一个类型：bool、数组、整数、字符串。
#[test]
fn a_valid_config_reads_every_field_it_states() {
    let (_dir, path) = write_probe_config(
        "valid.toml",
        "startup_autorun = false\n\
         watch_dbnums = [8000, 7998]\n\
         data_batch_workers = 4\n\
         http_api_addr = \"0.0.0.0:8020\"\n\
         http_public_addr = \"192.168.1.9:8020\"\n",
    );
    let fields = read_ext_fields(Some(path.into())).expect("合法配置要照常读出来");
    assert_eq!(fields.startup_autorun, Some(false));
    assert_eq!(
        fields.watch_dbnums.as_deref(),
        Some([8000, 7998].as_slice())
    );
    assert_eq!(fields.data_batch_workers, Some(4));
    assert_eq!(fields.http_api_addr.as_deref(), Some("0.0.0.0:8020"));
    assert_eq!(fields.http_public_addr.as_deref(), Some("192.168.1.9:8020"));
}

/// TOML 本身就坏掉时同样要出声，理由与字段类型写错完全一样：文件在那儿、
/// 有人写了内容、而它一个字都没生效。
#[test]
fn invalid_toml_is_loud_too() {
    let (_dir, path) = write_probe_config("invalid.toml", "watch_dbnums = [\n");
    let error = read_ext_fields(Some(path.into())).expect_err("非法 TOML 必须报错");
    assert!(error.contains("扩展配置"), "{error}");
}

/// 读坏之后的处置：**既要回落默认值、也要留下一句指名道姓的话**，两者缺一不可。
///
/// 回落是刻意的——配置写错的部署此前照样能起来，本轮不把它改成起不来。
/// 但正因为它还能起来，那句话就是运维唯一的线索，所以断言不止要求「有话」，
/// 还要求话里点到那四个被一起带下水的字段：只说「配置没生效」的话，人只会去
/// 看自己刚改的那一行，想不到 `startup_autorun` 也一并回默认了。
#[test]
fn a_broken_config_falls_back_to_defaults_and_names_everyone_it_took_down() {
    let (fields, notice) = loaded_from(Err("解析扩展配置 DbOption 失败：invalid type".into()));

    assert_eq!(fields.startup_autorun, None, "读坏必须回落默认值");
    assert_eq!(fields.watch_dbnums, None);

    let notice = notice.expect("读坏必须留下一句话，不能一声不响");
    assert!(
        notice.contains("解析扩展配置"),
        "话里要带上原始错误：{notice}"
    );
    for field in [
        "startup_autorun",
        "watch_dbnums",
        "data_batch_workers",
        "http_api_addr",
        "http_public_addr",
    ] {
        assert!(notice.contains(field), "话里要点到 {field}：{notice}");
    }
}

/// 读得动就一个字都不说，取值原样交出去。
///
/// 与上一条同等重要：每次启动都挂一句假告警，真告警就没人看了。
#[test]
fn a_config_that_reads_clean_says_nothing_and_keeps_its_values() {
    let (fields, notice) = loaded_from(Ok(DbOptionExtFields {
        startup_autorun: Some(false),
        data_batch_workers: Some(4),
        ..DbOptionExtFields::default()
    }));

    assert_eq!(notice, None, "配置干净时不该有任何告警");
    assert_eq!(fields.startup_autorun, Some(false));
    assert_eq!(fields.data_batch_workers, Some(4));
}

/// 那句告警要点到扩展表里的**每一个**字段，不是当初被点名的那四个。
///
/// 名单由 [`ext_field_names`] 从结构体自身导出，所以加字段时它自己就跟上了，
/// 这条测试钉的是「自己跟上」这件事还成立：`#[serde(skip)]`、
/// `skip_serializing_if`、或者把 `Serialize` 摘掉，都会让某个字段悄悄从名单里
/// 掉出去，而那恰好是这句话最不能出错的地方——漏掉谁，谁就是那个失效了却没人
/// 告诉你的设置。
///
/// 判据取自源码里结构体的字面声明，与 `serde` 那条路互相独立：两边都从对方
/// 拿不到答案，所以只有真的一致才会绿。
///
/// 顺带钉住「配置键 = 字段名」：扩展字段不许带 `#[serde(rename = "…")]`。运维在
/// `DbOption.toml` 里写的是 serde 名，而 `DbOptionExt` 和文档写的是字段名，两者
/// 一分家，照着文档写进配置的那个键就变成未知字段被静默忽略——正是这套代码要修
/// 的那种沉默换了个地方发作。所以 rename 要当场拦下，而不是让告警替它圆场。
#[test]
fn the_notice_names_every_field_the_table_actually_carries() {
    let source = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/options.rs"));
    let body = source
        .split_once("struct DbOptionExtFields {")
        .expect("DbOptionExtFields 必须存在")
        .1
        .split_once("\n}")
        .expect("结构体结束边界必须存在")
        .0;
    let mut declared: Vec<&str> = Vec::new();
    let mut renames: Vec<(&str, &str)> = Vec::new();
    let mut pending_rename: Option<&str> = None;
    for line in body.lines().map(str::trim) {
        // 文档注释里带冒号（`/// 见：…`）会被下面那个 `split_once(':')` 当成字段名，
        // 于是给字段写一行注释就能把这条测试搞红。那是纯误报，先滤掉。
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if line.starts_with('#') {
            if let Some((_, rest)) = line.split_once("rename = \"") {
                pending_rename = rest.split_once('"').map(|(name, _)| name);
            }
            continue;
        }
        if let Some((ident, _)) = line.split_once(':') {
            if let Some(rename) = pending_rename.take() {
                renames.push((ident, rename));
            }
            declared.push(ident);
        }
    }
    assert!(
        renames.is_empty(),
        "扩展字段不许改 serde 名：{renames:?}。配置键和字段名一分家，DbOptionExt \
         与文档里还是旧名字，照着它们写进 DbOption.toml 的键会被当未知字段静默\
         忽略。真要改名，三处一起改。"
    );
    // 解析垮掉时名单会是空的，那样下面的循环一次都不跑、测试白绿。
    assert!(
        declared.len() >= 10,
        "源码里没解析出像样的字段名单，只拿到 {declared:?}"
    );

    let derived = ext_field_names();
    assert_eq!(
        derived.len(),
        declared.len(),
        "结构体声明了 {declared:?}，导出的名单却是 {derived:?}"
    );

    let notice = loaded_from(Err("解析扩展配置 DbOption 失败：invalid type".into()))
        .1
        .expect("读坏必须留下一句话");
    for field in declared {
        assert!(
            derived.iter().any(|name| name == field),
            "{field} 没进导出名单：{derived:?}"
        );
        assert!(notice.contains(field), "告警没点到 {field}：{notice}");
    }
}

/// 覆盖告警**真的到达人眼**这一步，也就是 [`load_ext_fields`] 里那句 `eprintln!`。
///
/// 上面那些用例测的都是 [`loaded_from`] 算不算得出那句话，没有一条管它有没有被说
/// 出口。而那句 `eprintln!` 是这句话到达人眼的**唯一**出口——把它删掉，
/// 「一声不响」原样复活，那些用例却一条都不会红。整个改动修的就是「一声不响」，
/// 所以这一步不能没有覆盖。
///
/// 只能开子进程：`OnceLock` 一个进程只装载一次，`DB_OPTION_FILE` 又是进程级环境
/// 变量，本进程里既不能保证自己是第一个取值的人，也没法换份配置再来一遍。重入
/// 测试二进制自己，让子进程带着一份写坏的配置从头走一遍真实装载路径——顺带把
/// `DB_OPTION_FILE` → `read_ext_fields` → `loaded_from` → stderr 整条接线一起钉住，
/// 那条链此前同样没有任何用例走过。
#[test]
fn the_warning_actually_reaches_stderr_when_the_real_loader_runs() {
    const REENTRY: &str = "T132_EXT_CONFIG_STDERR_CHILD";

    if std::env::var_os(REENTRY).is_some() {
        // 子进程这一侧：真去取一次扩展字段，触发装载。父进程看的就是这一下的 stderr。
        let _ = load_ext_fields();
        return;
    }

    let (_dir, path) =
        write_probe_config("stderr-probe.toml", "data_batch_workers = \"many\"\n");
    let output =
        std::process::Command::new(std::env::current_exe().expect("拿不到测试二进制自身路径"))
            .args([
                "options::tests::the_warning_actually_reaches_stderr_when_the_real_loader_runs",
                "--exact",
                // 不加这个，libtest 会把子进程里那句话吞进它自己的缓冲区。
                "--nocapture",
            ])
            .env(REENTRY, "1")
            .env("DB_OPTION_FILE", &path)
            .output()
            .expect("重入测试二进制失败");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    // 先验夹具、再验行为。子进程压根没起来，或者将来有人改了这条测试的名字、
    // 让 `--exact` 一条都没匹配上，stderr 同样是空的——那跟「修复坏了」长得
    // 一模一样。不先把这两种情形分出去，将来这条红了没人说得清红在哪。
    assert!(
        output.status.success(),
        "子进程没能正常跑完（{}）。stdout：{stdout}stderr：{stderr}",
        output.status
    );
    assert!(
        stdout.contains("1 passed"),
        "子进程没真跑到那一条测试，坏的是夹具不是修复。stdout：{stdout}"
    );

    assert!(
        stderr.contains("⚠ 扩展配置未生效"),
        "配置写坏了，装载时却什么都没说。stderr：{stderr}"
    );
    assert!(
        stderr.contains("startup_autorun"),
        "说了，但没说清谁跟着失效了。stderr：{stderr}"
    );
}

/// 文件在那儿、只是 `config` 认不出它的格式——这同样是「读不动」，不是「没有」。
///
/// `DB_OPTION_FILE` 是外部给的路径（`full_init(config=…)` 直接透传），指到一个
/// 没有扩展名或者叫 `.cfg` 的文件是现实中会发生的事。`config` 在 `required(false)`
/// 下会把这一类连同「路径其实是个目录」一起折叠成「没有这个文件」，于是内容写坏
/// 了也一声不响——与本轮要修的毛病一模一样，只是换了个触发方式。
#[test]
fn a_config_file_that_exists_but_cannot_be_parsed_is_never_read_as_absent() {
    for name in ["broken-without-extension", "broken.cfg"] {
        let (_dir, path) = write_probe_config(name, "data_batch_workers = \"many\"\n");
        assert!(path.exists(), "夹具没写出文件：{}", path.display());
        let error = read_ext_fields(Some(path.clone().into()))
            .err()
            .unwrap_or_else(|| panic!("{name} 在那儿却被当成不存在，静默回落了默认值"));
        assert!(error.contains("扩展配置"), "{error}");
    }

    let dir = tempfile::tempdir().expect("temp config dir");
    let as_dir = dir.path().join("DbOption");
    fs::create_dir(&as_dir).expect("create dir");
    read_ext_fields(Some(as_dir.into()))
        .err()
        .expect("路径是个目录同样是读不动，不能当成没有配置");
}

fn write_probe_config(name: &str, contents: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("temp config dir");
    let path = dir.path().join(name);
    fs::write(&path, contents).expect("write temp config");
    (dir, path)
}

/// 配置干净时一个字都不该多说——退役告警只在真有人设了它时出现。
#[test]
fn a_clean_config_says_nothing_about_the_retired_switch() {
    let (_dir, path) = write_probe_config("clean.toml", "startup_autorun = true\n");
    assert_eq!(retired_net_window_notice_for(Some(path.into()), None), None);
}

/// 退役键不许静默吃掉（ADR-031）；探针认键存在，不把值类型绑死为 bool。
#[test]
fn retired_switch_probe_reports_boolean_and_string_values() {
    for (name, value) in [("boolean.toml", "false"), ("string.toml", "\"false\"")] {
        let (_dir, path) =
            write_probe_config(name, &format!("net_window_collection = {value}\n"));
        let notice =
            retired_net_window_notice_for(Some(path.into()), None).expect("退役配置键要出声");
        assert!(notice.contains("net_window_collection"), "{notice}");
        assert!(notice.contains(value), "{notice}");
        assert!(notice.contains("ADR-031"), "{notice}");
    }
}

/// 其他扩展字段坏掉时，原始 TOML 仍可独立探出退役键。
#[test]
fn retired_switch_probe_survives_other_extension_type_errors() {
    let (_dir, path) = write_probe_config(
        "wrong-extension-type.toml",
        "data_batch_workers = \"many\"\nnet_window_collection = 7\n",
    );
    let notice = retired_net_window_notice_for(Some(path.into()), None)
        .expect("其他字段类型错误不能吞掉退役键");
    assert!(notice.contains("net_window_collection = 7"), "{notice}");
}

#[test]
fn retired_switch_probe_reports_invalid_toml_instead_of_calling_it_clean() {
    let (_dir, path) = write_probe_config("invalid.toml", "net_window_collection = [\n");
    let notice = retired_net_window_notice_for(Some(path.into()), None)
        .expect("非法 TOML 必须显式报告探测失败");
    assert!(notice.contains("探测失败"), "{notice}");
    assert!(notice.contains("解析"), "{notice}");
}

/// 元数据门第二档的开关退役之后（S6 定稿 2026-09-17）不许静默吃掉：设成 `false` 的那一份
/// 字面意思与实际行为相反，静默就是一张停在旧形状上的网格。配置与环境变量两个来源都要出声。
#[test]
fn the_retired_unread_attribute_switch_is_never_swallowed_in_silence() {
    let (_dir, clean) = write_probe_config("tier-clean.toml", "startup_autorun = true\n");
    assert_eq!(
        retired_unread_attribute_tier_notice_for(Some(clean.into()), None),
        None
    );

    for value in ["false", "true", "\"false\""] {
        let (_dir, path) = write_probe_config(
            &format!("tier-{}.toml", value.trim_matches('"')),
            &format!("model_skip_unread_attribute_changes = {value}\n"),
        );
        let notice = retired_unread_attribute_tier_notice_for(Some(path.into()), None)
            .expect("退役配置键要出声");
        assert!(
            notice.contains("model_skip_unread_attribute_changes"),
            "{notice}"
        );
        assert!(notice.contains(value), "{notice}");
    }

    let (_dir, path) = write_probe_config("tier-env.toml", "startup_autorun = true\n");
    let notice =
        retired_unread_attribute_tier_notice_for(Some(path.into()), Some(OsStr::new("1")))
            .expect("环境变量也要出声");
    assert!(
        notice.contains(RETIRED_MODEL_SKIP_UNREAD_ATTRIBUTE_CHANGES_ENV),
        "{notice}"
    );
}

/// ADR-085 D4：执行范围缓存的 TTL 退役后，设着这个变量要出声（设成空白也算设了），没设就一个字不说。
#[test]
fn a_retired_scope_cache_env_is_named_not_swallowed() {
    assert_eq!(retired_scope_cache_notice_for(None), None);
    for value in ["0", "300", ""] {
        let notice =
            retired_scope_cache_notice_for(Some(OsStr::new(value))).expect("设着就要出声");
        assert!(notice.contains(RETIRED_SCOPE_CACHE_SECS_ENV), "{notice}");
        assert!(
            notice.contains(&format!("{value:?}")),
            "要念出原值: {notice}"
        );
        assert!(notice.contains("ADR-085"), "{notice}");
    }
}

/// 没配就是「用默认」，两种没配（缺文件 / 缺键）都不许被读成错误：
/// 单测与探针环境没有配置文件，最小部署的配置里也不会有这个键。
#[test]
fn geometry_workers_probe_reads_absence_as_default_not_error() {
    let dir = tempfile::tempdir().expect("temp config dir");
    let missing = dir.path().join("missing-DbOption");
    assert_eq!(
        probe_geometry_workers_config(Some(missing.into())),
        Ok(None)
    );

    let (_dir, path) = write_probe_config("no-key.toml", "startup_autorun = true\n");
    assert_eq!(probe_geometry_workers_config(Some(path.into())), Ok(None));
}

#[test]
fn geometry_workers_probe_accepts_positive_integers() {
    for (value, expected) in [("1", 1_usize), ("4", 4), ("96", 96)] {
        let (_dir, path) =
            write_probe_config("geometry.toml", &format!("geometry_workers = {value}\n"));
        assert_eq!(
            probe_geometry_workers_config(Some(path.into())),
            Ok(Some(expected))
        );
    }
}

/// specs/023 兼容性条款：未知值必须启动失败，不是静默回退。这个键的默认值
/// 随机器变（物理核数），静默回退会让「配了 1 做回滚」这种操作无声失效。
#[test]
fn geometry_workers_probe_rejects_everything_that_is_not_a_positive_integer() {
    for bad in ["0", "-2", "\"many\"", "true", "4.5", "[4]"] {
        let (_dir, path) =
            write_probe_config("geometry-bad.toml", &format!("geometry_workers = {bad}\n"));
        let error = probe_geometry_workers_config(Some(path.into()))
            .expect_err(&format!("geometry_workers = {bad} 必须被拒绝"));
        assert!(error.contains("geometry_workers"), "{error}");
        assert!(error.contains("specs/023"), "{error}");
    }
}

/// 文件在但读不动（非法 TOML）同样是错误，不能折叠成「没配置」。
#[test]
fn geometry_workers_probe_reports_invalid_toml_instead_of_defaulting() {
    let (_dir, path) = write_probe_config("geometry-invalid.toml", "geometry_workers = [\n");
    let error =
        probe_geometry_workers_config(Some(path.into())).expect_err("非法 TOML 必须报错");
    assert!(error.contains("解析"), "{error}");
}

/// 与退役键探针同一套路径候选：无后缀配置名回落 `.toml`。
#[test]
fn geometry_workers_probe_tries_the_literal_path_then_toml_suffix() {
    let dir = tempfile::tempdir().expect("temp config dir");
    let stem = dir.path().join("DbOption-geometry");
    fs::write(stem.with_extension("toml"), "geometry_workers = 2\n")
        .expect("write suffixed temp config");
    assert_eq!(
        probe_geometry_workers_config(Some(stem.into())),
        Ok(Some(2))
    );
}

#[test]
fn retired_switch_probe_reports_a_missing_config_instead_of_calling_it_clean() {
    let dir = tempfile::tempdir().expect("temp config dir");
    let missing = dir.path().join("missing-DbOption");
    let notice = retired_net_window_notice_for(Some(missing.into()), None)
        .expect("配置不存在必须显式报告探测失败");
    assert!(notice.contains("探测失败"), "{notice}");
    assert!(notice.contains("找不到配置文件"), "{notice}");
}

#[test]
fn retired_switch_probe_tries_the_literal_path_then_toml_suffix() {
    let dir = tempfile::tempdir().expect("temp config dir");
    let stem = dir.path().join("DbOption-probe");
    fs::write(
        stem.with_extension("toml"),
        "net_window_collection = true\n",
    )
    .expect("write suffixed temp config");
    let notice = retired_net_window_notice_for(Some(stem.into()), None)
        .expect("无后缀配置名必须回落 .toml");
    assert!(notice.contains("net_window_collection = true"), "{notice}");
}

#[test]
fn retired_switch_probe_reports_environment_and_config_together() {
    let (_dir, path) = write_probe_config("both.toml", "net_window_collection = false\n");
    let notice = retired_net_window_notice_for(Some(path.into()), Some(OsStr::new("")))
        .expect("配置与空环境变量都要出声");
    assert!(notice.contains("net_window_collection = false"), "{notice}");
    assert!(notice.contains(RETIRED_NET_WINDOW_ENV), "{notice}");
    assert!(notice.contains("\"\""), "空环境变量也算已设置: {notice}");
}

#[cfg(windows)]
#[test]
fn retired_switch_probe_reports_a_non_unicode_environment_value() {
    use std::os::windows::ffi::OsStringExt;

    let (_dir, path) = write_probe_config("clean.toml", "startup_autorun = true\n");
    let raw = OsString::from_wide(&[0xD800]);
    let notice = retired_net_window_notice_for(Some(path.into()), Some(raw.as_os_str()))
        .expect("非 Unicode 环境变量也算已设置");
    assert!(notice.contains(RETIRED_NET_WINDOW_ENV), "{notice}");
    assert!(notice.contains("环境变量"), "{notice}");
}

/// 退役告警必须同时挂在二进制 `run_cli` 和 Python `full_init` 上——后者自称
/// 对齐前者前置段，live A/B / testbed 走的就是它。只钉 `retired_net_window_message`
/// 钉不住接线。
#[test]
fn both_startup_paths_report_the_retired_net_window_switch() {
    let cli = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs"));
    let py = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/python/src/exec_api.rs"
    ));
    let needle = concat!("retired_net_", "window_notice");
    let run_cli = cli
        .split_once("pub async fn run_cli(")
        .expect("run_cli 必须存在")
        .1
        .split_once("pub async fn run_app(")
        .expect("run_cli 结束边界必须存在")
        .0;
    let full_init = py
        .split_once("pub fn full_init(")
        .expect("full_init 必须存在")
        .1
        .split_once("\n#[pyfunction]")
        .expect("full_init 结束边界必须存在")
        .0;
    assert!(
        run_cli.contains(needle),
        "run_cli 必须把退役开关打成有声告警"
    );
    assert!(
        full_init.contains(needle),
        "full_init 不得把退役开关静默吃掉"
    );
}

#[test]
fn all_startup_paths_report_the_retired_spatial_compute_switch() {
    let cli = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs"));
    let py = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/python/src/exec_api.rs"
    ));
    let store_notices = cli
        .split_once("fn print_store_mode_notices_once()")
        .expect("print_store_mode_notices_once 必须存在")
        .1
        .split_once("fn instance_lock_skip_reason(")
        .expect("print_store_mode_notices_once 结束边界必须存在")
        .0;
    let banner = cli
        .split_once("fn print_startup_complete_banner(")
        .expect("print_startup_complete_banner 必须存在")
        .1
        .split_once("async fn connect_in_memory_store(")
        .expect("print_startup_complete_banner 结束边界必须存在")
        .0;
    let full_init = py
        .split_once("pub fn full_init(")
        .expect("full_init 必须存在")
        .1
        .split_once("\n#[pyfunction]")
        .expect("full_init 结束边界必须存在")
        .0;
    assert!(
        store_notices.contains("retired_spatial_compute_notice"),
        "print_store_mode_notices_once 必须在分臂前把退役 AIOS_SPATIAL_COMPUTE 打成有声告警"
    );
    assert!(
        banner.contains("room_membership_notices"),
        "启动横幅必须复述 room_membership_notices（含退役 AIOS_SPATIAL_COMPUTE 点名）"
    );
    assert!(
        full_init.contains("retired_spatial_compute_notice"),
        "full_init 不得把退役 AIOS_SPATIAL_COMPUTE 静默吃掉"
    );
}

#[test]
fn resolves_windows_asset_root_and_ignores_empty_value() {
    assert_eq!(
        meshes_dir_from_asset_root(Some(OsString::from(r"C:\Legacy Assets"))),
        Some(PathBuf::from(r"C:\Legacy Assets").join("meshes"))
    );
    assert_eq!(meshes_dir_from_asset_root(Some(OsString::from("  "))), None);
}

/// 网格目录的三级优先级（ADR-068 D7）：`PLANT_ASSET_ROOT` 压过配置 `meshes_path`，配置压过
/// `asset_root()` 兜底；空白一律当没设。这是 f13 那次「生成写 `<ws>\meshes`、房间去 `<ws>\assets\meshes`
/// 找」分家的对照物——三处读法现在只剩这一个函数，它的优先级就是全仓的优先级。
#[test]
fn meshes_dir_prefers_asset_root_then_configured_path_then_fallback() {
    let fallback = || PathBuf::from(r"D:\run\assets");
    assert_eq!(
        resolve_meshes_dir(
            Some(OsString::from(r"D:\run\assets")),
            Some(r"D:/run/meshes"),
            fallback
        ),
        PathBuf::from(r"D:\run\assets").join("meshes"),
        "环境变量在，配置里的 meshes_path 不再各算各的"
    );
    assert_eq!(
        resolve_meshes_dir(Some(OsString::from("  ")), Some(r"D:/run/meshes"), fallback),
        PathBuf::from(r"D:/run/meshes"),
        "空白环境变量当没设，配置生效"
    );
    assert_eq!(
        resolve_meshes_dir(None, Some("   "), fallback),
        PathBuf::from(r"D:\run\assets").join("meshes"),
        "配置留空白也当没配，落到 asset_root()/meshes"
    );
    assert_eq!(
        resolve_meshes_dir(None, None, fallback),
        PathBuf::from(r"D:\run\assets").join("meshes")
    );
}

/// 配置被环境变量压掉时必须出声；两边同一个目录、或者根本没配 `meshes_path`，不出声。
#[test]
fn meshes_dir_notice_only_when_the_configured_path_is_overridden() {
    let notice = meshes_dir_notice_for(
        Some(OsString::from(r"D:\run\assets")),
        Some(r"D:\run\meshes"),
    )
    .expect("被压掉要点名");
    assert!(notice.contains("meshes_path"), "{notice}");
    assert!(notice.contains("PLANT_ASSET_ROOT"), "{notice}");
    let folded = notice.replace('\\', "/");
    assert!(
        folded.contains("D:/run/assets/meshes"),
        "{notice}"
    );
    assert_eq!(
        meshes_dir_notice_for(
            Some(OsString::from(r"D:\run\assets")),
            Some(r"D:\run\assets\meshes")
        ),
        None,
        "同一个目录不算被压"
    );
    assert_eq!(
        meshes_dir_notice_for(Some(OsString::from(r"D:\run\assets")), None),
        None
    );
    assert_eq!(meshes_dir_notice_for(None, Some(r"D:\run\meshes")), None);
}

/// `apply_asset_root` 只是把解析口的答案写回 `meshes_path`，不另有一套算法：
/// 没设环境变量时它落的就是解析口的兜底 / 配置值，而不是保留 `None`。
#[test]
fn apply_asset_root_materializes_the_resolver_answer() {
    let mut option = DbOption::default();
    option.meshes_path = Some(r"D:\somewhere\meshes".into());
    let applied = apply_asset_root(option.clone());
    assert_eq!(
        applied.meshes_path.as_deref().map(PathBuf::from),
        Some(meshes_dir_of(&option)),
        "写回的必须与 meshes_dir_of 同一个答案"
    );
}

/// 全仓拿网格目录只许经 `options::meshes_dir*`——`get_meshes_path()` 只认配置里的 `meshes_path`，
/// 与 `PLANT_ASSET_ROOT` 那一层覆盖各算各的，正是 2026-09-19 房间面板预热全缺的根因。
/// `clippy.toml` 的 `disallowed-methods` 在 clippy 侧守同一件事；这里在 `cargo test` 侧再守一次，
/// 免得只跑测试的机器放它过去。
#[test]
fn meshes_dir_is_the_only_resolver() {
    fn walk(dir: &Path, offenders: &mut Vec<String>) {
        for entry in fs::read_dir(dir).expect("src 可读") {
            let path = entry.expect("目录项可读").path();
            if path.is_dir() {
                walk(&path, offenders);
                continue;
            }
            if path.extension().and_then(OsStr::to_str) != Some("rs") {
                continue;
            }
            let is_options_rs = path.file_name().and_then(OsStr::to_str) == Some("options.rs")
                && path
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(OsStr::to_str)
                    == Some("src");
            let is_options_tests = path.file_name().and_then(OsStr::to_str) == Some("tests.rs")
                && path
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(OsStr::to_str)
                    == Some("options");
            if is_options_rs || is_options_tests {
                continue;
            }
            let source = fs::read_to_string(&path).expect("源码可读");
            for (index, line) in source.lines().enumerate() {
                if line.contains("get_meshes_path(") && !line.trim_start().starts_with("//") {
                    offenders.push(format!(
                        "{}:{}: {}",
                        path.display(),
                        index + 1,
                        line.trim()
                    ));
                }
            }
        }
    }
    let mut offenders = Vec::new();
    walk(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut offenders,
    );
    assert!(
        offenders.is_empty(),
        "网格目录只许经 options::meshes_dir / meshes_dir_for / meshes_dir_of 拿（ADR-068 D7）：\n{}",
        offenders.join("\n")
    );
}

#[test]
fn extension_fields_follow_the_core_db_option_override() {
    assert_eq!(
        ext_config_name(Some(OsString::from(r"C:\runs\fixture\DbOption"))),
        r"C:\runs\fixture\DbOption"
    );
    assert_eq!(ext_config_name(Some(OsString::from("  "))), "DbOption");
    assert_eq!(ext_config_name(None), "DbOption");
}

/// 三段校审配置必须读得动，而且键名就是 TOML 里那几个字。
/// 读不动会整张扩展表一起回落（[`loaded_from`]），届时 `http_api_addr` 一并失效
/// ——所以这三段的解析要单独钉一次。
#[test]
fn the_three_review_sections_parse_from_their_toml_tables() {
    let fields: DbOptionExtFields = toml::from_str(
        r#"
http_api_addr = "0.0.0.0:8022"

[review_auth]
enabled = false
debug_project_id = "p-1"
debug_user_id = "u-1"
debug_role = "jd"

[platform_auth]
enabled = false
debug_token = "dev-token"
review_web_base_url = "http://123.57.182.243"

[review_attachments]
dir = "review_attachments"
"#,
    )
    .expect("三段配置必须解析得动");

    assert_eq!(fields.http_api_addr.as_deref(), Some("0.0.0.0:8022"));
    let review_auth = fields.review_auth.expect("[review_auth]");
    assert!(!review_auth.enabled());
    assert_eq!(review_auth.debug_project_id(), "p-1");
    assert_eq!(review_auth.debug_user_id(), "u-1");
    assert_eq!(review_auth.debug_role(), "jd");
    let platform_auth = fields.platform_auth.expect("[platform_auth]");
    assert!(!platform_auth.enabled());
    assert_eq!(platform_auth.debug_token(), "dev-token");
    assert_eq!(
        platform_auth.review_web_base_url(),
        Some("http://123.57.182.243")
    );
    assert_eq!(
        fields
            .review_attachments
            .expect("[review_attachments]")
            .dir(),
        "review_attachments"
    );
}

/// 没写这三段时的取值必须与旧端 `jwt_auth.rs` 的 `Default` 逐字相同——
/// 前端只换一个后端地址就该照常登录（移植计划 G4）。鉴权**缺省开启**这一条尤其
/// 不能松：漏写一段配置就等于把校审接口敞开，属于配置层的静默失效。
#[test]
fn missing_review_sections_fall_back_to_the_legacy_defaults() {
    let review_auth = ReviewAuthSection::default();
    assert!(review_auth.enabled(), "缺省必须是开着的");
    assert_eq!(review_auth.debug_project_id(), "debug-project");
    assert_eq!(review_auth.debug_user_id(), "designer_001");
    assert_eq!(review_auth.debug_role(), "sj");

    let platform_auth = PlatformAuthSection::default();
    assert!(platform_auth.enabled(), "缺省必须是开着的");
    assert_eq!(platform_auth.debug_token(), "");
    assert_eq!(platform_auth.review_web_base_url(), None);

    assert_eq!(
        ReviewAttachmentsSection::default().dir(),
        "review_attachments"
    );
}

/// 空串 / 纯空白是「还没填」，不是「填了一个空值」。尤其 `review_web_base_url`：
/// 当成配了会让 `embed-url` 回给 PMS 一个空地址，而那一级本该继续往下回退。
#[test]
fn blank_review_settings_are_treated_as_unset() {
    let section = PlatformAuthSection {
        review_web_base_url: Some("   ".to_string()),
        debug_token: None,
        enabled: None,
    };
    assert_eq!(section.review_web_base_url(), None);

    let attachments = ReviewAttachmentsSection {
        dir: Some(String::new()),
    };
    assert_eq!(attachments.dir(), "review_attachments");
}

/// 上传落盘与 `/files/review_attachments` 静态服务共用这一个解析：相对名挂在
/// asset_root 下，绝对路径原样用（附件盘与模型资源分开部署的现场）。
#[test]
fn attachment_dir_resolves_under_the_asset_root_unless_absolute() {
    let asset_root = Path::new(r"C:\plant\assets");
    assert_eq!(
        review_attachments_dir_under(asset_root, "review_attachments"),
        asset_root.join("review_attachments")
    );
    assert_eq!(
        review_attachments_dir_under(asset_root, " review_attachments "),
        asset_root.join("review_attachments")
    );
    let absolute = if cfg!(windows) {
        r"D:\review-files"
    } else {
        "/srv/review-files"
    };
    assert_eq!(
        review_attachments_dir_under(asset_root, absolute),
        PathBuf::from(absolute)
    );
}

/// 逃生门必须是**显式**的：没设、设成空、设成拼错的值，一律不放行。
/// 放行条件写宽一格，就等于默认允许校审数据落在重启即空的库上（判据 A9）。
#[test]
fn the_ephemeral_store_escape_hatch_only_opens_on_an_explicit_yes() {
    assert_eq!(parse_bool_flag("1"), Some(true));
    assert_eq!(parse_bool_flag("true"), Some(true));
    assert_eq!(parse_bool_flag("on"), Some(true));
    assert_eq!(parse_bool_flag("0"), Some(false));
    assert_eq!(parse_bool_flag("off"), Some(false));
    assert_eq!(parse_bool_flag(""), None, "没设不是放行");
    assert_eq!(parse_bool_flag("ture"), None, "拼错不是放行");
    assert_eq!(parse_bool_flag("yes please"), None);
    assert_eq!(
        REVIEW_ALLOW_EPHEMERAL_STORE_ENV, "PLANT_REVIEW_ALLOW_EPHEMERAL_STORE",
        "变量名进了 ADR-075 与启动横幅，改名要三处一起改"
    );
}

/// 实时历史查询的有界配置（Requirement 6.9 / 7.1 / 7.2）：区间内照用、边界值合法、越界回落缺省并留原值。
#[test]
fn a_bounded_setting_keeps_in_range_values_and_falls_back_on_out_of_range() {
    let ok = |value| BoundedSetting {
        value,
        rejected: None,
    };
    assert_eq!(bounded_setting(None, 1, 64, 4), ok(4), "没写 = 缺省");
    assert_eq!(bounded_setting(Some(1), 1, 64, 4), ok(1), "下界合法");
    assert_eq!(bounded_setting(Some(64), 1, 64, 4), ok(64), "上界合法");
    assert_eq!(
        bounded_setting(Some(0), 0, 1024, 32),
        ok(0),
        "min 为 0 时 0 合法"
    );
    assert_eq!(
        bounded_setting(Some(0), 1, 64, 4),
        BoundedSetting {
            value: 4,
            rejected: Some(0)
        },
        "低于下界回落缺省"
    );
    assert_eq!(
        bounded_setting(Some(601), 1, 600, 60),
        BoundedSetting {
            value: 60,
            rejected: Some(601)
        },
        "高于上界回落缺省"
    );
    assert_eq!(bounded_setting(Some(-1), 0, 64, 4).rejected, Some(-1));
    assert_eq!(MODEL_HISTORY_REALTIME_CONCURRENCY_RANGE, (1, 64, 4));
    assert_eq!(MODEL_HISTORY_REALTIME_CACHE_RANGE, (0, 1024, 32));
    assert_eq!(MODEL_HISTORY_QUERY_TIMEOUT_SECS_RANGE, (1, 600, 60));
    assert_eq!(MODEL_HISTORY_INPUT_MAX_RANGE, (0, 64, 4));
}

/// 环境变量压过 `DbOption.toml`；环境变量越界或不是整数时回落缺省（不回配置）并给出一句告警。
#[test]
fn a_bounded_setting_env_override_wins_and_bad_values_warn() {
    let range = MODEL_HISTORY_REALTIME_CACHE_RANGE;
    let env = MODEL_HISTORY_REALTIME_CACHE_ENV;
    let key = "model_history_realtime_cache";
    assert_eq!(
        resolve_bounded_setting(key, env, None, None, range),
        (32, None)
    );
    assert_eq!(
        resolve_bounded_setting(key, env, None, Some(8), range),
        (8, None)
    );
    assert_eq!(
        resolve_bounded_setting(key, env, Some(" 0 "), Some(8), range),
        (0, None),
        "环境变量压过配置，0 = 停用"
    );
    assert_eq!(
        resolve_bounded_setting(key, env, Some(""), Some(8), range),
        (8, None),
        "空环境变量当没设"
    );
    let (value, notice) = resolve_bounded_setting(key, env, Some("2000"), Some(8), range);
    assert_eq!(value, 32, "环境变量越界回落缺省");
    let notice = notice.expect("越界要告警");
    assert!(notice.contains(env) && notice.contains("2000"), "{notice}");
    let (value, notice) = resolve_bounded_setting(key, env, None, Some(-3), range);
    assert_eq!(value, 32, "配置越界回落缺省");
    assert!(notice.expect("越界要告警").contains(key));
    let (value, notice) = resolve_bounded_setting(key, env, Some("many"), Some(8), range);
    assert_eq!(value, 32, "非整数回落缺省");
    assert!(notice.is_some());
    assert_eq!(
        MODEL_HISTORY_REALTIME_CONCURRENCY_ENV,
        "AIOS_MODEL_HISTORY_REALTIME_CONCURRENCY"
    );
    assert_eq!(
        MODEL_HISTORY_REALTIME_CACHE_ENV,
        "AIOS_MODEL_HISTORY_REALTIME_CACHE"
    );
    assert_eq!(
        MODEL_HISTORY_QUERY_TIMEOUT_SECS_ENV,
        "AIOS_MODEL_HISTORY_QUERY_TIMEOUT_SECS"
    );
    assert_eq!(MODEL_HISTORY_INPUT_MAX_ENV, "AIOS_MODEL_HISTORY_INPUT_MAX");
}

/// d-149 / ADR-082 D5：两道按数量的内存闸的裁决——环境变量是合法非负整数就压过配置，拼错了当没设
/// （回配置），配置没写 = 默认值（50,000 根 / 200,000 条，2026-09-20 mem 档实测定的），任何一层写 0 = 不限；
/// 两个变量名进了 DbOption.toml 的注释与 ADR-082，改名要一起改。
#[test]
fn a_count_limit_takes_a_valid_env_override_falls_back_to_config_then_to_the_default() {
    assert_eq!(effective_count_limit(None, None, 9), 9, "没写 = 默认值");
    assert_eq!(
        effective_count_limit(None, Some(20_000), 9),
        20_000,
        "配置说了算"
    );
    assert_eq!(
        effective_count_limit(None, Some(0), 9),
        0,
        "配置写 0 = 不限，不回默认"
    );
    assert_eq!(
        effective_count_limit(Some("5"), Some(20_000), 9),
        5,
        "环境变量压过配置"
    );
    assert_eq!(
        effective_count_limit(Some(" 7 "), None, 9),
        7,
        "两边的空白不算"
    );
    assert_eq!(
        effective_count_limit(Some("0"), Some(20_000), 9),
        0,
        "环境变量给 0 = 现场关掉上限"
    );
    assert_eq!(
        effective_count_limit(Some("-1"), Some(20_000), 9),
        20_000,
        "负数拼错了当没设"
    );
    assert_eq!(
        effective_count_limit(Some("many"), Some(20_000), 9),
        20_000,
        "非数字当没设"
    );
    assert_eq!(effective_count_limit(Some(""), None, 9), 9);
    assert_eq!(MODEL_OVERLAY_MAX_ROOTS_DEFAULT, 50_000);
    assert_eq!(MODEL_ELEMENT_CACHE_MAX_ENTRIES_DEFAULT, 200_000);
    assert_eq!(
        MODEL_GENERATION_INPUT_MAX_DBNUMS_DEFAULT, 0,
        "ADR-084 D3：先 0 不限落地，真机量过每窗重开代价再定"
    );
    assert_eq!(MODEL_OVERLAY_MAX_ROOTS_ENV, "AIOS_MODEL_OVERLAY_MAX_ROOTS");
    assert_eq!(
        MODEL_ELEMENT_CACHE_MAX_ENTRIES_ENV,
        "AIOS_MODEL_ELEMENT_CACHE_MAX_ENTRIES"
    );
    assert_eq!(
        MODEL_GENERATION_INPUT_MAX_DBNUMS_ENV,
        "AIOS_MODEL_GENERATION_INPUT_MAX_DBNUMS"
    );
    assert_eq!(MODEL_HISTORICAL_SNAPSHOTS_MAX_DEFAULT, 16);
    assert_eq!(
        MODEL_HISTORICAL_SNAPSHOTS_MAX_ENV,
        "AIOS_MODEL_HISTORICAL_SNAPSHOTS_MAX"
    );
    // 整库重排的次数上限走同一条裁决：没写 = 3，环境变量压过配置，0 = 不限。
    assert_eq!(MODEL_WHOLE_LIBRARY_RETRY_LIMIT_DEFAULT, 3);
    assert_eq!(
        MODEL_WHOLE_LIBRARY_RETRY_LIMIT_ENV,
        "AIOS_MODEL_WHOLE_LIBRARY_RETRY_LIMIT"
    );
    assert_eq!(
        effective_count_limit(None, None, MODEL_WHOLE_LIBRARY_RETRY_LIMIT_DEFAULT),
        3
    );
    assert_eq!(
        effective_count_limit(Some("5"), Some(2), MODEL_WHOLE_LIBRARY_RETRY_LIMIT_DEFAULT),
        5
    );
    assert_eq!(
        effective_count_limit(Some("0"), Some(2), MODEL_WHOLE_LIBRARY_RETRY_LIMIT_DEFAULT),
        0,
        "0 = 不限：整库重排败多少次都不因为次数停"
    );
}
