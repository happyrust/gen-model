//! 项目无关便携宏（`scripts/e3d/increment_suite/portable/`）静态契约测试。

use pml_increment_contract::*;

#[test]
fn portable_macros_exist_and_satisfy_contract() {
    let list = portable_macros();
    assert!(
        list.len() >= 8,
        "portable/ 下应至少有 8 份核心便携宏，当前仅找到 {}",
        list.len()
    );

    let mut problems = Vec::new();
    for entry in &list {
        let mode = infer_portable_mode(&entry.rel);
        for v in check_portable_macro(&entry.rel, &entry.text, mode) {
            problems.push(format!("{}:{} [{}] {}", entry.rel, v.line, v.rule, v.detail));
        }
    }
    assert!(
        problems.is_empty(),
        "便携宏违反静态契约：\n{}",
        problems.join("\n")
    );
}

#[test]
fn site_placeholders_use_exact_names() {
    let violations = check_portable_macro(
        "portable/probe_site_members.mac",
        "{{SC_COPY}} {{SC_CPOY}}",
        PortableMacroMode::Design,
    );
    let unknown: Vec<_> = violations.iter().filter(|v| v.rule == "allowed_placeholders").collect();
    assert_eq!(unknown.len(), 1);
    assert!(unknown[0].detail.contains("SC_CPOY"));
}

#[test]
fn portable_contract_rejects_world_anchor_and_prod_copy_and_hardcoded_refno() {
    let bad = "\
ALPHA LOG \"{{LOG_PATH}}\" OVER
{{WORLD_ANCHOR}}
/1RX03-EQUI
COPY /C-OR-1R345-C
=13244/108852
{{UNKNOWN_PLACEHOLDER}}
SAVEWORK 'first'
SAVEWORK 'second'
QUIT
$P BAD-DONE
ALPHA LOG END
";
    let violations = check_portable_macro("portable/bad_apply.mac", bad, PortableMacroMode::Design);
    let rules: Vec<&str> = violations.iter().map(|v| v.rule).collect();
    for expected in [
        "no_world_anchor",
        "no_prod_navigation",
        "no_prod_copy",
        "no_hardcoded_refno",
        "allowed_placeholders",
        "single_savework",
        "no_session_exit",
    ] {
        assert!(
            rules.contains(&expected),
            "应命中规则 {expected}，实际命中：{violations:?}"
        );
    }
}

#[test]
fn portable_contract_allows_nulref_and_prefix_copy() {
    let ok = "\
ALPHA LOG \"{{LOG_PATH}}\" OVER
={{WORLD_REFNO}}
{{RUN_PREFIX}}-EQ-A
HREF =0/0
COPY {{RUN_PREFIX}}-BOX-A1
SAVEWORK 'portable ok'
$P OK-DONE
ALPHA LOG END
";
    let violations = check_portable_macro("portable/ok_apply.mac", ok, PortableMacroMode::Design);
    assert!(violations.is_empty(), "合规宏不应报错：{violations:?}");
}

#[test]
fn portable_contract_enforces_admin_dbno_and_forbids_quit() {
    let bad_admin = "\
ALPHA LOG \"{{LOG_PATH}}\" OVER
CREATE DB {{DB_TEAM}}/{{DB_NAME}} DESI ACCESS Multiwrite
QUIT
$P BAD-ADMIN-DONE
ALPHA LOG END
";
    let violations = check_portable_macro(
        "portable/bad_admin.mac",
        bad_admin,
        PortableMacroMode::Admin,
    );
    let rules: Vec<&str> = violations.iter().map(|v| v.rule).collect();
    assert!(
        rules.contains(&"admin_explicit_dbno"),
        "缺少 DBNO 必须被拦截：{violations:?}"
    );
    assert!(
        rules.contains(&"no_session_exit"),
        "ADMIN 宏含 QUIT 必须被拦截：{violations:?}"
    );
}

#[test]
fn portable_contract_forbids_savework_in_probe_macro() {
    let bad_probe = "\
ALPHA LOG \"{{LOG_PATH}}\" OVER
={{WORLD_REFNO}}
SAVEWORK 'illegal'
$P PROBE-DONE
ALPHA LOG END
";
    let violations = check_portable_macro(
        "portable/probe_bad.mac",
        bad_probe,
        PortableMacroMode::Design,
    );
    assert!(
        violations.iter().any(|v| v.rule == "probe_no_savework"),
        "只读探针含 SAVEWORK 必须被拦截：{violations:?}"
    );
}

