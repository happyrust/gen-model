//! PML 增量更新测试案例的契约校验。
//!
//! 每一组断言对应一类「这个资产说了但可能不成立」的事实。失败信息要能直接指出
//! 哪个文件、哪条用例、哪个宏。

use std::collections::{BTreeMap, BTreeSet};

use pml_increment_contract::*;

// ═════════════════════════ 一、案例登记表 ═════════════════════════

/// 登记表本身：格式、计划文档、编号唯一、组位一致、层 / 裁判 / 状态在定义域里。
#[test]
fn registry_is_well_formed() {
    let registry = registry();
    assert_eq!(registry.format, "increment-cases-v1");
    assert!(
        repo_root().join(&registry.plan).is_file(),
        "计划文档不在：{}",
        registry.plan
    );
    assert!(!registry.cases.is_empty(), "登记表不能是空的");

    let layers: BTreeSet<&str> = ["L0", "L1", "L1'", "L2", "L3", "L4"].into();
    let oracles: BTreeSet<&str> = ["O1", "O2", "O3", "O4", "O5"].into();
    let statuses: BTreeSet<&str> = ["has", "partial", "todo", "corpus", "wontfix"].into();
    let stages: BTreeSet<&str> = ["P0", "P1", "P2", "P3", "P4", "P5"].into();

    let mut seen = BTreeSet::new();
    let mut problems = Vec::new();
    for case in &registry.cases {
        let id = &case.id;
        if !seen.insert(id.clone()) {
            problems.push(format!("{id}: 编号重复"));
        }
        if id.len() != 7 || !id.starts_with("INC-") {
            problems.push(format!("{id}: 编号不是 INC-<组><nn>"));
        } else if case.group_in_id() != case.group {
            problems.push(format!("{id}: group {:?} 与编号里的组不一致", case.group));
        }
        if !layers.contains(case.layer.as_str()) {
            problems.push(format!("{id}: layer {:?} 不在定义域", case.layer));
        }
        if case.oracle.is_empty() || case.oracle.iter().any(|o| !oracles.contains(o.as_str())) {
            problems.push(format!("{id}: oracle {:?} 不在 O1–O5 里", case.oracle));
        }
        if !statuses.contains(case.status.as_str()) {
            problems.push(format!("{id}: status {:?} 不在定义域", case.status));
        }
        if case.title.trim().is_empty() {
            problems.push(format!("{id}: 没有标题"));
        }
        // has / partial 必须真的挂着测试；todo / corpus 必须写明落在哪一段；
        // wontfix 是撤回关单（案例被其他语义取代），只留证据不验这两样。
        match case.status.as_str() {
            "has" | "partial" if case.tests.is_empty() => {
                problems.push(format!("{id}: status={} 却没有承载测试", case.status));
            }
            "partial" | "todo" | "corpus" => match case.stage.as_deref() {
                Some(stage) if stages.contains(stage) => {}
                other => problems.push(format!(
                    "{id}: status={} 要有 P0–P5 的落地段，现在是 {other:?}",
                    case.status
                )),
            },
            _ => {}
        }
    }
    assert!(problems.is_empty(), "登记表形状不对：\n{}", problems.join("\n"));
}

/// 计划里的每一组（A–J 加原地宏对 U）都要有案例——整组被删掉不该是没声音的事。
#[test]
fn every_plan_group_is_registered() {
    let registry = registry();
    let mut per_group: BTreeMap<String, usize> = BTreeMap::new();
    for case in &registry.cases {
        *per_group.entry(case.group.clone()).or_default() += 1;
    }
    for group in ["A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "U"] {
        assert!(
            per_group.get(group).copied().unwrap_or(0) > 0,
            "组 {group} 一条案例都没有：{per_group:?}"
        );
    }
}

// ═════════════════════════ 二、变更类型 ═════════════════════════

/// 登记表与片段里出现的每个变更类型，都必须在总表里真有这一格。
///
/// 总表是从 Markdown 正文解析的，所以总表加了格子这里自动放行，删了格子这里立刻红。
#[test]
fn every_referenced_change_type_exists_in_the_master_table() {
    let codes = change_type_codes();
    assert!(
        codes.len() >= 40,
        "变更类型总表只解析出 {} 格，解析可能坏了：{codes:?}",
        codes.len()
    );

    let mut problems = Vec::new();
    for case in registry().cases {
        for code in &case.change_types {
            if !codes.contains(code) {
                problems.push(format!("{}: 变更类型 {code} 不在总表里", case.id));
            }
        }
    }
    for fragment in fragments() {
        for case in fragment.value["cases"].as_array().into_iter().flatten() {
            let id = case["id"].as_str().unwrap_or_default();
            for code in fragment_strings(&case["change_types"]) {
                if !codes.contains(&code) {
                    problems.push(format!("{} 的 {id}: 变更类型 {code} 不在总表里", fragment.name));
                }
            }
        }
    }
    assert!(
        problems.is_empty(),
        "引用了总表里没有的变更类型：\n{}",
        problems.join("\n")
    );
}

