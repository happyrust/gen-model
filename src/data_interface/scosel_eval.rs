//! SCOSEL 规则的纯函数求值器：只回答「这条规则命中了哪些元素」。
//!
//! 分工（`architecture.md` §2 的核心判断）：求值器把命中的元素交出去，子树展开与生成根解析
//! 由现有机制自动继承。所以这里**不碰 store、不碰文件系统、不知道库和 MDB 的概念**——
//! 「求值域是 MDB 全量跨库」是 [`ScoselScope`] 实现方的事。
//!
//! 语义经 `core.dll` IDA 反编译与 27 条真实样本双重确证：
//!
//! * `StrEq(Attr{attr_type: 4, hash: DESC, start: 1, end > 0, qual: 0, of, wrt: None}, Text(s))`
//!   是**全串相等**（`402` = `LicFeatureCheckOut_StrEq`，区分大小写、不裁剪尾空格、全串相等）。
//! * 属性目前只认 `DESC`（604480）且类型为 Text（`attr_type == 4`）。别的属性 hash 或类型一律记
//!   [`EvalIssueKind::UnsupportedAttribute`]，绝不静默返回空。
//! * `Attr.of`（`1601` / `1602`）与规则头的 `rule.class_noun`（`100007`）：
//!   - `of == Some(id_expr)` 时严格校验 `id_expr.words == [2, <noun_hash>, 6]`（`2` = OF 导航、
//!     `6` = `DBE_IdNoun`），按该 noun 过滤；其他形态记 [`EvalIssueKind::UnsupportedQualifier`]；
//!   - `of == None`（即 `1601`，无 `OF` 限定，如 `ALL ZONE WITH ( DESC EQ '...' )`）时，利用
//!     规则头的 `rule.class_noun` 调用 `scope.refnos_of_noun(class_noun)` 缩窄候选集，避免跨全 MDB
//!     所有 noun 误命中。
//! * `start_subscript != 1`、`end_subscript <= 0`、`int_qualifier != 0` 或 `wrt != AttributeWrt::None`
//!   均记 [`EvalIssueKind::UnsupportedQualifier`] 并返回空集，不静默误算。
//! * `301` 是 OR（并集）、`302` 是 AND（交集）。
//! * `1306` / `1307`（After / Before）是字符串函数，返回子串，不能当布尔谓词。
//!   纯文本截取走 [`eval_text`]；放在条件位置上仍记 [`EvalIssueKind::UnsupportedOp`]。

use std::collections::HashSet;

use aios_core::RefU64;

use super::scosel::{ATTR_TYPE_TEXT, AttributeWrt, IdExpr, ScoselExpr, ScoselRule};

/// `DBE_IdExpression` 中 `OF <NOUN>` 的导航模式码。
const ID_EXPR_OF_MODE: i32 = 2;
/// `DBE_IdExpression` 中 `DBE_IdNoun` 的末字类型码。
const ID_EXPR_NOUN_TYPE: i32 = 6;

/// 规则里唯一被求值器认得的匹配属性：`DESC`。
///
/// 用 `db1_hash` 现算而不是写死 `604_480`：hash 表的权威来源是 attlib，写死一个数字就等于
/// 在代码里放第二份真相。单测 `the_desc_hash_agrees_with_the_known_hash_table` 钉住它等于 604480。
pub fn desc_attribute_hash() -> u32 {
    e3d_attlib::db1_hash("DESC")
}

/// 求值要问的两个问题。实现方（M2 的 `DirectTreeService::scosel_scope`）负责
/// 「求值域 = MDB 全量跨库」这件事；求值器自己不知道库的概念。
pub trait ScoselScope {
    /// 全 MDB 范围内，属性 `attr_hash` 的文本值**全串等于** `text` 的元素。
    ///
    /// 空索引、未知属性 hash、原文不在表里，三种都返回空集，不 panic、不报错——
    /// 一条规则不该把请求打挂（`DbIndexes::refnos_of_attr_text` 的既有口径）。
    fn refnos_with_attr_text(&self, attr_hash: u32, text: &str) -> HashSet<RefU64>;

    /// 全 MDB 范围内，noun 为该 hash 的全部元素（用于 noun 限定取交）。
    fn refnos_of_noun(&self, noun_hash: u32) -> HashSet<RefU64>;
}

/// 求值不认得的形状。不静默跳过，全部记下来供上层出原因码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalIssue {
    pub kind: EvalIssueKind,
    /// 人可读的附加信息，进日志与原因码细节（哪个 hash、哪个 opcode、限定段的原文）。
    pub detail: String,
}

/// [`EvalIssue`] 的分类。四类对应四种「算不出来」，上层可以各自出不同的原因码。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvalIssueKind {
    /// `Attr.hash` 不是 `DESC`（604480）或 `Attr.attr_type` 不是 Text（`4`）。
    UnsupportedAttribute,
    /// 限定/切片形状认不出：非 `[2, <noun>, 6]` 的 `OF`、非默认下标切片、非 0 整数限定符、或非空 `WRT`。
    UnsupportedQualifier,
    /// 操作符/操作数形状算不了：`After` / `Before` 当布尔谓词、裸 `Attr` / 裸 `Text` 当条件，
    /// 或纯文本截取的两侧不是文本。
    UnsupportedOp,
    /// 属性值是 hunk（`RawWords`），原文不在 AST 里，做不了全串相等比较。
    HunkValue,
}