#[test]
fn portable_manifest_references_exist_and_noop_requires_savework() {
    use std::collections::BTreeMap;

    let manifest_path = suite_dir().join("portable").join("portable-manifest.json");
    let manifest: serde_json::Value =
        serde_json::from_str(&read_normalized(&manifest_path)).unwrap_or_else(|e| {
            panic!("解析 {} 失败: {e}", manifest_path.display());
        });

    let macro_map: BTreeMap<String, String> = portable_macros()
        .into_iter()
        .map(|m| (m.rel, m.text))
        .collect();

    let cases = manifest["cases"]
        .as_array()
        .expect("portable-manifest.json cases must be an array");
    assert!(!cases.is_empty(), "portable-manifest.json cases must not be empty");

    let count_saveworks = |text: &str| -> usize {
        text.lines()
            .filter(|raw| {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.starts_with("--") {
                    return false;
                }
                let upper = trimmed.to_ascii_uppercase();
                let first = upper.split_whitespace().next().unwrap_or_default();
                first == "SAVEWORK"
                    || (first == "SAVE" && upper.split_whitespace().nth(1) == Some("WORK"))
            })
            .count()
    };

    for case in cases {
        let cid = case["id"].as_str().unwrap_or("<unknown>");
        for key in ["apply", "restore", "setup"] {
            if let Some(rel_raw) = case[key].as_str() {
                let rel = rel_raw.split('@').next().unwrap_or(rel_raw);
                assert!(
                    macro_map.contains_key(rel),
                    "{cid}: {key} references missing portable macro {rel}"
                );
            } else if let Some(arr) = case[key].as_array() {
                assert!(!arr.is_empty(), "{cid}: {key} array must not be empty");
                for item in arr {
                    let rel_raw = item
                        .as_str()
                        .unwrap_or_else(|| panic!("{cid}: {key} array item must be a string"));
                    let rel = rel_raw.split('@').next().unwrap_or(rel_raw);
                    assert!(
                        macro_map.contains_key(rel),
                        "{cid}: {key} references missing portable macro {rel}"
                    );
                }
            }
        }
        let legs = case["legs"]
            .as_array()
            .unwrap_or_else(|| panic!("{cid}: legs must be an array"));
        assert!(!legs.is_empty(), "{cid}: legs must not be empty");

        let allow_noop = case["allow_noop_savework"].as_bool().unwrap_or(false);
        let mut leg_set = std::collections::BTreeSet::new();
        for leg_val in legs {
            let rel_raw = leg_val
                .as_str()
                .unwrap_or_else(|| panic!("{cid}: leg must be a string"));
            let rel = rel_raw.split('@').next().unwrap_or(rel_raw);
            leg_set.insert(rel.to_string());
            let text = macro_map.get(rel).unwrap_or_else(|| {
                panic!("{cid}: leg references missing portable macro {rel}")
            });
            if allow_noop {
                assert!(
                    count_saveworks(text) > 0,
                    "{cid}: allow_noop_savework leg {rel} must contain SAVEWORK"
                );
            }
        }
        if !case["multi_save_legs"].is_null() {
            let ms_legs = case["multi_save_legs"]
                .as_array()
                .unwrap_or_else(|| panic!("{cid}: multi_save_legs must be an array"));
            assert!(
                !(allow_noop && !ms_legs.is_empty()),
                "{cid}: allow_noop_savework and multi_save_legs must be disjoint"
            );
            for leg_val in ms_legs {
                let rel_raw = leg_val
                    .as_str()
                    .unwrap_or_else(|| panic!("{cid}: multi_save_legs item must be string"));
                let rel = rel_raw.split('@').next().unwrap_or(rel_raw);
                assert!(
                    leg_set.contains(rel),
                    "{cid}: multi_save_legs {rel} must belong to case legs"
                );
                assert!(
                    is_allowed_multi_save_portable_macro(rel),
                    "{cid}: multi_save_legs {rel} not allowlisted"
                );
                let text = macro_map.get(rel).unwrap_or_else(|| {
                    panic!("{cid}: multi_save_legs references missing portable macro {rel}")
                });
                assert!(
                    count_saveworks(text) >= 2,
                    "{cid}: multi_save_legs {rel} must contain >= 2 SAVEWORK"
                );
            }
        }
    }
}