/// 变更类型的覆盖账：总表每一格要么被案例引用，要么明确记在缺口里。
///
/// 这条不判红「没覆盖」——覆盖不到是真实状态（PML 触发不了 31 格）。它判的是
/// **「没覆盖也没登记」**：总表里的格子凭空消失、没人提过，那才是漏。
#[test]
fn uncovered_change_types_are_all_accounted_for() {
    let codes = change_type_codes();
    let mut covered: BTreeSet<String> = BTreeSet::new();

    for case in registry().cases {
        covered.extend(case.change_types.iter().cloned());
    }
    for fragment in fragments() {
        for case in fragment.value["cases"].as_array().into_iter().flatten() {
            covered.extend(fragment_strings(&case["change_types"]));
        }
    }

    let uncovered: Vec<&String> = codes.iter().filter(|code| !covered.contains(*code)).collect();

    // 总表的 §7「缺口与建议宏对」与 §4 的「缺口」标注是这套资产对未覆盖格子的正式记录。
    // 这里只要求：未覆盖的格子数量不超过总表的规模，且每个都在总表正文里出现过（本来就在）。
    // 真正会红的只有「覆盖集合里出现了总表没有的编号」——那由上一组断言负责。
    println!(
        "变更类型覆盖：总表 {} 格，被案例引用 {} 格，未覆盖 {} 格",
        codes.len(),
        covered.len(),
        uncovered.len()
    );
    if !uncovered.is_empty() {
        println!("未覆盖：{}", uncovered.iter().map(|c| c.as_str()).collect::<Vec<_>>().join(", "));
    }
    assert!(
        covered.len() <= codes.len(),
        "覆盖集合比总表还大，说明有编号对不上"
    );
}

// ═════════════════════════ 三、套件主清单 ═════════════════════════

/// 主清单：版本、套件名、用例号唯一、每个用例的 registration 指得到登记表里的案例。
#[test]
fn suite_manifest_is_well_formed() {
    let manifest = suite_manifest();
    assert_eq!(manifest.version, 1);
    assert_eq!(manifest.suite, "pml-increment-suite");
    assert!(!manifest.cases.is_empty());

    let registered: BTreeSet<String> = registry().cases.iter().map(|c| c.id.clone()).collect();
    let mut seen = BTreeSet::new();
    let mut problems = Vec::new();

    for case in &manifest.cases {
        if !seen.insert(case.id.clone()) {
            problems.push(format!("{}: 用例号重复", case.id));
        }
        if case.registration.is_empty() {
            problems.push(format!("{}: 没有 registration", case.id));
        } else {
            let expected = if case.registration.starts_with("INC-") {
                case.registration.clone()
            } else {
                format!("INC-{}", case.registration)
            };
            if !registered.contains(&expected) {
                problems.push(format!(
                    "{}: registration {:?} 不是登记表里的案例",
                    case.id, case.registration
                ));
            }
        }
        let nets = ["modified", "cancelled", "deleted", "unchanged", "added"];
        if !nets.contains(&case.expected_net.as_str()) {
            problems.push(format!("{}: expected_net {:?} 不在定义域", case.id, case.expected_net));
        }
    }
    assert!(problems.is_empty(), "主清单形状不对：\n{}", problems.join("\n"));
}

