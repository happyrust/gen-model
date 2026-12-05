use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MbdTypeRulesConfig {
    pub support_zone_keywords: Vec<String>,
    pub support_zone_purposes: Vec<String>,
    pub support_exclude_keywords: Vec<String>,
    pub rules: Vec<MbdTypeRuleConfig>,
}

impl Default for MbdTypeRulesConfig {
    fn default() -> Self {
        default_mbd_type_rules()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MbdTypeRuleConfig {
    pub subject: String,
    #[serde(default)]
    pub site_keywords: Vec<String>,
    #[serde(default)]
    pub zone_keywords: Vec<String>,
    pub annotation_type: String,
}

pub fn default_mbd_type_rules() -> MbdTypeRulesConfig {
    let words = |items: &[&str]| items.iter().map(|word| (*word).to_string()).collect::<Vec<_>>();
    let rule = |subject: &str, site: &[&str], zone: &[&str], annotation_type: &str| MbdTypeRuleConfig {
        subject: subject.to_string(),
        site_keywords: words(site),
        zone_keywords: words(zone),
        annotation_type: annotation_type.to_string(),
    };
    MbdTypeRulesConfig {
        support_zone_keywords: words(&["SUPP"]),
        support_zone_purposes: words(&["SUPP"]),
        support_exclude_keywords: words(&["CIV"]),
        rules: vec![
            rule("equipment", &[], &["MTGD", "COMM", "CASE", "LIGHT"], "em4_equi"),
            rule("pipe", &["INST"], &[], "em9_pipe"),
            rule("pipe", &[], &[], "em4_pipe"),
            rule("support", &["INST"], &["RACK"], "em9_inst_supp"),
            rule("support", &["INST"], &[], "em9_pipe_supp"),
            rule("support", &[], &[], "em4_supp"),
            rule("equipment", &["INST"], &[], "em9_equi"),
            rule("equipment", &[], &[], "em4_equi"),
            rule("civil", &["ARCH"], &[], "arch"),
            rule("civil", &[], &[], "civil"),
        ],
    }
}

pub fn effective_mbd_type_rules(configured: Option<&MbdTypeRulesConfig>) -> MbdTypeRulesConfig {
    let Some(configured) = configured else {
        return default_mbd_type_rules();
    };
    let clean = |words: &[String]| {
        words
            .iter()
            .map(|word| word.trim().to_string())
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
    };
    let rules = if configured.rules.is_empty() {
        default_mbd_type_rules().rules
    } else {
        configured
            .rules
            .iter()
            .map(|rule| MbdTypeRuleConfig {
                subject: rule.subject.trim().to_ascii_lowercase(),
                site_keywords: clean(&rule.site_keywords),
                zone_keywords: clean(&rule.zone_keywords),
                annotation_type: rule.annotation_type.trim().to_ascii_lowercase(),
            })
            .collect()
    };
    MbdTypeRulesConfig {
        support_zone_keywords: clean(&configured.support_zone_keywords),
        support_zone_purposes: clean(&configured.support_zone_purposes),
        support_exclude_keywords: clean(&configured.support_exclude_keywords),
        rules,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MbdCivilConfig {
    pub door_specs: Vec<String>,
    pub door_name_patterns: Vec<String>,
}

impl Default for MbdCivilConfig {
    fn default() -> Self {
        Self {
            door_specs: vec!["/DOOR-SPEC".to_string()],
            door_name_patterns: vec![r"-M\d+".to_string()],
        }
    }
}

static TYPE_RULES_PROVIDER: OnceLock<fn() -> MbdTypeRulesConfig> = OnceLock::new();
static CIVIL_CONFIG_PROVIDER: OnceLock<fn() -> MbdCivilConfig> = OnceLock::new();

pub fn install_config_providers(
    type_rules: fn() -> MbdTypeRulesConfig,
    civil: fn() -> MbdCivilConfig,
) {
    let _ = TYPE_RULES_PROVIDER.set(type_rules);
    let _ = CIVIL_CONFIG_PROVIDER.set(civil);
}

pub fn mbd_type_rules() -> MbdTypeRulesConfig {
    TYPE_RULES_PROVIDER
        .get()
        .map(|provider| provider())
        .unwrap_or_else(default_mbd_type_rules)
}

pub fn mbd_civil() -> MbdCivilConfig {
    CIVIL_CONFIG_PROVIDER
        .get()
        .map(|provider| provider())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_rules_clean_keywords_and_fallback_empty_rules() {
        let cfg = MbdTypeRulesConfig {
            support_zone_keywords: vec![" SUPP ".into(), "".into()],
            support_zone_purposes: vec!["SUPP".into()],
            support_exclude_keywords: vec![],
            rules: vec![],
        };
        let eff = effective_mbd_type_rules(Some(&cfg));
        assert_eq!(eff.support_zone_keywords, vec!["SUPP".to_string()]);
        assert!(eff.support_exclude_keywords.is_empty());
        assert_eq!(eff.rules.len(), default_mbd_type_rules().rules.len());
    }

    #[test]
    fn default_providers_return_defaults_when_uninstalled() {
        assert!(!mbd_type_rules().rules.is_empty());
        assert_eq!(mbd_civil().door_specs, vec!["/DOOR-SPEC".to_string()]);
    }
}