#[test]
fn portable_contract_supports_dual_db_placeholders_and_admin_checks() {
    let valid_dual_macro = "\
!* @suite: portable-dual-test\r\n\
ALPHA LOG \"{{LOG_PATH}}\" OVER\r\n\
VAR !prefix '{{RUN_PREFIX}}'\r\n\
={{WORLD_REFNO}}\r\n\
={{WORLD_REFNO_2}}\r\n\
{{RUN_PREFIX}}-W4-NODE\r\n\
VAR !d1 '{{DB_TEAM}} {{DB_NAME}} {{DB_NO}} {{TARGET_DB}}'\r\n\
VAR !d2 '{{DB_TEAM_2}} {{DB_NAME_2}} {{DB_NO_2}} {{TARGET_DB_2}}'\r\n\
SAVEWORK\r\n\
$P DUAL-DONE\r\n\
ALPHA LOG END\r\n";
    let violations = check_portable_macro(
        "portable/dual_test_apply.mac",
        valid_dual_macro,
        PortableMacroMode::Design,
    );
    assert!(violations.is_empty(), "expected dual-DB placeholders to be allowed: {violations:?}");

    let root = repo_root();
    let admin_dual_init = std::fs::read_to_string(
        root.join("scripts/e3d/increment_suite/portable/init_dedicated_admin_dual.mac"),
    )
    .expect("read init_dedicated_admin_dual.mac");
    assert!(admin_dual_init.contains("{{DB_NO}}"));
    assert!(admin_dual_init.contains("{{DB_NO_2}}"));

    let admin_dual_teardown = std::fs::read_to_string(
        root.join("scripts/e3d/increment_suite/portable/teardown_dedicated_admin_dual.mac"),
    )
    .expect("read teardown_dedicated_admin_dual.mac");
    assert!(admin_dual_teardown.contains("{{DB_TEAM}}/{{DB_NAME}}"));
    assert!(admin_dual_teardown.contains("{{DB_TEAM_2}}/{{DB_NAME_2}}"));
}

#[test]
fn portable_manifest_ssot_matches_legacy_suite_and_fragments() {
    use std::collections::{BTreeMap, BTreeSet};

    let manifest_path = suite_dir().join("portable").join("portable-manifest.json");
    let manifest: serde_json::Value =
        serde_json::from_str(&read_normalized(&manifest_path)).unwrap_or_else(|e| {
            panic!("解析 {} 失败: {e}", manifest_path.display());
        });

    assert_eq!(manifest["version"].as_u64(), Some(1), "portable-manifest version must be 1");

    let cases = manifest["cases"]
        .as_array()
        .expect("portable-manifest.json cases must be an array");
    let total_cases = manifest["summary"]["total_cases"]
        .as_u64()
        .expect("portable-manifest.json summary.total_cases must be an integer");
    assert_eq!(
        total_cases as usize,
        cases.len(),
        "portable-manifest summary.total_cases ({total_cases}) != cases.len() ({})",
        cases.len()
    );

    let probes = manifest["probes"]
        .as_object()
        .expect("portable-manifest.json probes must be an object");
    for (probe_name, probe_rel_val) in probes {
        let probe_rel = probe_rel_val
            .as_str()
            .unwrap_or_else(|| panic!("probe {probe_name} must be a string"));
        let probe_path = suite_dir().join(probe_rel);
        assert!(
            probe_path.is_file(),
            "probe {probe_name} references missing file {}",
            probe_path.display()
        );
    }

    let valid_oracles: BTreeSet<&str> = ["attr_only", "rvm_and_attr", "rvm_attr_room", "no_op"].into();
    let mut portable_by_id: BTreeMap<String, &serde_json::Value> = BTreeMap::new();
    for case in cases {
        let id = case["id"]
            .as_str()
            .expect("portable case id must be a string")
            .to_string();
        assert!(
            portable_by_id.insert(id.clone(), case).is_none(),
            "duplicate portable case id: {id}"
        );
        let oracle = case["oracle"]
            .as_str()
            .unwrap_or_else(|| panic!("{id}: missing oracle"));
        assert!(
            valid_oracles.contains(oracle),
            "{id}: invalid oracle {oracle:?}"
        );
        if id.starts_with("G01-")
            || id.starts_with("G02-")
            || id.starts_with("G03-")
            || id.starts_with("G04-")
            || id.starts_with("G05-")
            || id.starts_with("G06-")
            || id.starts_with("D8-")
        {
            assert_eq!(
                oracle, "rvm_attr_room",
                "{id}: room/layout case must use oracle=rvm_attr_room"
            );
        }
    }

    let mut legacy_expected_net: BTreeMap<String, String> = BTreeMap::new();
    for c in &suite_manifest().cases {
        legacy_expected_net.insert(c.id.clone(), c.expected_net.clone());
    }
    for frag in fragments() {
        for c in frag.value["cases"].as_array().into_iter().flatten() {
            let id = c["id"]
                .as_str()
                .unwrap_or_else(|| panic!("{}: case missing id", frag.name));
            let net = c["expected_net"]
                .as_str()
                .unwrap_or_else(|| panic!("{} {id}: missing expected_net", frag.name));
            legacy_expected_net.insert(id.to_string(), net.to_string());
        }
    }

    let legacy_ids: BTreeSet<String> = legacy_expected_net.keys().cloned().collect();
    let portable_ids: BTreeSet<String> = portable_by_id.keys().cloned().collect();

    let only_legacy: Vec<String> = legacy_ids.difference(&portable_ids).cloned().collect();
    let expected_only_legacy = vec![
        "C1-cata-scom-param".to_string(),
        "C4-nondesi-cata-meta".to_string(),
    ];
    assert_eq!(
        only_legacy, expected_only_legacy,
        "legacy cases missing from portable-manifest.json changed unexpectedly"
    );

    let only_portable: Vec<String> = portable_ids.difference(&legacy_ids).cloned().collect();
    let expected_only_portable = vec![
        "P8-pipe-bran-minimal".to_string(),
        "P8-uda-equi-write".to_string(),
    ];
    assert_eq!(
        only_portable, expected_only_portable,
        "portable-only cases not in suite-manifest/manifest.d changed unexpectedly"
    );

    for (id, legacy_net) in &legacy_expected_net {
        let Some(pcase) = portable_by_id.get(id) else {
            continue;
        };
        assert_eq!(
            pcase["legacy_id"].as_str(),
            Some(id.as_str()),
            "{id}: portable legacy_id drifted from {id}"
        );
        assert_eq!(
            pcase["expected_net"].as_str(),
            Some(legacy_net.as_str()),
            "{id}: portable expected_net drifted from legacy {legacy_net}"
        );
    }
}