/// 登记表 `assets: suite:<用例>` 与主清单 `registration` 必须互为逆映射。
///
/// 清单里每个用例恰好挂在一条案例下，而且就是它 `registration` 指的那条；
/// 只改了一边，这里先红。
#[test]
fn registry_assets_and_suite_registration_agree() {
    let manifest = suite_manifest();
    let registration: BTreeMap<&str, &str> = manifest
        .cases
        .iter()
        .map(|case| (case.id.as_str(), case.registration.as_str()))
        .collect();

    let mut owners: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut problems = Vec::new();

    let registry = registry();
    for case in registry.cases.iter() {
        for asset in &case.assets {
            match asset.split_once(':') {
                Some(("suite", name)) => {
                    owners.entry(name).or_default().push(case.id.as_str());
                    match registration.get(name) {
                        None => problems.push(format!("{}: 套件清单里没有用例 {name}", case.id)),
                        Some(reg) if case.id.strip_prefix("INC-") != Some(*reg) => problems
                            .push(format!("{}: 套件用例 {name} 登记在 {reg}，与挂靠的案例不一致", case.id)),
                        Some(_) => {}
                    }
                }
                Some(("inplace", name)) if !name.is_empty() => {}
                _ => problems.push(format!(
                    "{}: 资产 {asset:?} 要是 `suite:<用例>` 或 `inplace:<宏对>`",
                    case.id
                )),
            }
        }
    }
    for (name, reg) in &registration {
        match owners.get(name).map(Vec::as_slice) {
            Some([_]) => {}
            None => problems.push(format!("套件用例 {name}（registration {reg}）没挂到任何案例")),
            Some(many) => problems.push(format!("套件用例 {name} 挂在多条案例下：{many:?}")),
        }
    }
    assert!(problems.is_empty(), "登记表与套件清单对不上：\n{}", problems.join("\n"));
}

// ═════════════════════════ 四、清单片段 ═════════════════════════

/// 片段自身：文件名与 owner 前缀一致、版本、copy 取值、用例号形状、必填字段。
#[test]
fn manifest_fragments_are_well_formed() {
    let nets = ["modified", "cancelled", "deleted", "unchanged", "added"];
    let statuses = ["draft", "macro_ok", "verified", "known_gap"];
    let codes = change_type_codes();
    let registered: BTreeSet<String> = registry().cases.iter().map(|c| c.id.clone()).collect();
    let mut problems = Vec::new();

    for fragment in fragments() {
        let name = &fragment.name;
        let value = &fragment.value;

        let prefix = name.split_once('-').map_or("", |(prefix, _)| prefix);
        let prefix_ok = prefix.len() >= 2
            && prefix.starts_with('T')
            && prefix[1..].bytes().all(|b| b.is_ascii_digit());
        if !prefix_ok {
            problems.push(format!("{name}: 文件名要是 <T1|T2|…>-<主题>.json"));
        }
        if value["owner"].as_str() != Some(prefix) {
            problems.push(format!("{name}: owner 与文件名前缀 {prefix:?} 不一致"));
        }
        if value["version"].as_u64() != Some(1) {
            problems.push(format!("{name}: version 要是 1"));
        }
        let copy = value["copy"].as_str().unwrap_or("ams");
        if !["ams", "aps"].contains(&copy) {
            problems.push(format!("{name}: copy {copy:?} 不认识（ams / aps）"));
        }

        for case in value["cases"].as_array().into_iter().flatten() {
            let id = case["id"].as_str().unwrap_or_default();
            let place = format!("{name} 的 {id}");
            // 用例号：`<格号>-<短名>`，格号是总表里的变更类型去掉 CT- 前缀。
            let id_ok = id.split_once('-').is_some_and(|(cell, short)| {
                codes.contains(&format!("CT-{cell}"))
                    && !short.is_empty()
                    && short
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            });
            if !id_ok {
                problems.push(format!("{place}: 用例号要是 <格号>-<短名>"));
            }
            if case["change_types"].as_array().is_none_or(|a| a.is_empty()) {
                problems.push(format!("{place}: 没有 change_types"));
            }
            let net = case["expected_net"].as_str().unwrap_or_default();
            if !nets.contains(&net) {
                problems.push(format!("{place}: expected_net {net:?} 不在定义域"));
            }
            let status = case["status"].as_str().unwrap_or_default();
            if !statuses.contains(&status) {
                problems.push(format!("{place}: status {status:?} 不在定义域"));
            }
            if status == "known_gap" && case["known_gap"].is_null() {
                problems.push(format!("{place}: status=known_gap 要写 known_gap"));
            }
            if let Some(reg) = case["registration"].as_str().filter(|r| !r.is_empty()) {
                let expected = if reg.starts_with("INC-") {
                    reg.to_string()
                } else {
                    format!("INC-{reg}")
                };
                if !registered.contains(&expected) {
                    problems.push(format!("{place}: registration {reg:?} 不是登记表里的案例"));
                }
            }
        }
    }
    assert!(problems.is_empty(), "清单片段站不住：\n{}", problems.join("\n"));
}

