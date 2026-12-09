//! 房间认定规则查询、热更新校验与只读预览。

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::fast_model::room_load::RoomLoadPolicy;
use crate::fast_model::room_model::{
    RoomNameMatcher, RoomNumExtractor, room_rule_with_matcher,
};
use crate::fast_model::room_resident as resident;
use crate::fast_model::room_topology::{
    RoomHierarchy, flatten_groups_by_file, load_room_groups_from_files,
};
use crate::options::RuntimeRoomRuleOverride;

#[derive(Debug, Clone, Serialize)]
pub struct RoomRuleSnapshot {
    pub enabled: bool,
    pub room_noun: String,
    pub panel_depth: usize,
    pub key_words: Vec<String>,
    pub extract_rule: Option<String>,
    pub name_rule: Option<String>,
    pub name_rule_text: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct RoomRuleUpdate {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub key_words: Option<Vec<String>>,
    #[serde(default)]
    pub room_noun: Option<String>,
    #[serde(default)]
    pub panel_depth: Option<usize>,
    /// 省略 = 不改；空串 `""` = 恢复默认提取（按 `-` 分割取最后一段）；非空 = 正则提取房间号。
    #[serde(default)]
    pub extract_rule: Option<String>,
    /// 省略 = 不改；空串 `""` = 不校验房间号；非空 = 校验房间号的正则。
    #[serde(default)]
    pub name_rule: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct RoomRulePreviewInput {
    #[serde(default)]
    pub key_words: Option<Vec<String>>,
    #[serde(default)]
    pub room_noun: Option<String>,
    #[serde(default)]
    pub panel_depth: Option<usize>,
    /// 空串或省略 = 按 `-` 分割取最后一段；非空 = 按正则提取（有第 1 捕获组取第 1 组，否则取整段匹配）。
    #[serde(default)]
    pub extract_rule: Option<String>,
    /// 空串或省略 = 不校验房间号；非空 = 校验房间号的正则。
    #[serde(default)]
    pub name_rule: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomRuleError {
    Unsupported(String),
    BadRequest(String),
    Internal(String),
}

const UNSUPPORTED_MESSAGE: &str = "本进程没有房间体制（编译时没有 project_hd / project_hh 特性）";

/// 读取当前生效的房间认定规则（含运行期热更新）。
pub fn current_room_rule() -> Result<RoomRuleSnapshot, RoomRuleError> {
    let Some(hierarchy) = RoomHierarchy::configured() else {
        return Err(RoomRuleError::Unsupported(UNSUPPORTED_MESSAGE.into()));
    };
    let option = aios_core::get_db_option();
    let key_words = crate::options::effective_room_key_words(option);
    let matcher = RoomNameMatcher::configured();
    let rule = room_rule_with_matcher(&hierarchy, &key_words, &matcher);
    Ok(RoomRuleSnapshot {
        enabled: crate::options::room_membership(),
        room_noun: rule.room_noun,
        panel_depth: rule.panel_depth,
        key_words: rule.key_words,
        extract_rule: rule.extract_rule,
        name_rule: rule.name_rule,
        name_rule_text: rule.name_rule_text,
    })
}

/// 运行期校验并热更新房间开关与认定规则。
pub fn update_room_rule(req: RoomRuleUpdate) -> Result<RoomRuleSnapshot, RoomRuleError> {
    if RoomHierarchy::compile_default().is_none() {
        return Err(RoomRuleError::Unsupported(UNSUPPORTED_MESSAGE.into()));
    }

    let next_enabled = req.enabled.unwrap_or_else(crate::options::room_membership);

    let key_words = match req.key_words {
        None => None,
        Some(raw) => {
            let mut out = Vec::new();
            for w in raw.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                if w.chars().count() > 32 {
                    return Err(RoomRuleError::BadRequest(format!(
                        "房间关键字「{w}」太长（最多 32 个字符）"
                    )));
                }
                if w.chars().any(|c| c.is_control() || c == '"' || c == '\\') {
                    return Err(RoomRuleError::BadRequest(format!(
                        "房间关键字「{w}」不能含引号、反斜杠或控制字符"
                    )));
                }
                if !out.iter().any(|x| x == w) {
                    out.push(w.to_string());
                }
            }
            if next_enabled && out.is_empty() {
                return Err(RoomRuleError::BadRequest(
                    "房间关键字至少要有一个（如 -RM）".to_string(),
                ));
            }
            if out.len() > 16 {
                return Err(RoomRuleError::BadRequest(
                    "房间关键字最多 16 个".to_string(),
                ));
            }
            if out.is_empty() { None } else { Some(out) }
        }
    };

    let room_noun = match req.room_noun {
        None => None,
        Some(raw) => Some(validate_room_noun(&raw)?),
    };

    let panel_depth = validate_panel_depth(req.panel_depth)?;

    let extract_rule = match req.extract_rule {
        None => None,
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Some(None)
            } else {
                RoomNumExtractor::from_pattern(Some(trimmed))
                    .map_err(RoomRuleError::BadRequest)?;
                Some(Some(trimmed.to_string()))
            }
        }
    };