/// 一次求值的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalOutcome {
    /// 命中元素，按 [`RefU64`] 位模式升序——同一规则在同样数据上永远给同一顺序
    /// （快照测试与 E3D 对照都依赖这点）。
    pub members: Vec<RefU64>,
    /// 非空表示「这条规则有部分没算」：`members` 可能为空，也可能只是缺了一块。
    pub unsupported: Vec<EvalIssue>,
}

/// 入口。`rule` 是 `scosel::decode` 的产物。
pub fn evaluate(rule: &ScoselRule, scope: &dyn ScoselScope) -> EvalOutcome {
    let mut unsupported = Vec::new();
    let hits = eval_expr(&rule.filter, rule.class_noun, scope, &mut unsupported);
    let mut members: Vec<RefU64> = hits.into_iter().collect();
    // `RefU64` 的 `Ord` 就是内层 u64 的序，但这里显式按键排序，把「按位模式」写明白。
    members.sort_unstable_by_key(|refno| refno.0);
    EvalOutcome {
        members,
        unsupported,
    }
}

/// 表达式求值。返回命中集；算不了的形状记进 `issues` 并给空集。
///
/// 组合语义按集合算：`Or` 并集、`And` 交集。子树出 issue 时它自己回空集，
/// 于是 `Or` 会保留另一侧的结果（部分命中），`And` 会归空（一侧算不出来就不能断言同时满足）。
fn eval_expr(
    expr: &ScoselExpr,
    class_noun: u32,
    scope: &dyn ScoselScope,
    issues: &mut Vec<EvalIssue>,
) -> HashSet<RefU64> {
    match expr {
        ScoselExpr::StrEq(lhs, rhs) => eval_str_eq(lhs, rhs, class_noun, scope, issues),
        ScoselExpr::Or(lhs, rhs) => {
            let mut out = eval_expr(lhs, class_noun, scope, issues);
            out.extend(eval_expr(rhs, class_noun, scope, issues));
            out
        }
        ScoselExpr::And(lhs, rhs) => {
            let left = eval_expr(lhs, class_noun, scope, issues);
            let right = eval_expr(rhs, class_noun, scope, issues);
            left.intersection(&right).copied().collect()
        }
        ScoselExpr::After(lhs, rhs) | ScoselExpr::Before(lhs, rhs) => {
            // 返回子串，不是布尔谓词。纯文本截取走 `eval_text`，不能在这里当成命中条件。
            let name = if matches!(expr, ScoselExpr::After(..)) {
                "After"
            } else {
                "Before"
            };
            issues.push(EvalIssue {
                kind: EvalIssueKind::UnsupportedOp,
                detail: format!(
                    "{name} 返回子串，不能当布尔谓词：{} vs {}",
                    describe(lhs),
                    describe(rhs)
                ),
            });
            HashSet::new()
        }
        // 裸操作数当条件：没有比较算子，无从判断命中。
        other => {
            issues.push(EvalIssue {
                kind: EvalIssueKind::UnsupportedOp,
                detail: format!("条件位置上出现裸操作数：{}", describe(other)),
            });
            HashSet::new()
        }
    }
}

/// 对纯文本求 `1306`（After）/ `1307`（Before）的子串。
///
/// IDA `getTreeStringFunctions`：`1306` 取 b 之后，`1307` 取 b 之前，都返回子串。
/// 操作数是栈上已有的两个值（各 1 个 opcode 字，弹 2 压 1）。这里只接受两侧都能
/// 归约成 [`ScoselExpr::Text`] 的表达式：在左侧里找右侧的第一次出现（区分大小写、
/// 不裁空白，按 Unicode 标量序列）。找到则 After 取匹配之后、Before 取匹配之前，
/// 分隔串本身不留在结果里。分隔串没出现时不猜结果，记 [`EvalIssueKind::UnsupportedOp`]。
/// 属性、比较、逻辑运算同样报这个错。
pub fn eval_text(expr: &ScoselExpr) -> Result<String, EvalIssue> {
    match expr {
        ScoselExpr::Text(text) => Ok(text.clone()),
        ScoselExpr::After(lhs, rhs) => cut_text(lhs, rhs, true),
        ScoselExpr::Before(lhs, rhs) => cut_text(lhs, rhs, false),
        other => Err(EvalIssue {
            kind: EvalIssueKind::UnsupportedOp,
            detail: format!(
                "纯文本截取只认 Text、After、Before，遇到 {}",
                describe(other)
            ),
        }),
    }
}

/// `after` 为真时取分隔串之后，否则取之前。
fn cut_text(lhs: &ScoselExpr, rhs: &ScoselExpr, after: bool) -> Result<String, EvalIssue> {
    let haystack = eval_text(lhs)?;
    let needle = eval_text(rhs)?;
    let Some(at) = haystack.find(&needle) else {
        return Err(EvalIssue {
            kind: EvalIssueKind::UnsupportedOp,
            detail: format!(
                "纯文本 {haystack:?} 里没有分隔串 {needle:?}，IDA 没给缺席时的截取结果"
            ),
        });
    };
    let end = at + needle.len();
    Ok(if after {
        haystack[end..].to_string()
    } else {
        haystack[..at].to_string()
    })
}