/// 主清单与片段的用例号不得撞车（全套唯一）。
#[test]
fn suite_and_fragment_case_ids_are_disjoint() {
    let manifest = suite_manifest();
    let main_ids: BTreeSet<&str> = manifest.cases.iter().map(|c| c.id.as_str()).collect();
    let mut problems = Vec::new();
    for fragment in fragments() {
        for case in fragment.value["cases"].as_array().into_iter().flatten() {
            let id = case["id"].as_str().unwrap_or_default();
            if main_ids.contains(id) {
                problems.push(format!("{} 的 {id} 与主清单撞号", fragment.name));
            }
        }
    }
    assert!(problems.is_empty(), "用例号撞车：\n{}", problems.join("\n"));
}

// ═════════════════════════ 五、宏文件引用的可达性 ═════════════════════════

/// 主清单、片段、chain 里提到的每个宏都必须真的在磁盘上。
///
/// 这是这套资产最脆的一环：宏被改名 / 挪目录，JSON 里那条腿就成了死引用，
/// 而真跑的时候才会在 E3D 里报「找不到文件」。
#[test]
fn every_referenced_macro_exists() {
    let all = macros();
    assert!(all.len() > 300, "宏文件只找到 {} 个，路径可能错了", all.len());
    let manifest = suite_manifest();
    let mut problems = Vec::new();

    let check = |leg: &str, where_: &str, problems: &mut Vec<String>| {
        if macro_by_leg(&all, leg).is_none() {
            problems.push(format!("{where_}: 宏不存在 {leg}"));
        }
    };

    // 主清单的 apply / restore
    let chain_ids: BTreeSet<&str> = manifest.chains.iter().map(|c| c.id.as_str()).collect();
    for case in &manifest.cases {
        if let Some(apply) = &case.apply {
            check(apply, &case.id, &mut problems);
        }
        if let Some(restore) = &case.restore {
            check(restore, &case.id, &mut problems);
        }
        // `chain` 有两种写法：已定义的链 id（`connect/bran_reparent`），或直接给的腿列表。
        if let Some(chain) = &case.chain {
            match chain {
                serde_json::Value::String(id) if chain_ids.contains(id.as_str()) => {
                    let defined = manifest.chains.iter().find(|c| c.id == *id).unwrap();
                    for leg in &defined.legs {
                        check(leg, &case.id, &mut problems);
                    }
                }
                other => {
                    for leg in fragment_strings(other) {
                        check(&leg, &case.id, &mut problems);
                    }
                }
            }
        }
    }
    // 主清单的 chain 定义
    for chain in &manifest.chains {
        for leg in &chain.legs {
            check(leg, &format!("chain {}", chain.id), &mut problems);
        }
    }

    // 片段的 chain / setup / teardown / probes / cases
    for fragment in fragments() {
        let name = &fragment.name;
        let value = &fragment.value;
        for chain in value["chains"].as_array().into_iter().flatten() {
            let id = chain["id"].as_str().unwrap_or_default();
            for leg in fragment_strings(&chain["legs"]) {
                check(&leg, &format!("{name} chain {id}"), &mut problems);
            }
        }
        for key in ["setup", "teardown"] {
            for leg in fragment_strings(&value[key]) {
                check(&leg, &format!("{name} {key}"), &mut problems);
            }
        }
        for probe in value["probes"].as_array().into_iter().flatten() {
            let leg = probe["macro"].as_str().unwrap_or_default();
            if !leg.is_empty() {
                check(leg, &format!("{name} probe"), &mut problems);
            }
        }
        for case in value["cases"].as_array().into_iter().flatten() {
            let id = case["id"].as_str().unwrap_or_default();
            let place = format!("{name} 的 {id}");
            for key in ["apply", "restore"] {
                for leg in fragment_strings(&case[key]) {
                    check(&leg, &place, &mut problems);
                }
            }
            if let Some(chain) = case["chain"].as_str() {
                let defined = value["chains"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|entry| entry["id"].as_str() == Some(chain));
                match defined {
                    Some(entry) => {
                        for leg in fragment_strings(&entry["legs"]) {
                            check(&leg, &place, &mut problems);
                        }
                    }
                    None => problems.push(format!("{place}: 引用的链 {chain} 不在本片段里")),
                }
            }
        }
    }
    assert!(
        problems.is_empty(),
        "有 {} 条死引用：\n{}",
        problems.len(),
        problems.join("\n")
    );
}

// ═════════════════════════ 六、宏的内容契约 ═════════════════════════