    let name_rule = match req.name_rule {
        None => None,
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Some(None)
            } else {
                RoomNameMatcher::from_pattern(Some(trimmed))
                    .map_err(RoomRuleError::BadRequest)?;
                Some(Some(trimmed.to_string()))
            }
        }
    };

    crate::options::set_runtime_room_rule(
        req.enabled,
        RuntimeRoomRuleOverride {
            key_words,
            room_noun,
            panel_depth,
            name_rule,
            extract_rule,
        },
    );

    if req.enabled == Some(false) {
        resident::mark_disabled(crate::options::room_membership_off_reason());
    }

    current_room_rule()
}

/// 只读预览房间筛选与房间号提取结果：不写库、不改现行规则。
pub async fn preview_room_rule(req: RoomRulePreviewInput) -> Result<Value, RoomRuleError> {
    let Some(cur_hierarchy) = RoomHierarchy::configured() else {
        return Err(RoomRuleError::Unsupported(UNSUPPORTED_MESSAGE.into()));
    };

    let noun = match req.room_noun.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => cur_hierarchy.room_noun().to_string(),
        Some(raw) => validate_room_noun(raw)?,
    };
    let depth = validate_panel_depth(req.panel_depth)?.unwrap_or_else(|| cur_hierarchy.panel_depth());
    let hierarchy = RoomHierarchy::from_rule(&noun, depth);

    let option = aios_core::get_db_option();
    let key_words: Vec<String> = match req.key_words {
        None => crate::options::effective_room_key_words(option),
        Some(raw) => {
            let mut out = Vec::new();
            for w in raw.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                if !out.iter().any(|x| x == w) {
                    out.push(w.to_string());
                }
            }
            if out.is_empty() {
                return Err(RoomRuleError::BadRequest(
                    "房间关键字至少要有一个（如 -RM、-R-）".to_string(),
                ));
            }
            out
        }
    };

    let extractor = RoomNumExtractor::from_pattern(req.extract_rule.as_deref())
        .map_err(RoomRuleError::BadRequest)?;
    let matcher =
        RoomNameMatcher::from_pattern(req.name_rule.as_deref()).map_err(RoomRuleError::BadRequest)?;

    let loaded = load_room_groups_from_files(hierarchy.clone(), RoomLoadPolicy::Reuse)
        .await
        .map_err(|e| RoomRuleError::Internal(format!("扫描设计文件失败：{e:#}")))?;
    let groups = flatten_groups_by_file(loaded.by_file);
    let candidates = groups.len();
    let sample_limit = req.limit.unwrap_or(50).clamp(1, 200);
    let reject_limit = 20usize;

    let mut keyword_hits = 0usize;
    let mut compliant = 0usize;
    let mut samples = Vec::new();
    let mut rejected = Vec::new();

    for group in &groups {
        if !key_words
            .iter()
            .any(|kw| !kw.is_empty() && group.name.contains(kw.as_str()))
        {
            continue;
        }
        keyword_hits += 1;
        match extractor.extract(&group.name) {
            None => {
                if rejected.len() < reject_limit {
                    rejected.push(json!({
                        "refno": group.room.to_string(),
                        "name": group.name,
                        "room_num": "",
                        "panels": group.panels.len(),
                        "reason": "房间号提取正则未匹配",
                    }));
                }
            }
            Some(room_num) => {
                if matcher.is_match(&room_num) {
                    compliant += 1;
                    if samples.len() < sample_limit {
                        samples.push(json!({
                            "refno": group.room.to_string(),
                            "name": group.name,
                            "room_num": room_num,
                            "panels": group.panels.len(),
                        }));
                    }
                } else if rejected.len() < reject_limit {
                    rejected.push(json!({
                        "refno": group.room.to_string(),
                        "name": group.name,
                        "room_num": room_num,
                        "panels": group.panels.len(),
                        "reason": "不满足房间号命名正则",
                    }));
                }
            }
        }
    }

    Ok(json!({
        "rule": {
            "room_noun": hierarchy.room_noun(),
            "panel_depth": hierarchy.panel_depth(),
            "key_words": key_words,
            "extract_rule": extractor.pattern(),
            "name_rule": matcher.pattern(),
            "name_rule_text": matcher.text(),
        },
        "funnel": {
            "candidates": candidates,
            "keyword_hits": keyword_hits,
            "compliant": compliant,
        },
        "total_matched": compliant,
        "samples": samples,
        "rejected": rejected,
    }))
}

fn validate_room_noun(raw: &str) -> Result<String, RoomRuleError> {
    let noun = raw.trim().to_ascii_uppercase();
    if noun.is_empty()
        || noun.len() > 16
        || !noun.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(RoomRuleError::BadRequest(
            "房间节点类型须为 1~16 位字母/数字（如 FRMW、SBFR）".to_string(),
        ));
    }
    Ok(noun)
}

fn validate_panel_depth(panel_depth: Option<usize>) -> Result<Option<usize>, RoomRuleError> {
    match panel_depth {
        None => Ok(None),
        Some(d) if (1..=8).contains(&d) => Ok(Some(d)),
        Some(_) => Err(RoomRuleError::BadRequest(
            "面板搜索层数须在 1 到 8 之间".to_string(),
        )),
    }
}