/// `StrEq` 的求值：文本全串相等 + noun 限定取交。
///
/// 两侧顺序在后缀写法里可能反过来，两种都认。
fn eval_str_eq(
    lhs: &ScoselExpr,
    rhs: &ScoselExpr,
    class_noun: u32,
    scope: &dyn ScoselScope,
    issues: &mut Vec<EvalIssue>,
) -> HashSet<RefU64> {
    let (attr, text) = match (lhs, rhs) {
        (ScoselExpr::Attr { .. }, ScoselExpr::Text(text)) => (lhs, text.as_str()),
        (ScoselExpr::Text(text), ScoselExpr::Attr { .. }) => (rhs, text.as_str()),
        // 两侧都不是「属性 vs 文本」：hunk 值就是这种形态——`DESC` 超过 120 字符时原文落在
        // hunk pages 里，`decode` 不产出 `Text`，这里做不了全串相等比较。
        _ => {
            issues.push(EvalIssue {
                kind: EvalIssueKind::HunkValue,
                detail: format!(
                    "等值比较的两侧不是「属性 vs 文本」：{} vs {}",
                    describe(lhs),
                    describe(rhs)
                ),
            });
            return HashSet::new();
        }
    };

    let ScoselExpr::Attr {
        attr_type,
        hash,
        start_subscript,
        end_subscript,
        int_qualifier,
        of,
        wrt,
    } = attr
    else {
        return HashSet::new();
    };

    if *attr_type != ATTR_TYPE_TEXT {
        issues.push(EvalIssue {
            kind: EvalIssueKind::UnsupportedAttribute,
            detail: format!("属性类型 {attr_type} 不是 Text（{ATTR_TYPE_TEXT}），首版只认文本属性"),
        });
        return HashSet::new();
    }

    let desc = desc_attribute_hash();
    if *hash != desc {
        issues.push(EvalIssue {
            kind: EvalIssueKind::UnsupportedAttribute,
            detail: format!("属性 hash {hash} 不是 DESC（{desc}），首版只认 DESC"),
        });
        return HashSet::new();
    }

    if *start_subscript != 1 || *end_subscript <= 0 {
        issues.push(EvalIssue {
            kind: EvalIssueKind::UnsupportedQualifier,
            detail: format!(
                "属性下标切片 [{start_subscript}..{end_subscript}] 未实现求值（仅支持 start=1 且 end>0）"
            ),
        });
        return HashSet::new();
    }

    if *int_qualifier != 0 {
        issues.push(EvalIssue {
            kind: EvalIssueKind::UnsupportedQualifier,
            detail: format!("属性整数限定符 int_qualifier={int_qualifier} 未实现求值"),
        });
        return HashSet::new();
    }

    if *wrt != AttributeWrt::None {
        issues.push(EvalIssue {
            kind: EvalIssueKind::UnsupportedQualifier,
            detail: format!("属性 WRT/\\NOUN 限定 {wrt:?} 未实现求值"),
        });
        return HashSet::new();
    }

    let noun = match of {
        Some(id_expr) => match noun_of_id_expr(id_expr) {
            Some(noun) => noun,
            None => {
                issues.push(EvalIssue {
                    kind: EvalIssueKind::UnsupportedQualifier,
                    detail: format!("1602 OF 限定不是 [2, <noun>, 6] 形状：{:?}", id_expr.words),
                });
                return HashSet::new();
            }
        },
        // `1601`（无 OF 限定，如 `ALL ZONE WITH ( DESC EQ '...' )`）：按规则头的 class_noun 缩窄，
        // 避免跨全 MDB 所有 noun 误命中。
        None => class_noun,
    };

    let mut hits = scope.refnos_with_attr_text(*hash, text);
    let domain = scope.refnos_of_noun(noun);
    hits.retain(|refno| domain.contains(refno));
    hits
}

/// 严格校验 `1602` 的 `DBE_IdExpression` 载荷为 `[2, <noun_hash>, 6]`（对应原序列
/// `[len=4, mode=2, noun_hash, type=6]`）。其他形态返回 `None`，由调用方记 `UnsupportedQualifier`。
fn noun_of_id_expr(id_expr: &IdExpr) -> Option<u32> {
    match id_expr.words.as_slice() {
        [ID_EXPR_OF_MODE, noun, ID_EXPR_NOUN_TYPE] => u32::try_from(*noun).ok(),
        _ => None,
    }
}