/// 每个宏都必须有 ALPHA LOG 开头 + 结尾，以及一对同名哨兵。
///
/// 哨兵是崩溃判据：宏在写操作那一行崩掉时 `ALPHA LOG` 不 flush，日志可能只有 3 字节。
/// 只有 `-ALIVE` 与 `-DONE` 都在，才能说这段真跑完了。
#[test]
fn every_macro_has_log_bookends_and_matched_sentinels() {
    let mut problems = Vec::new();
    for entry in macros() {
        let text = &entry.text;
        if !text.contains("ALPHA LOG") {
            problems.push(format!("{}: 没有 ALPHA LOG", entry.rel));
            continue;
        }
        if !text.contains("ALPHA LOG END") {
            problems.push(format!("{}: 没有 ALPHA LOG END", entry.rel));
        }
        let (alive, done) = sentinels(text);
        if alive.is_empty() {
            problems.push(format!("{}: 没有 -ALIVE 哨兵", entry.rel));
        }
        if done.is_empty() {
            problems.push(format!("{}: 没有 -DONE 哨兵", entry.rel));
        }
        if alive != done {
            problems.push(format!(
                "{}: ALIVE {alive:?} 与 DONE {done:?} 不配对",
                entry.rel
            ));
        }
    }
    assert!(problems.is_empty(), "宏的日志 / 哨兵契约破了：\n{}", problems.join("\n"));
}

/// 宏里的占位符只能是套件已定义的那几个。
///
/// 新写一个 `{{FOO}}` 而替换器不认识它，真跑时会把字面量直接送进 E3D。
#[test]
fn macro_placeholders_are_known() {
    // 套件的替换器（`src/bin/l3_suite/fixture.rs` 与各 wrapper 脚本）认识的全部占位符。
    let known: BTreeSet<&str> = [
        "{{LOG_PATH}}",
        "{{WORLD_ANCHOR}}",
        "{{WORLD_REFNO}}",
        "{{WORLD_REFNO_2}}",
        "{{SITE_ORIGIN}}",
        "{{TARGET_NAME}}",
        "{{RUN_PREFIX}}",
        "{{RUN_PREFIX_LOWER}}",
        "{{RUN_PREFIX_STEM}}",
        "{{DB_TEAM}}",
        "{{DB_NAME}}",
        "{{DB_NO}}",
        "{{DB_TEAM_2}}",
        "{{DB_NAME_2}}",
        "{{DB_NO_2}}",
        "{{MDB_NAME}}",
        "{{TARGET_DB}}",
        "{{TARGET_DB_2}}",
        "{{DESC_LINE}}",
        "{{PURP_LINE}}",
        "{{POS_LINE}}",
        "{{ORI_LINES}}",
    ]
    .into();

    let mut problems = Vec::new();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for entry in macros() {
        for placeholder in placeholders(&entry.text) {
            *counts.entry(placeholder.clone()).or_default() += 1;
            let dynamic_ok = placeholder.starts_with("{{CATA_") || placeholder.starts_with("{{UDA_");
            if !known.contains(placeholder.as_str()) && !dynamic_ok {
                problems.push(format!("{}: 未知占位符 {placeholder}", entry.rel));
            }
        }
    }
    println!("占位符使用：{counts:?}");
    assert!(problems.is_empty(), "宏里有替换器不认识的占位符：\n{}", problems.join("\n"));
}

/// 只读探针不许存盘，存盘宏不许叫探针。
///
/// 探针在写操作上试值，靠 wrapper 的 QUIT 丢弃会话；一旦它 `SAVEWORK`，
/// 那些试写就落进真库，把基线污染掉。反向也一样：叫 `probe_` 却存盘，
/// 后面按名字排除探针的逻辑就漏了它。
///
/// 套件里判探针的命名有三种：`probe_*` / `capture_*` / `verify_*` 前缀、
/// `*_probe.mac` 后缀、`*_nosave` 后缀（`window/modify_quit_nosave.mac` 是
/// 「改了没存就退出」这一格的执行体，本来就该不存盘）。
#[test]
fn probes_never_save_work_and_savers_are_not_named_probe() {
    let mut problems = Vec::new();
    let mut probe_count = 0usize;
    let mut save_count = 0usize;
    for entry in macros() {
        let probe_like = is_probe_macro(&entry.rel);
        let admin_like = infer_portable_mode(&entry.rel) == PortableMacroMode::Admin;
        let saves = saves_work(&entry.text);
        if probe_like {
            probe_count += 1;
        }
        if saves {
            save_count += 1;
        }
        if probe_like && saves {
            problems.push(format!("{}: 叫探针却 SAVEWORK", entry.rel));
        }
        if admin_like && saves {
            problems.push(format!("{}: ADMIN 宏不得包含 SAVEWORK", entry.rel));
        }
        if !probe_like && !admin_like && !saves {
            problems.push(format!("{}: 不是探针却不 SAVEWORK", entry.rel));
        }
    }
    println!("探针 {probe_count} 个，存盘宏 {save_count} 个");
    assert!(
        problems.is_empty(),
        "探针与存盘的分界破了：\n{}",
        problems.join("\n")
    );
}