#[test]
fn ams_inplace_manifest_ssot_is_valid_and_synced() {
    use std::collections::BTreeSet;

    let inplace_path = suite_dir().join("ams-inplace-manifest.json");
    let inplace: serde_json::Value =
        serde_json::from_str(&read_normalized(&inplace_path)).unwrap_or_else(|e| {
            panic!("解析 {} 失败: {e}", inplace_path.display());
        });
    assert_eq!(inplace["version"].as_u64(), Some(1));
    assert_eq!(inplace["suite"].as_str(), Some("ams-increment-in-place"));

    let cases = inplace["cases"]
        .as_array()
        .expect("ams-inplace-manifest cases must be an array");
    assert!(!cases.is_empty(), "ams-inplace-manifest cases must not be empty");

    let mut legacy_ids: BTreeSet<String> =
        suite_manifest().cases.into_iter().map(|c| c.id).collect();
    for frag in fragments() {
        for c in frag.value["cases"].as_array().into_iter().flatten() {
            if let Some(id) = c["id"].as_str() {
                legacy_ids.insert(id.to_string());
            }
        }
    }

    let portable: serde_json::Value = serde_json::from_str(&read_normalized(
        &suite_dir().join("portable").join("portable-manifest.json"),
    ))
    .expect("parse portable-manifest.json");
    let portable_ids: BTreeSet<String> = portable["cases"]
        .as_array()
        .expect("portable cases")
        .iter()
        .filter_map(|c| c["id"].as_str().map(str::to_string))
        .collect();

    let valid_statuses: BTreeSet<&str> = ["ready", "blocked", "calibrate"].into();
    let is_core3d_p_id = |id: &str| {
        let b = id.as_bytes();
        b.len() >= 4
            && b[0] == b'P'
            && b[1].is_ascii_digit()
            && b[2].is_ascii_digit()
            && b[3] == b'-'
    };

    let mut seen_ids = BTreeSet::new();
    for case in cases {
        let id = case["id"]
            .as_str()
            .expect("ams-inplace case id must be a string");
        assert!(
            seen_ids.insert(id.to_string()),
            "duplicate ams-inplace case id: {id}"
        );
        let status = case["status"]
            .as_str()
            .unwrap_or_else(|| panic!("{id}: missing status"));
        assert!(
            valid_statuses.contains(status),
            "{id}: invalid status {status:?}"
        );
        if status == "blocked" {
            let reason = case["blocked_reason"].as_str().unwrap_or("");
            assert!(
                !reason.trim().is_empty(),
                "{id}: blocked case must specify non-empty blocked_reason"
            );
        }
        for key in ["action_macro", "restore_macro", "setup_macro", "teardown_macro"] {
            if let Some(rel) = case[key].as_str() {
                let path = suite_dir().join(rel);
                assert!(
                    path.is_file(),
                    "{id}: {key} references missing file {}",
                    path.display()
                );
            }
        }
        if !is_core3d_p_id(id) {
            assert!(
                legacy_ids.contains(id),
                "{id}: non-P* ams-inplace case missing from legacy suite-manifest/manifest.d"
            );
            assert!(
                portable_ids.contains(id),
                "{id}: non-P* ams-inplace case missing from portable-manifest.json"
            );
        }
    }

    if let Some(aliases) = inplace["aliases"].as_object() {
        for (alias_name, alias_val) in aliases {
            let target_case = alias_val["case"]
                .as_str()
                .unwrap_or_else(|| panic!("alias {alias_name}: missing case"));
            assert!(
                seen_ids.contains(target_case),
                "alias {alias_name}: target case {target_case} does not exist in ams-inplace-manifest.json"
            );
        }
    }
}