/// 把 AST 节点印成一句人可读的描述，进 issue 的 detail（排查时不用回看原始字节）。
fn describe(expr: &ScoselExpr) -> String {
    match expr {
        ScoselExpr::Attr {
            attr_type,
            hash,
            of,
            wrt,
            ..
        } => {
            format!(
                "Attr(type={attr_type}, hash={hash}, of={}, wrt={wrt:?})",
                of.is_some()
            )
        }
        ScoselExpr::Text(text) => format!("Text({text:?})"),
        ScoselExpr::After(..) => "After(..)".to_string(),
        ScoselExpr::Before(..) => "Before(..)".to_string(),
        ScoselExpr::StrEq(..) => "StrEq(..)".to_string(),
        ScoselExpr::Or(..) => "Or(..)".to_string(),
        ScoselExpr::And(..) => "And(..)".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::*;
    use crate::data_interface::scosel;

    /// 真库 hash 表（`library/scosel-semantics.md` §4）。
    const ZONE: u32 = 640_493;
    const REFGRD: u32 = 67_635_315;

    /// 夹具 scope：两张表 + 一份查询记录。
    #[derive(Default)]
    struct FixtureScope {
        texts: HashMap<(u32, String), HashSet<RefU64>>,
        nouns: HashMap<u32, HashSet<RefU64>>,
        asked: RefCell<Vec<(u32, String)>>,
    }

    impl FixtureScope {
        fn with_text(mut self, text: &str, refnos: &[u64]) -> Self {
            self.texts.insert(
                (desc_attribute_hash(), text.to_string()),
                refnos.iter().copied().map(RefU64).collect(),
            );
            self
        }

        fn with_noun(mut self, noun: u32, refnos: &[u64]) -> Self {
            self.nouns
                .insert(noun, refnos.iter().copied().map(RefU64).collect());
            self
        }
    }

    impl ScoselScope for FixtureScope {
        fn refnos_with_attr_text(&self, attr_hash: u32, text: &str) -> HashSet<RefU64> {
            self.asked.borrow_mut().push((attr_hash, text.to_string()));
            self.texts
                .get(&(attr_hash, text.to_string()))
                .cloned()
                .unwrap_or_default()
        }

        fn refnos_of_noun(&self, noun_hash: u32) -> HashSet<RefU64> {
            self.nouns.get(&noun_hash).cloned().unwrap_or_default()
        }
    }

    /// `1602,4,2,<noun>,6` 的 AST 形态（不含 `1701`）。
    fn of_noun(noun: u32) -> Option<IdExpr> {
        Some(IdExpr {
            words: vec![ID_EXPR_OF_MODE, noun as i32, ID_EXPR_NOUN_TYPE],
        })
    }

    fn attr_node(hash: u32, of: Option<IdExpr>) -> ScoselExpr {
        ScoselExpr::Attr {
            attr_type: ATTR_TYPE_TEXT,
            hash,
            start_subscript: 1,
            end_subscript: 120,
            int_qualifier: 0,
            of,
            wrt: AttributeWrt::None,
        }
    }

    /// `StrEq(Attr{hash, of}, Text(text))`。
    fn str_eq(hash: u32, of: Option<IdExpr>, text: &str) -> ScoselExpr {
        ScoselExpr::StrEq(
            Box::new(attr_node(hash, of)),
            Box::new(ScoselExpr::Text(text.to_string())),
        )
    }

    /// `/AREA01_PIPE` 形状：`ALL ZONE WITH (ATTRIB DESC OF ZONE EQ 'AREA01PIPE')`。
    fn desc_rule(noun: u32, text: &str) -> ScoselRule {
        ScoselRule {
            class_noun: noun,
            filter: str_eq(desc_attribute_hash(), of_noun(noun), text),
        }
    }

    fn kinds(outcome: &EvalOutcome) -> Vec<EvalIssueKind> {
        outcome.unsupported.iter().map(|issue| issue.kind).collect()
    }

    /// VAL-EVAL-001：单条「属性全串相等 + noun 限定」求值 = 两次查表的交集。
    #[test]
    fn a_desc_text_match_intersects_with_the_noun_qualifier() {
        let scope = FixtureScope::default()
            .with_text("AREA01PIPE", &[11, 22, 33])
            .with_noun(ZONE, &[11, 22, 99]);

        let outcome = evaluate(&desc_rule(ZONE, "AREA01PIPE"), &scope);

        assert_eq!(
            outcome.members,
            vec![RefU64(11), RefU64(22)],
            "DESC 命中的 3 个里只有 2 个是 ZONE，交集应只剩这 2 个"
        );
        assert!(
            outcome.unsupported.is_empty(),
            "27 条真实样本的形状不该产生 unsupported：{:?}",
            outcome.unsupported
        );
    }

    /// `1601`（无 OF 限定，如 `ALL ZONE WITH ( DESC EQ 'AREA01PIPE' )`）必须按规则头
    /// `rule.class_noun` 缩窄候选集，避免跨全 MDB 其他 noun 误命中。
    #[test]
    fn an_attr_without_of_narrows_by_the_rule_class_noun() {
        let scope = FixtureScope::default()
            .with_text("AREA01PIPE", &[11, 22, 33])
            .with_noun(ZONE, &[11, 22])
            .with_noun(REFGRD, &[33]);

        let rule = ScoselRule {
            class_noun: ZONE,
            filter: str_eq(desc_attribute_hash(), None, "AREA01PIPE"),
        };
        let encoded = scosel::encode(&scosel::Scosel {
            classes: vec![],
            rules: vec![rule.clone()],
        });
        assert!(
            encoded.contains(&scosel::OP_ATTR_NO_OF),
            "无 OF 必须写出 1601：{encoded:?}"
        );
        let decoded = scosel::decode(&encoded).expect("1601 规则应能解码");
        assert_eq!(decoded.rules, vec![rule]);

        let outcome = evaluate(&decoded.rules[0], &scope);
        assert_eq!(
            outcome.members,
            vec![RefU64(11), RefU64(22)],
            "33 是 REFGRD 而非 ZONE，无 OF 时必须按 class_noun 缩窄掉"
        );
        assert!(outcome.unsupported.is_empty());
    }

    /// 非 `4`（非 Text）的 `attr_type` 应能无损编解码，并在求值时显式报 `UnsupportedAttribute`。
    #[test]
    fn a_non_text_attr_type_decodes_cleanly_and_is_unsupported_on_eval() {
        let scope = FixtureScope::default()
            .with_text("AREA01PIPE", &[11])
            .with_noun(ZONE, &[11]);
        let rule = ScoselRule {
            class_noun: ZONE,
            filter: ScoselExpr::StrEq(
                Box::new(ScoselExpr::Attr {
                    attr_type: 1, // Int，非 Text(4)
                    hash: desc_attribute_hash(),
                    start_subscript: 1,
                    end_subscript: 120,
                    int_qualifier: 0,
                    of: of_noun(ZONE),
                    wrt: AttributeWrt::None,
                }),
                Box::new(ScoselExpr::Text("AREA01PIPE".to_string())),
            ),
        };
        let encoded = scosel::encode(&scosel::Scosel {
            classes: vec![],
            rules: vec![rule.clone()],
        });
        let decoded = scosel::decode(&encoded).expect("非 4 attr_type 应正常解码");
        assert_eq!(decoded.rules, vec![rule]);

        let outcome = evaluate(&decoded.rules[0], &scope);
        assert!(outcome.members.is_empty());
        assert_eq!(kinds(&outcome), vec![EvalIssueKind::UnsupportedAttribute]);
    }

    /// 自定义 `end_subscript`（如 50）可正常往返并求值；`start_subscript != 1` 或 `end_subscript <= 0`
    /// 报 `UnsupportedQualifier`。
    #[test]
    fn custom_end_subscript_round_trips_and_subslice_is_unsupported() {
        let scope = FixtureScope::default()
            .with_text("AREA01PIPE", &[11])
            .with_noun(ZONE, &[11]);
        let custom_end = ScoselRule {
            class_noun: ZONE,
            filter: ScoselExpr::StrEq(
                Box::new(ScoselExpr::Attr {
                    attr_type: ATTR_TYPE_TEXT,
                    hash: desc_attribute_hash(),
                    start_subscript: 1,
                    end_subscript: 50,
                    int_qualifier: 0,
                    of: of_noun(ZONE),
                    wrt: AttributeWrt::None,
                }),
                Box::new(ScoselExpr::Text("AREA01PIPE".to_string())),
            ),
        };
        let words = scosel::encode(&scosel::Scosel {
            classes: vec![],
            rules: vec![custom_end.clone()],
        });
        let decoded = scosel::decode(&words).expect("自定义 end_subscript 应正常解码");
        assert_eq!(decoded.rules, vec![custom_end]);
        let ok = evaluate(&decoded.rules[0], &scope);
        assert_eq!(ok.members, vec![RefU64(11)]);
        assert!(ok.unsupported.is_empty());

        let slice_start = ScoselRule {
            class_noun: ZONE,
            filter: ScoselExpr::StrEq(
                Box::new(ScoselExpr::Attr {
                    attr_type: ATTR_TYPE_TEXT,
                    hash: desc_attribute_hash(),
                    start_subscript: 2,
                    end_subscript: 120,
                    int_qualifier: 0,
                    of: of_noun(ZONE),
                    wrt: AttributeWrt::None,
                }),
                Box::new(ScoselExpr::Text("AREA01PIPE".to_string())),
            ),
        };
        let outcome = evaluate(&slice_start, &scope);
        assert!(outcome.members.is_empty());
        assert_eq!(kinds(&outcome), vec![EvalIssueKind::UnsupportedQualifier]);

        let non_positive_end = ScoselRule {
            class_noun: ZONE,
            filter: ScoselExpr::StrEq(
                Box::new(ScoselExpr::Attr {
                    attr_type: ATTR_TYPE_TEXT,
                    hash: desc_attribute_hash(),
                    start_subscript: 1,
                    end_subscript: 0,
                    int_qualifier: 0,
                    of: of_noun(ZONE),
                    wrt: AttributeWrt::None,
                }),
                Box::new(ScoselExpr::Text("AREA01PIPE".to_string())),
            ),
        };
        let outcome = evaluate(&non_positive_end, &scope);
        assert!(outcome.members.is_empty());
        assert_eq!(kinds(&outcome), vec![EvalIssueKind::UnsupportedQualifier]);
    }

    /// VAL-EVAL-002：`Or` 求并集，并去重。
    #[test]
    fn or_takes_the_union_without_duplicates() {
        let scope = FixtureScope::default()
            .with_text("AREA01GRID", &[1, 2])
            .with_text("PLANTGRID", &[2, 3])
            .with_noun(REFGRD, &[1, 2, 3]);
        let rule = ScoselRule {
            class_noun: REFGRD,
            filter: ScoselExpr::Or(
                Box::new(str_eq(
                    desc_attribute_hash(),
                    of_noun(REFGRD),
                    "AREA01GRID",
                )),
                Box::new(str_eq(
                    desc_attribute_hash(),
                    of_noun(REFGRD),
                    "PLANTGRID",
                )),
            ),
        };

        let outcome = evaluate(&rule, &scope);

        assert_eq!(
            outcome.members,
            vec![RefU64(1), RefU64(2), RefU64(3)],
            "并集要含两侧全部元素，且 2 只出现一次"
        );
        assert!(outcome.unsupported.is_empty());
    }

    /// VAL-EVAL-003：`And` 求交集。
    #[test]
    fn and_takes_the_intersection_of_both_sides() {
        let scope = FixtureScope::default()
            .with_text("AREA01PIPE", &[1, 2, 3])
            .with_text("AREA02PIPE", &[2, 3, 4])
            .with_noun(ZONE, &[1, 2, 3, 4]);
        let rule = ScoselRule {
            class_noun: ZONE,
            filter: ScoselExpr::And(
                Box::new(str_eq(desc_attribute_hash(), of_noun(ZONE), "AREA01PIPE")),
                Box::new(str_eq(desc_attribute_hash(), of_noun(ZONE), "AREA02PIPE")),
            ),
        };

        let outcome = evaluate(&rule, &scope);

        assert_eq!(
            outcome.members,
            vec![RefU64(2), RefU64(3)],
            "交集应恰为两侧重叠的 2、3"
        );
        assert!(outcome.unsupported.is_empty());
    }

    /// VAL-EVAL-004：非 `DESC` 属性进 `unsupported`，绝不静默返回空。
    #[test]
    fn an_attribute_other_than_desc_is_recorded_as_unsupported() {
        let scope = FixtureScope::default()
            .with_text("AREA01PIPE", &[11])
            .with_noun(ZONE, &[11]);
        let name = e3d_attlib::db1_hash("NAME");
        let rule = ScoselRule {
            class_noun: ZONE,
            filter: str_eq(name, of_noun(ZONE), "AREA01PIPE"),
        };

        let outcome = evaluate(&rule, &scope);

        assert!(outcome.members.is_empty(), "认不出的属性不该有命中");
        assert_eq!(
            kinds(&outcome),
            vec![EvalIssueKind::UnsupportedAttribute],
            "必须记一条 UnsupportedAttribute，不能静默返回空"
        );
        assert!(
            outcome.unsupported[0].detail.contains(&name.to_string()),
            "detail 里要能看出是哪个 hash：{:?}",
            outcome.unsupported[0]
        );
    }

    /// VAL-EVAL-005：`Before(..)` 记 `UnsupportedOp`，不 panic、不静默。
    #[test]
    fn a_before_node_is_recorded_as_unsupported() {
        let scope = FixtureScope::default();
        let rule = ScoselRule {
            class_noun: ZONE,
            filter: ScoselExpr::Before(
                Box::new(attr_node(desc_attribute_hash(), of_noun(ZONE))),
                Box::new(ScoselExpr::Text("AREA01".to_string())),
            ),
        };

        let outcome = evaluate(&rule, &scope);

        assert!(outcome.members.is_empty(), "未实现的操作符不该给出命中");
        assert_eq!(kinds(&outcome), vec![EvalIssueKind::UnsupportedOp]);
    }

    /// VAL-EVAL-006：畸形 `1602` OF、非 0 `int_qualifier`、非空 `WRT` 均进 `unsupported`。
    #[test]
    fn a_qualifier_that_is_not_a_noun_restriction_is_unsupported() {
        let scope = FixtureScope::default()
            .with_text("AREA01PIPE", &[11])
            .with_noun(ZONE, &[11]);

        for bad_of in [
            vec![2, ZONE as i32, 4],
            vec![2, ZONE as i32, 3],
            vec![1, ZONE as i32, 6],
            vec![2, ZONE as i32],
            vec![2, ZONE as i32, 6, 1701],
            vec![2, -1, 6],
        ] {
            let rule = ScoselRule {
                class_noun: ZONE,
                filter: str_eq(
                    desc_attribute_hash(),
                    Some(IdExpr {
                        words: bad_of.clone(),
                    }),
                    "AREA01PIPE",
                ),
            };
            let outcome = evaluate(&rule, &scope);
            assert!(outcome.members.is_empty(), "畸形 OF {bad_of:?} 不应有命中");
            assert_eq!(
                kinds(&outcome),
                vec![EvalIssueKind::UnsupportedQualifier],
                "畸形 OF {bad_of:?} 应记 UnsupportedQualifier"
            );
        }

        let with_int_qual = ScoselRule {
            class_noun: ZONE,
            filter: ScoselExpr::StrEq(
                Box::new(ScoselExpr::Attr {
                    attr_type: ATTR_TYPE_TEXT,
                    hash: desc_attribute_hash(),
                    start_subscript: 1,
                    end_subscript: 120,
                    int_qualifier: 1,
                    of: of_noun(ZONE),
                    wrt: AttributeWrt::None,
                }),
                Box::new(ScoselExpr::Text("AREA01PIPE".to_string())),
            ),
        };
        assert_eq!(
            kinds(&evaluate(&with_int_qual, &scope)),
            vec![EvalIssueKind::UnsupportedQualifier]
        );

        let with_wrt = ScoselRule {
            class_noun: ZONE,
            filter: ScoselExpr::StrEq(
                Box::new(ScoselExpr::Attr {
                    attr_type: ATTR_TYPE_TEXT,
                    hash: desc_attribute_hash(),
                    start_subscript: 1,
                    end_subscript: 120,
                    int_qualifier: 0,
                    of: of_noun(ZONE),
                    wrt: AttributeWrt::Noun {
                        noun: ZONE,
                        index: 1,
                    },
                }),
                Box::new(ScoselExpr::Text("AREA01PIPE".to_string())),
            ),
        };
        let wrt_outcome = evaluate(&with_wrt, &scope);
        assert!(wrt_outcome.members.is_empty());
        assert_eq!(
            kinds(&wrt_outcome),
            vec![EvalIssueKind::UnsupportedQualifier]
        );
    }

    /// hunk 值：等值比较的两侧不是「属性 vs 文本」时记 `HunkValue`。
    #[test]
    fn a_comparison_without_a_text_literal_is_recorded_as_a_hunk_value() {
        let scope = FixtureScope::default()
            .with_text("AREA01PIPE", &[11])
            .with_noun(ZONE, &[11]);
        let attr = || Box::new(attr_node(desc_attribute_hash(), of_noun(ZONE)));
        let rule = ScoselRule {
            class_noun: ZONE,
            filter: ScoselExpr::StrEq(attr(), attr()),
        };

        let outcome = evaluate(&rule, &scope);

        assert!(outcome.members.is_empty());
        assert_eq!(kinds(&outcome), vec![EvalIssueKind::HunkValue]);
    }

    /// 裸操作数当条件（既不是 `StrEq` 也不是算子）：记 `UnsupportedOp`，不 panic。
    #[test]
    fn a_bare_operand_in_condition_position_is_unsupported() {
        let scope = FixtureScope::default();
        let rule = ScoselRule {
            class_noun: ZONE,
            filter: attr_node(desc_attribute_hash(), of_noun(ZONE)),
        };

        let outcome = evaluate(&rule, &scope);

        assert!(outcome.members.is_empty());
        assert_eq!(kinds(&outcome), vec![EvalIssueKind::UnsupportedOp]);
    }

    /// VAL-EVAL-007：27 条真实样本全部 `decode` + `evaluate` 成功，`unsupported` 全空。
    #[test]
    fn every_real_sample_evaluates_without_unsupported() {
        let samples = real_samples();
        assert_eq!(samples.len(), 27, "样本数");

        let scope = AnyTextScope::default();

        let mut nouns_seen = HashSet::new();
        for (name, words) in &samples {
            let parsed =
                scosel::decode(words).unwrap_or_else(|error| panic!("{name} 解不开：{error}"));
            assert_eq!(parsed.rules.len(), 1, "{name} 应只有一条规则");
            let outcome = evaluate(&parsed.rules[0], &scope);
            assert!(
                outcome.unsupported.is_empty(),
                "{name} 是已确认形状，不该有 unsupported：{:?}",
                outcome.unsupported
            );
            assert_eq!(
                outcome.members,
                vec![RefU64(AnyTextScope::HIT)],
                "{name} 应命中夹具元素"
            );
            nouns_seen.extend(scope.asked_nouns.borrow().iter().copied());
        }
        assert_eq!(
            nouns_seen,
            HashSet::from([ZONE, REFGRD]),
            "24 条 ZONE 与 3 条 REFGRD 两个 noun 分支都要走到"
        );
        assert!(
            scope.asked_texts.borrow().iter().any(|t| t == "AREA01PIPE"),
            "求值要把 DESC 原文交给 scope：{:?}",
            scope.asked_texts.borrow()
        );
    }

    #[derive(Default)]
    struct AnyTextScope {
        asked_nouns: RefCell<Vec<u32>>,
        asked_texts: RefCell<Vec<String>>,
    }

    impl AnyTextScope {
        const HIT: u64 = 42;
    }

    impl ScoselScope for AnyTextScope {
        fn refnos_with_attr_text(&self, attr_hash: u32, text: &str) -> HashSet<RefU64> {
            assert_eq!(attr_hash, desc_attribute_hash(), "真实样本只该查 DESC");
            self.asked_texts.borrow_mut().push(text.to_string());
            HashSet::from([RefU64(Self::HIT)])
        }

        fn refnos_of_noun(&self, noun_hash: u32) -> HashSet<RefU64> {
            self.asked_nouns.borrow_mut().push(noun_hash);
            HashSet::from([RefU64(Self::HIT)])
        }
    }

    /// VAL-EVAL-008：`members` 按 `RefU64` 位模式排序，连续求值 3 次逐字相等。
    #[test]
    fn members_are_sorted_by_refno_so_repeated_evaluation_agrees() {
        let scope = FixtureScope::default()
            .with_text("AREA01PIPE", &[50, 7, 900, 3, 42])
            .with_noun(ZONE, &[50, 7, 900, 3, 42]);
        let rule = desc_rule(ZONE, "AREA01PIPE");

        let first = evaluate(&rule, &scope);
        let second = evaluate(&rule, &scope);
        let third = evaluate(&rule, &scope);

        assert_eq!(
            first.members,
            vec![RefU64(3), RefU64(7), RefU64(42), RefU64(50), RefU64(900)],
            "members 必须按 refno 升序"
        );
        assert_eq!(first, second, "同一规则第二次求值要逐字相同");
        assert_eq!(second, third, "同一规则第三次求值要逐字相同");
    }

    /// VAL-EVAL-009：区分大小写、不裁剪尾空格（与 IDA `402` `LicFeatureCheckOut_StrEq` 对齐）。
    #[test]
    fn matching_is_case_sensitive_in_the_first_version() {
        let scope = FixtureScope::default()
            .with_text("AREA01PIPE", &[11])
            .with_noun(ZONE, &[11]);

        let lower = evaluate(&desc_rule(ZONE, "area01pipe"), &scope);
        assert!(lower.members.is_empty(), "小写查询不该命中大写原文");
        assert!(
            lower.unsupported.is_empty(),
            "大小写不同是「没命中」，不是「算不出来」"
        );
        assert_eq!(
            scope.asked.borrow().last().map(|(_, text)| text.as_str()),
            Some("area01pipe"),
            "求值器必须把原文原样交给 scope，不得折叠大小写"
        );

        let exact = evaluate(&desc_rule(ZONE, "AREA01PIPE"), &scope);
        assert_eq!(exact.members, vec![RefU64(11)], "逐字相同的原文要命中");

        let spaced = evaluate(&desc_rule(ZONE, "AREA01PIPE "), &scope);
        assert!(spaced.members.is_empty(), "尾部多一个空格不是同一串");
        assert!(
            spaced.unsupported.is_empty(),
            "尾空格不同是「没命中」，不是「算不出来」"
        );
        assert_eq!(
            scope.asked.borrow().last().map(|(_, text)| text.as_str()),
            Some("AREA01PIPE "),
            "尾部空格必须原样交给 scope，不得裁掉"
        );
    }

    /// `1306`：纯文本 After 取分隔串之后，区分大小写、保留分隔串两侧的空格。
    #[test]
    fn after_on_plain_text_takes_the_suffix_past_the_delimiter() {
        let cut = ScoselExpr::After(
            Box::new(ScoselExpr::Text("AREA01-PIPE ".to_string())),
            Box::new(ScoselExpr::Text("-".to_string())),
        );
        assert_eq!(eval_text(&cut).unwrap(), "PIPE ");

        let missed_case = eval_text(&ScoselExpr::After(
            Box::new(ScoselExpr::Text("ABC".to_string())),
            Box::new(ScoselExpr::Text("b".to_string())),
        ))
        .unwrap_err();
        assert_eq!(missed_case.kind, EvalIssueKind::UnsupportedOp);
        assert!(
            missed_case.detail.contains("ABC") && missed_case.detail.contains("\"b\""),
            "大小写不同应报「没找到 b」，不得折成 C：{}",
            missed_case.detail
        );

        let outcome = evaluate(
            &ScoselRule {
                class_noun: ZONE,
                filter: cut,
            },
            &FixtureScope::default(),
        );
        assert!(outcome.members.is_empty());
        assert_eq!(kinds(&outcome), vec![EvalIssueKind::UnsupportedOp]);
    }

    /// `1307`：纯文本 Before 取分隔串之前；分隔串不在（含大小写不同）时报错，不另造一截。
    #[test]
    fn before_on_plain_text_takes_the_prefix_up_to_the_delimiter() {
        let cut = ScoselExpr::Before(
            Box::new(ScoselExpr::Text("AREA01 PIPE".to_string())),
            Box::new(ScoselExpr::Text(" PIPE".to_string())),
        );
        assert_eq!(eval_text(&cut).unwrap(), "AREA01");

        let missed_case = eval_text(&ScoselExpr::Before(
            Box::new(ScoselExpr::Text("ABC".to_string())),
            Box::new(ScoselExpr::Text("b".to_string())),
        ))
        .unwrap_err();
        assert_eq!(missed_case.kind, EvalIssueKind::UnsupportedOp);

        let outcome = evaluate(
            &ScoselRule {
                class_noun: ZONE,
                filter: cut,
            },
            &FixtureScope::default(),
        );
        assert!(outcome.members.is_empty());
        assert_eq!(kinds(&outcome), vec![EvalIssueKind::UnsupportedOp]);
    }

    /// `DESC` 的 hash 必须与真库 hash 表一致（`library/scosel-semantics.md` §4）。
    #[test]
    fn the_desc_hash_agrees_with_the_known_hash_table() {
        assert_eq!(desc_attribute_hash(), 604_480, "DESC 的 db1 哈希");
        assert_eq!(e3d_attlib::db1_hash("ZONE"), ZONE);
        assert_eq!(e3d_attlib::db1_hash("REFGRD"), REFGRD);
    }

    /// 夹具里那 27 条真实 `SCOSEL` 原字（与 `scosel.rs` 的测试读同一份文件）。
    fn real_samples() -> Vec<(String, Vec<i32>)> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/group-contract/scosel-real-samples.json"
        );
        let text = std::fs::read_to_string(path).expect("read scosel-real-samples.json");
        let value: serde_json::Value = serde_json::from_str(&text).expect("parse json");
        value["samples"]
            .as_array()
            .expect("samples array")
            .iter()
            .map(|sample| {
                let name = sample["name"].as_str().unwrap_or_default().to_owned();
                let words = sample["words"]
                    .as_array()
                    .expect("words array")
                    .iter()
                    .map(|word| i32::try_from(word.as_i64().expect("int word")).expect("fits i32"))
                    .collect();
                (name, words)
            })
            .collect()
    }
}