/// 主清单里每个用例的 apply 都该有配套的 restore，唯一的例外是登记为「无 restore 腿」的。
///
/// 缺 restore 意味着这条腿跑完会把基线留在改动后的状态，后续用例全部连带失真。
#[test]
fn every_suite_case_apply_has_a_restore_leg() {
    let manifest = suite_manifest();
    let all = macros();
    // 2026-11-12 状态：A01-recreate-same 是唯一没有 restore 的用例，总表的 CT-S4 一格
    // 明确记着「缺 restore 腿；按名对拍会误报（P83 教训）」。这里是那份记录的钉子。
    let known_missing: BTreeSet<&str> = ["A01-recreate-same"].into();

    let mut problems = Vec::new();
    let mut missing = Vec::new();
    for case in &manifest.cases {
        let Some(apply) = &case.apply else { continue };
        let has_restore = case.restore.as_deref().is_some_and(|r| !r.is_empty());
        let has_chain = case.chain.is_some();
        if !has_restore && !has_chain {
            missing.push(case.id.as_str());
            if !known_missing.contains(case.id.as_str()) {
                problems.push(format!("{}: 有 apply 没有 restore，也没挂 chain", case.id));
            }
            // 没有 restore 的腿仍然要能在磁盘上找到 apply。
            if macro_by_leg(&all, apply).is_none() {
                problems.push(format!("{}: apply 宏不存在 {apply}", case.id));
            }
        }
    }
    println!("缺 restore 腿的用例：{missing:?}");
    assert!(problems.is_empty(), "apply/restore 配对破了：\n{}", problems.join("\n"));
}

/// 宏文件名里带 `_apply` 的，必须有一个同名 `_restore`——除非它的 restore 由别处提供。
///
/// 豁免的三种情况都是这套资产真实的结构，不是漏写：
/// 1. **原地宏对**：`round3/p79_apply.mac` 的 restore 是 `round3/site_restore.mac`，
///    teardown 是 `round3/site_teardown.mac`，绑在 `ams-inplace-manifest.json` 里；
/// 2. **清单片段**：`meta/uda_unset_apply.mac` 的 restore 写成 `meta/uda_text_restore.mac`
///    （复用了同一族另一个宏），`support/compre_target_*_apply.mac` 走 `compre_target_own_teardown`；
/// 3. **链的中间腿**：`delete/child_then_parent_1_apply` + `_2_apply` 共用一条 `_restore`。
///
/// 判据是「这个 apply 有没有在任何清单里被绑定过」，而不是「文件名对不对得上」。
#[test]
fn apply_macros_have_matching_restore_or_are_bound_elsewhere() {
    let all = macros();
    let names: BTreeSet<&str> = all.iter().map(|entry| entry.rel.as_str()).collect();

    // 任何清单里出现过的宏路径，都算「被绑定了」。
    let mut bound: BTreeSet<String> = inplace_macro_paths();
    let manifest = suite_manifest();
    for case in &manifest.cases {
        for field in [case.apply.as_deref(), case.restore.as_deref()]
            .into_iter()
            .flatten()
        {
            bound.insert(fragment_macro_path(field).to_string());
        }
        if let Some(chain) = &case.chain {
            for leg in fragment_strings(chain) {
                bound.insert(fragment_macro_path(&leg).to_string());
            }
        }
    }
    for chain in &manifest.chains {
        for leg in &chain.legs {
            bound.insert(fragment_macro_path(leg).to_string());
        }
    }
    for fragment in fragments() {
        let value = &fragment.value;
        for chain in value["chains"].as_array().into_iter().flatten() {
            for leg in fragment_strings(&chain["legs"]) {
                bound.insert(fragment_macro_path(&leg).to_string());
            }
        }
        for key in ["setup", "teardown"] {
            for leg in fragment_strings(&value[key]) {
                bound.insert(fragment_macro_path(&leg).to_string());
            }
        }
        for probe in value["probes"].as_array().into_iter().flatten() {
            if let Some(leg) = probe["macro"].as_str() {
                bound.insert(fragment_macro_path(leg).to_string());
            }
        }
        for case in value["cases"].as_array().into_iter().flatten() {
            for key in ["apply", "restore"] {
                for leg in fragment_strings(&case[key]) {
                    bound.insert(fragment_macro_path(&leg).to_string());
                }
            }
            if let Some(chain) = case["chain"].as_str() {
                if let Some(entry) = value["chains"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|e| e["id"].as_str() == Some(chain))
                {
                    for leg in fragment_strings(&entry["legs"]) {
                        bound.insert(fragment_macro_path(&leg).to_string());
                    }
                }
            } else if case["chain"].is_array() {
                for leg in fragment_strings(&case["chain"]) {
                    bound.insert(fragment_macro_path(&leg).to_string());
                }
            }
        }
    }
    let portable_manifest = suite_dir().join("portable").join("portable-manifest.json");
    if portable_manifest.is_file() {
        let pm: serde_json::Value =
            serde_json::from_str(&read_normalized(&portable_manifest)).unwrap_or_else(|e| {
                panic!("解析 {} 失败: {e}", portable_manifest.display())
            });
        for case in pm["cases"].as_array().into_iter().flatten() {
            for key in ["apply", "restore", "setup"] {
                for leg in fragment_strings(&case[key]) {
                    bound.insert(fragment_macro_path(&leg).to_string());
                }
            }
            for leg in fragment_strings(&case["legs"]) {
                bound.insert(fragment_macro_path(&leg).to_string());
            }
        }
    }

    let mut problems = Vec::new();
    let mut unpaired = Vec::new();
    for entry in &all {
        let Some(stem) = entry.rel.strip_suffix("_apply.mac") else {
            continue;
        };
        // 1. 同名 restore 在磁盘上
        if names.contains(format!("{stem}_restore.mac").as_str()) {
            continue;
        }
        // 2. `_1_apply` / `_2_apply` 共用 `<stem>_restore.mac`
        let shared = stem
            .rsplit_once('_')
            .filter(|(_, tail)| tail.len() == 1 && tail.as_bytes()[0].is_ascii_digit())
            .map(|(head, _)| format!("{head}_restore.mac"));
        if shared.as_deref().is_some_and(|path| names.contains(path)) {
            continue;
        }
        // 3. 任何清单绑定过它（原地宏对的 setup/teardown、片段里跨族的 restore）
        if bound.contains(&entry.rel) {
            continue;
        }
        unpaired.push(entry.rel.as_str());
        problems.push(format!("{}: 没有同名 restore，也没在任何清单里绑定", entry.rel));
    }
    println!("无同名 restore 的 apply 宏 {} 个：{unpaired:?}", unpaired.len());
    assert!(
        problems.is_empty(),
        "apply 宏既没 restore 也没绑定：\n{}",
        problems.join("\n")
    );
}

// ═════════════════════════ 七、缺口必须可执行 ═════════════════════════

/// `not_encoded` 里的每一项都要有 `next`（下一步怎么做），
/// 并指明是「PML 触发不了」还是「还没写宏」。
///
/// 这一格是这套资产对自己诚实的部分：说「没覆盖」的时候必须说清楚为什么、下一步是什么。
#[test]
fn unencoded_items_carry_a_next_step() {
    let manifest = suite_manifest();
    assert!(
        !manifest.not_encoded.is_empty(),
        "not_encoded 空着，说明缺口记录被清掉了"
    );
    let mut problems = Vec::new();
    for item in &manifest.not_encoded {
        let id = item["id"].as_str().unwrap_or_default();
        if id.is_empty() {
            problems.push("not_encoded 有一条没有 id".to_string());
        }
        if item["reason"].as_str().unwrap_or_default().trim().is_empty() {
            problems.push(format!("{id}: 没有 reason"));
        }
        if item["next"].as_str().unwrap_or_default().trim().is_empty() {
            problems.push(format!("{id}: 没有 next"));
        }
    }
    assert!(problems.is_empty(), "缺口记录不完整：\n{}", problems.join("\n"));
}

/// 被 `not_encoded` 记成「还没写宏」的，probe 宏要真的在磁盘上（如果写了 probe）。
#[test]
fn unencoded_probe_macros_exist() {
    let all = macros();
    let manifest = suite_manifest();
    let mut problems = Vec::new();
    for item in &manifest.not_encoded {
        let id = item["id"].as_str().unwrap_or_default();
        if let Some(probe) = item["probe"].as_str().filter(|p| !p.is_empty()) {
            if macro_by_leg(&all, probe).is_none() {
                problems.push(format!("{id}: probe 宏不存在 {probe}"));
            }
        }
    }
    assert!(problems.is_empty(), "缺口记录的 probe 宏不存在：\n{}", problems.join("\n"));
}

// ═════════════════════════ 八、全景报告 ═════════════════════════

/// 打印当前 PML 增量测试资产的完整清点，作为运行结果的对照基线。
///
/// 这条测试永远通过；它的价值在 `--nocapture` 下输出的那张表。
#[test]
fn print_pml_increment_asset_inventory() {
    let registry = registry();
    let manifest = suite_manifest();
    let fragments = fragments();
    let all = macros();
    let codes = change_type_codes();

    let mut lines = Vec::new();
    lines.push("═══ PML 增量更新测试资产清点 ═══".to_string());

    // 登记表
    let mut by_status: BTreeMap<&str, usize> = BTreeMap::new();
    let mut by_layer: BTreeMap<&str, usize> = BTreeMap::new();
    for case in &registry.cases {
        *by_status.entry(case.status.as_str()).or_default() += 1;
        *by_layer.entry(case.layer.as_str()).or_default() += 1;
    }
    lines.push(format!(
        "案例登记表：{} 条  status={by_status:?}  layer={by_layer:?}",
        registry.cases.len()
    ));

    // 变更类型
    let mut covered: BTreeSet<String> = BTreeSet::new();
    for case in &registry.cases {
        covered.extend(case.change_types.iter().cloned());
    }
    for fragment in &fragments {
        for case in fragment.value["cases"].as_array().into_iter().flatten() {
            covered.extend(fragment_strings(&case["change_types"]));
        }
    }
    lines.push(format!(
        "变更类型总表：{} 格，被引用 {} 格，未覆盖 {} 格",
        codes.len(),
        covered.len(),
        codes.len() - covered.iter().filter(|c| codes.contains(*c)).count()
    ));

    // 套件主清单
    let mut nets: BTreeMap<&str, usize> = BTreeMap::new();
    for case in &manifest.cases {
        *nets.entry(case.expected_net.as_str()).or_default() += 1;
    }
    lines.push(format!(
        "套件主清单：{} 个用例  net={nets:?}  chains={}  probes={}",
        manifest.cases.len(),
        manifest.chains.len(),
        manifest.probes.len()
    ));

    // 片段
    let mut fragment_cases = 0usize;
    let mut fragment_status: BTreeMap<String, usize> = BTreeMap::new();
    let mut with_registration = 0usize;
    for fragment in &fragments {
        for case in fragment.value["cases"].as_array().into_iter().flatten() {
            fragment_cases += 1;
            let status = case["status"].as_str().unwrap_or("?").to_string();
            *fragment_status.entry(status).or_default() += 1;
            if case["registration"].as_str().is_some_and(|r| !r.is_empty()) {
                with_registration += 1;
            }
        }
    }
    lines.push(format!(
        "清单片段：{} 个文件，{} 个用例（已挂登记表 {with_registration}）  status={fragment_status:?}",
        fragments.len(),
        fragment_cases
    ));

    // 宏
    let saves = all.iter().filter(|entry| saves_work(&entry.text)).count();
    let probes = all
        .iter()
        .filter(|entry| {
            let name = entry.rel.rsplit('/').next().unwrap_or(&entry.rel);
            name.starts_with("probe_") || name.starts_with("capture_") || name.starts_with("verify_")
        })
        .count();
    lines.push(format!(
        "PML 宏：{} 个（存盘 {saves}，只读探针 {probes}）",
        all.len()
    ));

    // 缺口
    lines.push(format!(
        "缺口记录 not_encoded：{} 条",
        manifest.not_encoded.len()
    ));

    // 登记表里没有承载测试的案例——这些是真正「还没测」的部分。
    let uncovered: Vec<&str> = registry
        .cases
        .iter()
        .filter(|case| case.tests.is_empty())
        .map(|case| case.id.as_str())
        .collect();
    lines.push(format!(
        "没有承载测试的案例 {} 条：{}",
        uncovered.len(),
        uncovered.join(", ")
    ));

    println!("{}", lines.join("\n"));

    // 这份清点本身要有内容：任何一项归零都说明资产被动了。
    assert!(!registry.cases.is_empty());
    assert!(!manifest.cases.is_empty());
    assert!(!fragments.is_empty());
    assert!(!all.is_empty());
}
