//! GPSET 规则成员 `SCOSEL` 的编解码：序列化栈机 ↔ 表达式树（只管编解码，不求值、不接线）。
//!
//! `SCOSEL` 是 `DB_Collection` 的序列化栈机，权威格式经 `core.dll` IDA 反编译
//! （`DBE_Attribute::asIntArray` `0x59D7350` / `constructFromIntArray` `0x59D7B30`）确证：
//!
//! - 容器层：`100016,1` 头部、`100009` class 段、`100007,<noun_hash>`（`ALL <NOUN>`，是 NOUN 哈希，
//!   不是属性哈希）、`100015` filter 段、`100008`=MEMBERS、`100017`=ITEMS、`100036`=JUST、
//!   `100001`=`<id-expr>`；
//! - 表达式层是 **100% 纯后缀栈机**：每个 `106`（`DBE_Attribute`）整体作为一个操作数入栈，
//!   `118`（文本字面量，载荷为 Unicode 标量码点）入栈，二元算子（`402` / `1306` / `1307` / `301` / `302`）
//!   弹两个、压回一个，段末栈深恰好 1。
//!
//! 四道结构自检兜住边界，绝不静默跳过不认识的字：
//!
//! 1. 总字数：首字 `word_count` 必须等于数组长度；
//! 2. 段长度：`100015` 声明的长度必须被表达式恰好读完——操作数读过段尾报 [`ScoselError::Truncated`]，
//!    段里读到容器层 opcode（长度偏长）报 [`ScoselError::Malformed`]；
//! 3. 栈深度：算子弹栈不足两个、或段读完时栈里不是恰好一棵树，报 [`ScoselError::Malformed`]；
//! 4. 规则配对与段后 opcode：每段读完下一个字必须是已认的容器层 opcode，否则报 `Unsupported`；
//!    `100009` 里的每个 `100007` 都必须配对到对应的 `100015` filter 段，绝不静默丢弃成空规则。
//!
//! | 字 | 布局 | 说明 |
//! |---|---|---|
//! | `[word_count]` | 数组总字数，**含自身** | 27 条真实样本逐条成立 |
//! | `100016,1` | 头部，值必须是 `1` | 固定头 |
//! | `100009,N,<word>×(N-1)` | `N` 是段字数，**含 `N` 自身、不含 `100009`** | 样本 `100009,3,100007,640493` |
//! | `100007,<noun_hash>` | 规则组（`ALL <NOUN>`），载荷为 NOUN hash | 与紧随其后的 `100015` 配对 |
//! | `100015,<len>,1,<expr>×(<len>-2)` | `len` **含自身** | 表达式后缀栈 |
//! | `100011` / `100012` | 段边界，无操作数 | 容器段分隔 |
//! | `100001` | `100009` 内的 id-expr，可选 MEMBERS / ITEMS：长度口径不完整，段内或段外遇到即报 [`ScoselError::Undecoded`] | 不猜长度、不当成 class id |
//! | `106,<type>,<hash>,<start>,<end>,<qual>,<of>,<wrt>` | 单个 `DBE_Attribute` 节点，**入栈一个操作数** | `type=4` 是 Text，`end=120` 是 DESC 最大长度 |
//! | `1601` \| `1602,<len>,<words[len-1]>` | `DBE_Attribute` 的 OF 段：`1601`=无 OF，`1602`=有 OF（`len` 含自身，不含 `1602` 与 `1701`） | 样本 `[4, 2, 640493, 6]` |
//! | `1701` \| `1702,<len>,<words[len-1]>` \| `1703,<noun>,<idx>` | `DBE_Attribute` 的 WRT / `\NOUN` 段：`1701`=无，`1702`=WRT，`1703`=`\<NOUN>[idx]` | 样本 `1701` |
//! | `118,N,<codepoint>×N` | 文本字面量，一字一个 Unicode 码点，**入栈一个操作数** | 非法码点报 `Malformed` |
//! | `402` / `1306` / `1307` / `301` / `302` | 纯栈二元算子，各 1 字，弹 2 压 1：StrEq（区分大小写、不裁剪尾空格、全串相等）/ After / Before / Or / And | `1306` 取 b 之后，`1307` 取 b 之前 |

use std::fmt;

/// 头部：属性 id 段，值恒为 `1`。
pub const OP_ATTRIBUTE_ID: i32 = 100_016;
/// class 段：`100009,N,<word>×(N-1)`。
pub const OP_CLASS: i32 = 100_009;
/// 规则组：`100007,<noun_hash>`（`ALL <NOUN>`），其后配对 [`OP_FILTER`] 段。
pub const OP_RULE_GROUP: i32 = 100_007;
/// `MEMBERS` 容器 opcode（暂未解码）。
pub const OP_MEMBERS: i32 = 100_008;
/// `ITEMS` 容器 opcode（暂未解码）。
pub const OP_ITEMS: i32 = 100_017;
/// `JUST` 容器 opcode（暂未解码）。
pub const OP_JUST: i32 = 100_036;
/// `100009` 内的 `<id-expr> [MEMBERS|ITEMS]`：后续长度口径不完整，遇到即报 [`ScoselError::Undecoded`]。
pub const OP_EXPLICIT_GROUP: i32 = 100_001;
/// filter 表达式段：`100015,<len>,1,<expr>×(<len>-2)`。
pub const OP_FILTER: i32 = 100_015;
/// 段边界，无操作数。
pub const OP_SEGMENT_BOUNDARIES: [i32; 2] = [100_011, 100_012];
/// 属性引用：`DBE_Attribute`。
pub const OP_ATTR_REF: i32 = 106;
/// `DBE_Attribute` 的 OF 段：无 `OF`。
pub const OP_ATTR_NO_OF: i32 = 1601;
/// `DBE_Attribute` 的 OF 段：有 `OF <DBE_IdExpression>`。
pub const OP_ATTR_OF: i32 = 1602;
/// `DBE_Attribute` 的 WRT 段：无 `WRT`、无 `\NOUN`。
pub const OP_ATTR_NO_WRT: i32 = 1701;
/// `DBE_Attribute` 的 WRT 段：`WRT <DBE_IdExpression>`。
pub const OP_ATTR_WRT: i32 = 1702;
/// `DBE_Attribute` 的 WRT 段：`\<NOUN>[idx]`。
pub const OP_ATTR_WRT_NOUN: i32 = 1703;
/// 未支持的 `DBE_Attribute` 可选前缀子段：遇到即报 [`ScoselError::Unsupported`]。
pub const OP_ATTR_PREFIX_2100: i32 = 2100;
/// 未支持的 `DBE_Attribute` 可选前缀子段：遇到即报 [`ScoselError::Unsupported`]。
pub const OP_ATTR_PREFIX_2200: i32 = 2200;
/// 文本字面量：`118,N,<codepoint>×N`。
pub const OP_TEXT: i32 = 118;
/// 字符串相等（`LicFeatureCheckOut_StrEq`：区分大小写、不裁剪尾空格、全串相等）。
pub const OP_STR_EQ: i32 = 402;
/// after（`DBE_After`：取 b 之后的子串）。与 `402` 一样是 1 字二元栈算子。
pub const OP_AFTER: i32 = 1306;
/// before（`DBE_Before`：取 b 之前的子串）。与 `1306` 一样是 1 字二元栈算子。
pub const OP_BEFORE: i32 = 1307;
/// OR（并集）。
pub const OP_OR: i32 = 301;
/// AND（交集）。
pub const OP_AND: i32 = 302;

/// `DB_Attribute::type(attr)` 中文本属性的类型码（样本里 `DESC` 为 `4`）。
pub const ATTR_TYPE_TEXT: i32 = 4;

const ATTRIBUTE_ID_VALUE: i32 = 1;
const FILTER_LEAD: i32 = 1;
/// 容器层 opcode 都在这之上，表达式层都在这之下。
const CONTAINER_OPCODE_FLOOR: i32 = 100_000;

/// 解码结果：class 段与规则组，按存储原序。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scosel {
    pub classes: Vec<i32>,
    pub rules: Vec<ScoselRule>,
}

/// 一个规则组：`100007` 的 NOUN hash（`ALL <NOUN>`）与配对的 `100015` filter 表达式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoselRule {
    /// `100007` 的操作数：目标元素类型的 NOUN hash（如 `640493` = `ZONE`）。
    pub class_noun: u32,
    pub filter: ScoselExpr,
}

/// `DBE_IdExpression` 载荷：序列化为 `<len> <words[len-1]>`（`len` 含自身，至少为 1；
/// 不含外层的 `1602` / `1702` 标签，也不含紧随其后的 `1701`）。
///
/// 例如 `OF ZONE` 在样本中序列化为 `1602, 4, 2, 640493, 6`，这里只存 `[2, 640493, 6]`
/// （`2` = OF 导航模式，`640493` = `ZONE` noun hash，`6` = `DBE_IdNoun` 类型码）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdExpr {
    pub words: Vec<i32>,
}

/// `DBE_Attribute` 尾部的 WRT / `\NOUN` 限定段（紧跟在 `1601` / `1602` 之后）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AttributeWrt {
    /// `1701`：无 `WRT`、无 `\NOUN`。
    #[default]
    None,
    /// `1702 <len> <words[len-1]>`：`WRT <DBE_IdExpression>`。
    Wrt(IdExpr),
    /// `1703 <noun_hash> <index>`：`\<NOUN>[idx]`。
    Noun { noun: u32, index: i32 },
}

/// filter 表达式树，节点照 IDA 确证的 opcode 语义命名；求值不在这里。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScoselExpr {
    /// `106`：`DBE_Attribute` 单个节点（含固定 5 字 + OF 段 + WRT 段），整体入栈一个操作数。
    Attr {
        /// `DB_Attribute::type(attr)`（样本中 `4` = Text，不是长度）。
        attr_type: i32,
        /// 属性 hash（样本中 `604480` = `DESC`）。
        hash: u32,
        /// 1-based 起始下标（样本中 `1`；`-1` 表示动态下标）。
        start_subscript: i32,
        /// 1-based 结束下标（样本中 `120` = `DESC` 最大长度）。
        end_subscript: i32,
        /// 整数限定符（样本中 `0`）。
        int_qualifier: i32,
        /// `None` 对应 `1601`（无 `OF`）；`Some` 对应 `1602 <len> <words[len-1]>`。
        of: Option<IdExpr>,
        /// `1701` / `1702` / `1703`。
        wrt: AttributeWrt,
    },
    /// `118`：文本字面量（Unicode 标量码点序列）。
    Text(String),
    /// `1306`：after（取右侧文本在左侧文本里第一次出现之后的子串）。
    After(Box<ScoselExpr>, Box<ScoselExpr>),
    /// `1307`：before（取右侧文本在左侧文本里第一次出现之前的子串）。
    Before(Box<ScoselExpr>, Box<ScoselExpr>),
    /// `402`：字符串相等（区分大小写、不裁剪尾空格、全串相等）。
    StrEq(Box<ScoselExpr>, Box<ScoselExpr>),
    /// `301`：OR（并集）。
    Or(Box<ScoselExpr>, Box<ScoselExpr>),
    /// `302`：AND（交集）。
    And(Box<ScoselExpr>, Box<ScoselExpr>),
}

/// 解码失败；下标都是在 `SCOSEL` 数组里的位置，拿真库样本能直接对上。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScoselError {
    /// 不在已支持子集里的 opcode。
    Unsupported { opcode: i32, index: usize },
    /// 已识别、但操作数布局未查清的 opcode（`100001`）：不猜后面几个字。
    Undecoded { opcode: i32, index: usize },
    /// `index` 处的 opcode 要读到下标 `needs`，数组或所在段只到 `end`。
    Truncated {
        index: usize,
        needs: usize,
        end: usize,
    },
    /// 结构自检不过：总字数、头部、计数字、栈深度、孤立 `100007`、非法码点等。
    Malformed { index: usize, reason: &'static str },
}

impl fmt::Display for ScoselError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported { opcode, index } => {
                write!(f, "SCOSEL unsupported opcode {opcode}（下标 {index}）")
            }
            Self::Undecoded { opcode, index } => {
                write!(
                    f,
                    "SCOSEL opcode {opcode} 已识别但布局未查清（下标 {index}）"
                )
            }
            Self::Truncated { index, needs, end } => {
                write!(
                    f,
                    "SCOSEL 下标 {index} 处要读到下标 {needs}，数据只到 {end}"
                )
            }
            Self::Malformed { index, reason } => write!(f, "SCOSEL 下标 {index}：{reason}"),
        }
    }
}

impl std::error::Error for ScoselError {}

/// 解码一段 `SCOSEL`（int 数组，含首字 `word_count`）。
pub fn decode(words: &[i32]) -> Result<Scosel, ScoselError> {
    let len = words.len();
    let declared = slice(words, 0, 0, 1, len)?[0];
    if usize::try_from(declared).ok() != Some(len) {
        return Err(malformed(0, "首字 word_count 与数组长度不符"));
    }
    if slice(words, 1, 1, 1, len)?[0] != OP_ATTRIBUTE_ID {
        return Err(malformed(1, "头部应以 100016 开头"));
    }
    if slice(words, 1, 2, 1, len)?[0] != ATTRIBUTE_ID_VALUE {
        return Err(malformed(2, "100016 的值应为 1"));
    }
    let mut scosel = Scosel::default();
    // `100009` 段里读到的 `(100007 下标, class_noun)`，按原序等待后续 `100015` 配对。
    // 解码结束时必须全部配对完毕，不允许静默丢弃成空规则。
    let mut pending_nouns: std::collections::VecDeque<(usize, u32)> =
        std::collections::VecDeque::new();
    let mut at = 3;
    while at < len {
        let opcode = words[at];
        match opcode {
            OP_CLASS => {
                // `100009,<N>,<word>×(N-1)`：`N` 是段字数，含自身、不含 opcode。
                // 样本 `100009,3,100007,640493`：段内除 N 之外为 `100007,640493`（ALL ZONE）。
                let segment = count_operand(words, at, len)?;
                if segment == 0 {
                    return Err(malformed(at + 1, "100009 的段字数不能为 0（至少含自身）"));
                }
                let body = slice(words, at, at + 2, segment - 1, len)?;
                let mut cursor = 0;
                while cursor < body.len() {
                    if body[cursor] == OP_EXPLICIT_GROUP {
                        // IDA：`100001` 在 `100009` 内，后面是一段表达式加可选
                        // `100008`/`100017`。长度口径不完整，停在 opcode 上，
                        // 不把它当成 class id，也不猜要吞掉后面几个字。
                        return Err(ScoselError::Undecoded {
                            opcode: OP_EXPLICIT_GROUP,
                            index: at + 2 + cursor,
                        });
                    }
                    if body[cursor] == OP_RULE_GROUP {
                        let noun_word = *body.get(cursor + 1).ok_or_else(|| {
                            malformed(at + 2 + cursor, "100009 段里的 100007 后面缺 NOUN hash")
                        })?;
                        pending_nouns.push_back((at + 2 + cursor, noun_word as u32));
                        cursor += 2;
                    } else {
                        scosel.classes.push(body[cursor]);
                        cursor += 1;
                    }
                }
                at += 1 + segment;
            }
            OP_RULE_GROUP => {
                // 段外的 `100007,<noun_hash>` 形式：后必须紧跟 `100015` filter 段。
                let class_noun = slice(words, at, at + 1, 1, len)?[0] as u32;
                let filter_at = at + 2;
                if slice(words, at, filter_at, 1, len)?[0] != OP_FILTER {
                    return Err(malformed(
                        filter_at,
                        "100007 规则组后应紧跟 100015 filter 段",
                    ));
                }
                let (filter, next) = decode_filter(words, filter_at)?;
                scosel.rules.push(ScoselRule { class_noun, filter });
                at = next;
            }
            OP_FILTER => {
                let Some((_, class_noun)) = pending_nouns.pop_front() else {
                    return Err(malformed(at, "100015 filter 段前面没有 100007 规则组"));
                };
                let (filter, next) = decode_filter(words, at)?;
                scosel.rules.push(ScoselRule { class_noun, filter });
                at = next;
            }
            OP_EXPLICIT_GROUP => return Err(ScoselError::Undecoded { opcode, index: at }),
            _ if OP_SEGMENT_BOUNDARIES.contains(&opcode) => at += 1,
            _ => return Err(ScoselError::Unsupported { opcode, index: at }),
        }
    }
    if let Some((index, _)) = pending_nouns.pop_front() {
        return Err(malformed(
            index,
            "100009 段里的 100007 缺少对应的 100015 filter 段",
        ));
    }
    Ok(scosel)
}

/// `100015,<len>,1,<expr>×…`：返回表达式树与段后的下标。
///
/// `len` **含自身**：35 字真实样本 `len=27` 落在下标 8，`8+27=35` 正好是数组末；60 字样本
/// `len=52` 同理。`len` 在 `at+1`，所以段尾是 `at + 1 + len`，表达式从 `at+3` 读到那里。
fn decode_filter(words: &[i32], at: usize) -> Result<(ScoselExpr, usize), ScoselError> {
    let segment = count_operand(words, at, words.len())?;
    if segment < 2 {
        return Err(malformed(
            at + 1,
            "100015 的段字数至少为 2（含自身与 1）",
        ));
    }
    if slice(words, at, at + 2, 1, words.len())?[0] != FILTER_LEAD {
        return Err(malformed(at + 2, "100015 的长度之后应为 1"));
    }
    let start = at + 3;
    let end = at + 1 + segment;
    slice(words, at, start, end.saturating_sub(start), words.len())?;
    Ok((decode_expr(words, start, end)?, end))
}

/// 后缀表达式 `words[start..end]`：操作数入栈，算子弹两个压一个；读到段尾必须恰好剩一棵树。
fn decode_expr(words: &[i32], start: usize, end: usize) -> Result<ScoselExpr, ScoselError> {
    let mut stack = Vec::new();
    let mut at = start;
    while at < end {
        let opcode = words[at];
        match opcode {
            OP_ATTR_REF => {
                let (attr, next) = decode_attr(words, at, end)?;
                stack.push(attr);
                at = next;
            }
            OP_TEXT => {
                let count = count_operand(words, at, end)?;
                let chars = slice(words, at, at + 2, count, end)?;
                let text = chars
                    .iter()
                    .enumerate()
                    .map(|(offset, &word)| {
                        u32::try_from(word)
                            .ok()
                            .and_then(char::from_u32)
                            .ok_or_else(|| {
                                malformed(at + 2 + offset, "118 字面量里有非法 Unicode 码点")
                            })
                    })
                    .collect::<Result<String, _>>()?;
                stack.push(ScoselExpr::Text(text));
                at += 2 + count;
            }
            OP_AFTER | OP_BEFORE | OP_STR_EQ | OP_OR | OP_AND => {
                let (Some(rhs), Some(lhs)) = (stack.pop(), stack.pop()) else {
                    return Err(malformed(at, "算子弹栈不足两个操作数"));
                };
                let (lhs, rhs) = (Box::new(lhs), Box::new(rhs));
                stack.push(match opcode {
                    OP_AFTER => ScoselExpr::After(lhs, rhs),
                    OP_BEFORE => ScoselExpr::Before(lhs, rhs),
                    OP_STR_EQ => ScoselExpr::StrEq(lhs, rhs),
                    OP_OR => ScoselExpr::Or(lhs, rhs),
                    _ => ScoselExpr::And(lhs, rhs),
                });
                at += 1;
            }
            _ if opcode >= CONTAINER_OPCODE_FLOOR => {
                return Err(malformed(
                    at,
                    "filter 段里读到容器层 opcode（100015 的长度偏长）",
                ));
            }
            _ => return Err(ScoselError::Unsupported { opcode, index: at }),
        }
    }
    match (stack.pop(), stack.is_empty()) {
        (Some(tree), true) => Ok(tree),
        _ => Err(malformed(end, "filter 段读完时栈里不是恰好一棵树")),
    }
}

/// 解码单个 `106`（`DBE_Attribute`）节点：
/// `106 <attr_type> <attr_hash> <start> <end> <int_qual> (1601 | 1602 <IdExpr>) (1701 | 1702 <IdExpr> | 1703 <noun> <idx>)`。
fn decode_attr(words: &[i32], at: usize, end: usize) -> Result<(ScoselExpr, usize), ScoselError> {
    let header = slice(words, at, at + 1, 5, end)?;
    let attr_type = header[0];
    if matches!(attr_type, OP_ATTR_PREFIX_2100 | OP_ATTR_PREFIX_2200) {
        return Err(ScoselError::Unsupported {
            opcode: attr_type,
            index: at + 1,
        });
    }
    if attr_type < 0 {
        return Err(malformed(at + 1, "106 的 attr_type 不能为负"));
    }
    let hash = header[1] as u32;
    let start_subscript = header[2];
    let end_subscript = header[3];
    let int_qualifier = header[4];
    let mut cursor = at + 6;

    // OF 段：1601（无 OF）| 1602 <len> <words[len-1]>（有 OF）
    let of_tag = slice(words, at, cursor, 1, end)?[0];
    let of = match of_tag {
        OP_ATTR_NO_OF => {
            cursor += 1;
            None
        }
        OP_ATTR_OF => {
            let (id_expr, next) = decode_id_expr(words, cursor, end)?;
            cursor = next;
            Some(id_expr)
        }
        _ if of_tag >= CONTAINER_OPCODE_FLOOR => {
            return Err(malformed(
                cursor,
                "filter 段里读到容器层 opcode（100015 的长度偏长）",
            ));
        }
        _ => {
            return Err(ScoselError::Unsupported {
                opcode: of_tag,
                index: cursor,
            });
        }
    };

    // WRT / \NOUN 段：1701 | 1702 <len> <words[len-1]> | 1703 <noun_hash> <idx>
    let wrt_tag = slice(words, at, cursor, 1, end)?[0];
    let wrt = match wrt_tag {
        OP_ATTR_NO_WRT => {
            cursor += 1;
            AttributeWrt::None
        }
        OP_ATTR_WRT => {
            let (id_expr, next) = decode_id_expr(words, cursor, end)?;
            cursor = next;
            AttributeWrt::Wrt(id_expr)
        }
        OP_ATTR_WRT_NOUN => {
            let body = slice(words, cursor, cursor + 1, 2, end)?;
            cursor += 3;
            AttributeWrt::Noun {
                noun: body[0] as u32,
                index: body[1],
            }
        }
        _ if wrt_tag >= CONTAINER_OPCODE_FLOOR => {
            return Err(malformed(
                cursor,
                "filter 段里读到容器层 opcode（100015 的长度偏长）",
            ));
        }
        _ => {
            return Err(ScoselError::Unsupported {
                opcode: wrt_tag,
                index: cursor,
            });
        }
    };

    Ok((
        ScoselExpr::Attr {
            attr_type,
            hash,
            start_subscript,
            end_subscript,
            int_qualifier,
            of,
            wrt,
        },
        cursor,
    ))
}

/// 解码 `1602` / `1702` 后的 `DBE_IdExpression`：`<tag> <len> <words[len-1]>`。
/// `len` 含自身（至少为 1），不含外层 tag 也不含随后的 `1701`。
fn decode_id_expr(words: &[i32], at: usize, end: usize) -> Result<(IdExpr, usize), ScoselError> {
    let len = count_operand(words, at, end)?;
    if len == 0 {
        return Err(malformed(
            at + 1,
            "DBE_IdExpression 的长度至少为 1（含自身）",
        ));
    }
    let body = slice(words, at, at + 2, len - 1, end)?;
    Ok((
        IdExpr {
            words: body.to_vec(),
        },
        at + 1 + len,
    ))
}

/// `words[at + 1]` 当计数读，负数不是合法计数。
fn count_operand(words: &[i32], at: usize, end: usize) -> Result<usize, ScoselError> {
    let count = slice(words, at, at + 1, 1, end)?[0];
    usize::try_from(count).map_err(|_| malformed(at + 1, "计数字为负"))
}

/// `words[from..from + count]`；`end`（数组长度或所在段尾）之前读不完，就报 `at` 处的 opcode 截断。
fn slice(
    words: &[i32],
    at: usize,
    from: usize,
    count: usize,
    end: usize,
) -> Result<&[i32], ScoselError> {
    let needs = from.saturating_add(count);
    if needs > end {
        return Err(ScoselError::Truncated {
            index: at,
            needs,
            end,
        });
    }
    Ok(&words[from..needs])
}

fn malformed(index: usize, reason: &'static str) -> ScoselError {
    ScoselError::Malformed { index, reason }
}

/// 把 [`Scosel`] 写回 `SCOSEL` int 数组（含首字 `word_count`），是 [`decode`] 的逆：
/// `decode(&encode(&x)) == Ok(x)`，且对 `scosel-real-samples.json` 全部 27 条真实样本满足
/// `encode(decode(样本)) == 样本`。
///
/// `Text` 按 Unicode 标量码点逐字写出（与 E3D `118` UTF-32 码点载荷一致）。
pub fn encode(scosel: &Scosel) -> Vec<i32> {
    let mut segment = Vec::new();
    for class in &scosel.classes {
        segment.push(*class);
    }
    for rule in &scosel.rules {
        segment.push(OP_RULE_GROUP);
        segment.push(rule.class_noun as i32);
    }
    let mut words = vec![0, OP_ATTRIBUTE_ID, ATTRIBUTE_ID_VALUE, OP_CLASS];
    words.push(count_word(1 + segment.len()));
    words.extend_from_slice(&segment);
    for rule in &scosel.rules {
        words.push(OP_FILTER);
        // `100015` 的 `len` 含自身：`len = 1(len 自己) + 1(前导 1) + 表达式字数`。
        let len_at = words.len();
        words.extend_from_slice(&[0, FILTER_LEAD]);
        let start = words.len();
        encode_expr(&rule.filter, &mut words);
        words[len_at] = count_word(2 + (words.len() - start));
    }
    words[0] = count_word(words.len());
    words
}

fn encode_expr(expr: &ScoselExpr, words: &mut Vec<i32>) {
    match expr {
        ScoselExpr::Attr {
            attr_type,
            hash,
            start_subscript,
            end_subscript,
            int_qualifier,
            of,
            wrt,
        } => {
            words.extend_from_slice(&[
                OP_ATTR_REF,
                *attr_type,
                *hash as i32,
                *start_subscript,
                *end_subscript,
                *int_qualifier,
            ]);
            match of {
                None => words.push(OP_ATTR_NO_OF),
                Some(id_expr) => encode_id_expr(OP_ATTR_OF, id_expr, words),
            }
            match wrt {
                AttributeWrt::None => words.push(OP_ATTR_NO_WRT),
                AttributeWrt::Wrt(id_expr) => encode_id_expr(OP_ATTR_WRT, id_expr, words),
                AttributeWrt::Noun { noun, index } => {
                    words.extend_from_slice(&[OP_ATTR_WRT_NOUN, *noun as i32, *index]);
                }
            }
        }
        ScoselExpr::Text(text) => {
            words.extend_from_slice(&[OP_TEXT, count_word(text.chars().count())]);
            words.extend(text.chars().map(|c| c as i32));
        }
        ScoselExpr::After(lhs, rhs) => encode_operator(OP_AFTER, lhs, rhs, words),
        ScoselExpr::Before(lhs, rhs) => encode_operator(OP_BEFORE, lhs, rhs, words),
        ScoselExpr::StrEq(lhs, rhs) => encode_operator(OP_STR_EQ, lhs, rhs, words),
        ScoselExpr::Or(lhs, rhs) => encode_operator(OP_OR, lhs, rhs, words),
        ScoselExpr::And(lhs, rhs) => encode_operator(OP_AND, lhs, rhs, words),
    }
}

fn encode_id_expr(tag: i32, id_expr: &IdExpr, words: &mut Vec<i32>) {
    words.extend_from_slice(&[tag, count_word(1 + id_expr.words.len())]);
    words.extend_from_slice(&id_expr.words);
}

/// 后缀写法：左、右两棵子树在前，算子在后——[`decode`] 先弹出的是右操作数。
fn encode_operator(opcode: i32, lhs: &ScoselExpr, rhs: &ScoselExpr, words: &mut Vec<i32>) {
    encode_expr(lhs, words);
    encode_expr(rhs, words);
    words.push(opcode);
}

/// 计数字与首字都是 i32，超过 `i32::MAX` 的长度写不进 `SCOSEL`。
fn count_word(n: usize) -> i32 {
    i32::try_from(n).expect("SCOSEL 的计数超出 i32")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用的占位值，不是 E3D 的真实 hash / class id。
    const RULE_NOUN: u32 = 640_001;
    const NAME: u32 = 640_002;

    /// 合成一段 SCOSEL：补上首字 `word_count` 与 `100016,1` 头。
    fn scosel(body: &[i32]) -> Vec<i32> {
        let mut words = vec![0, OP_ATTRIBUTE_ID, 1];
        words.extend_from_slice(body);
        words[0] = word(words.len());
        words
    }

    fn word(n: usize) -> i32 {
        i32::try_from(n).unwrap()
    }

    fn class(ids: &[i32]) -> Vec<i32> {
        // `N` 是段字数，含自身：`1(N 自己) + ids.len()`。
        [&[OP_CLASS, word(1 + ids.len())][..], ids].concat()
    }

    /// 规则组：`100007,<noun>` + `100015,<len>,1,<expr>`。
    /// `len` 含自身：`1(len 自己) + 1(前导 1) + expr.len()`。
    fn rule(expr: &[i32]) -> Vec<i32> {
        [
            &[
                OP_RULE_GROUP,
                RULE_NOUN as i32,
                OP_FILTER,
                word(2 + expr.len()),
                1,
            ][..],
            expr,
        ]
        .concat()
    }

    fn name() -> Vec<i32> {
        vec![
            OP_ATTR_REF,
            ATTR_TYPE_TEXT,
            NAME as i32,
            1,
            120,
            0,
            OP_ATTR_NO_OF,
            OP_ATTR_NO_WRT,
        ]
    }

    fn text(s: &str) -> Vec<i32> {
        [
            vec![OP_TEXT, word(s.chars().count())],
            s.chars().map(|c| c as i32).collect(),
        ]
        .concat()
    }

    /// `NAME before '<prefix>'`。
    fn before_name(prefix: &str) -> Vec<i32> {
        [name(), text(prefix), vec![OP_BEFORE]].concat()
    }

    fn name_node() -> Box<ScoselExpr> {
        Box::new(ScoselExpr::Attr {
            attr_type: ATTR_TYPE_TEXT,
            hash: NAME,
            start_subscript: 1,
            end_subscript: 120,
            int_qualifier: 0,
            of: None,
            wrt: AttributeWrt::None,
        })
    }

    fn text_node(s: &str) -> Box<ScoselExpr> {
        Box::new(ScoselExpr::Text(s.to_owned()))
    }

    fn before_node(prefix: &str) -> ScoselExpr {
        ScoselExpr::Before(name_node(), text_node(prefix))
    }

    fn at(words: &[i32], opcode: i32) -> usize {
        words.iter().position(|&w| w == opcode).unwrap()
    }

    #[test]
    fn a_name_prefix_group_decodes_to_before() {
        let words = scosel(&[class(&[]), rule(&before_name("/AREA01_PIPE"))].concat());
        assert_eq!(
            decode(&words),
            Ok(Scosel {
                classes: vec![],
                rules: vec![ScoselRule {
                    class_noun: RULE_NOUN,
                    filter: before_node("/AREA01_PIPE")
                }],
            })
        );
    }

    #[test]
    fn two_prefix_rules_merge_with_301_as_or() {
        let expr = [
            before_name("/AREA01_PIPE"),
            before_name("/AREA02_PIPE"),
            vec![OP_OR],
        ]
        .concat();
        let words = scosel(&[class(&[]), rule(&expr)].concat());
        assert_eq!(
            decode(&words).unwrap().rules[0].filter,
            ScoselExpr::Or(
                Box::new(before_node("/AREA01_PIPE")),
                Box::new(before_node("/AREA02_PIPE"))
            )
        );
    }

    #[test]
    fn conditions_on_one_attribute_combine_with_302_as_and() {
        let equals = [name(), text("/AREA01_PIPE-100"), vec![OP_STR_EQ]].concat();
        let expr = [before_name("/AREA01"), equals, vec![OP_AND]].concat();
        let words = scosel(&[class(&[]), rule(&expr)].concat());
        assert_eq!(
            decode(&words).unwrap().rules[0].filter,
            ScoselExpr::And(
                Box::new(before_node("/AREA01")),
                Box::new(ScoselExpr::StrEq(
                    name_node(),
                    text_node("/AREA01_PIPE-100")
                )),
            )
        );
    }

    #[test]
    fn the_class_segment_lists_its_class_ids_and_boundaries_carry_no_operands() {
        let words = scosel(
            &[
                class(&[11, 12]),
                vec![100_011],
                rule(&before_name("/A")),
                vec![100_012],
            ]
            .concat(),
        );
        let decoded = decode(&words).unwrap();
        assert_eq!(decoded.classes, vec![11, 12]);
        assert_eq!(
            decoded.rules,
            vec![ScoselRule {
                class_noun: RULE_NOUN,
                filter: before_node("/A")
            }]
        );
    }

    #[test]
    fn unknown_opcodes_are_errors_carrying_value_and_index() {
        let id_of = [
            vec![1602, 4, 2, NAME as i32, 6, 1701],
            text("/A"),
            vec![OP_STR_EQ],
        ]
        .concat();
        let words = scosel(&[class(&[]), rule(&id_of)].concat());
        assert_eq!(
            decode(&words),
            Err(ScoselError::Unsupported {
                opcode: 1602,
                index: at(&words, 1602)
            })
        );

        let words = scosel(&[class(&[]), vec![100_046, 0]].concat());
        let error = decode(&words).unwrap_err();
        assert_eq!(
            error,
            ScoselError::Unsupported {
                opcode: 100_046,
                index: 5
            }
        );
        assert_eq!(
            error.to_string(),
            "SCOSEL unsupported opcode 100046（下标 5）"
        );
    }

    #[test]
    fn attr_prefix_2100_and_2200_are_explicitly_unsupported() {
        for prefix in [OP_ATTR_PREFIX_2100, OP_ATTR_PREFIX_2200] {
            let expr = [
                vec![
                    OP_ATTR_REF,
                    prefix,
                    NAME as i32,
                    1,
                    120,
                    0,
                    OP_ATTR_NO_OF,
                    OP_ATTR_NO_WRT,
                ],
                text("/A"),
                vec![OP_STR_EQ],
            ]
            .concat();
            let words = scosel(&[class(&[]), rule(&expr)].concat());
            assert_eq!(
                decode(&words),
                Err(ScoselError::Unsupported {
                    opcode: prefix,
                    index: at(&words, prefix)
                })
            );
        }
    }

    #[test]
    fn orphan_rule_group_in_class_segment_is_not_silently_dropped() {
        let words = scosel(&class(&[OP_RULE_GROUP, RULE_NOUN as i32]));
        assert_eq!(
            decode(&words),
            Err(ScoselError::Malformed {
                index: at(&words, OP_RULE_GROUP),
                reason: "100009 段里的 100007 缺少对应的 100015 filter 段",
            })
        );
    }

    #[test]
    fn inconsistent_lengths_and_stack_depth_are_errors() {
        let good = scosel(&[class(&[]), rule(&before_name("/A"))].concat());
        let mut words = good.clone();
        words[0] += 1;
        assert!(matches!(
            decode(&words),
            Err(ScoselError::Malformed { index: 0, .. })
        ));

        // 数组在表达式中间断掉（首字照实际长度改，让总字数自检过去）
        let mut words = good[..good.len() - 2].to_vec();
        words[0] = word(words.len());
        assert!(matches!(decode(&words), Err(ScoselError::Truncated { .. })));

        let lonely = [text("/A"), vec![OP_OR]].concat();
        let words = scosel(&[class(&[]), rule(&lonely)].concat());
        assert!(
            matches!(decode(&words), Err(ScoselError::Malformed { index, .. }) if index == at(&words, OP_OR))
        );

        let two_trees = [text("/A"), text("/B")].concat();
        let words = scosel(&[class(&[]), rule(&two_trees)].concat());
        assert!(
            matches!(decode(&words), Err(ScoselError::Malformed { index, .. }) if index == words.len())
        );
    }

    #[test]
    fn opcode_1306_after_round_trips_as_a_binary_string_cut() {
        let expr = [text("AREA01-PIPE"), text("-"), vec![OP_AFTER]].concat();
        let words = scosel(&[class(&[]), rule(&expr)].concat());
        let decoded = decode(&words).unwrap();
        assert_eq!(
            decoded.rules[0].filter,
            ScoselExpr::After(text_node("AREA01-PIPE"), text_node("-"))
        );
        // 输入把 `100007` 放在 `N=1` 的 class 段外面；编码会收进段内，`N` 含自身变成 3。
        // 往返钉的是编码结果再解再编，不是手写的松散布局。
        let encoded = encode(&decoded);
        assert_eq!(decode(&encoded).unwrap().rules, decoded.rules);
        assert_eq!(encode(&decode(&encoded).unwrap()), encoded);
    }

    #[test]
    fn opcode_1307_before_round_trips_as_a_binary_string_cut() {
        let expr = [text("AREA01-PIPE"), text("-"), vec![OP_BEFORE]].concat();
        let words = scosel(&[class(&[]), rule(&expr)].concat());
        let decoded = decode(&words).unwrap();
        assert_eq!(
            decoded.rules[0].filter,
            ScoselExpr::Before(text_node("AREA01-PIPE"), text_node("-"))
        );
        let encoded = encode(&decoded);
        assert_eq!(decode(&encoded).unwrap().rules, decoded.rules);
        assert_eq!(encode(&decode(&encoded).unwrap()), encoded);
    }

    #[test]
    fn an_explicit_member_group_is_recognised_but_left_undecoded() {
        let words = scosel(&[class(&[]), vec![OP_EXPLICIT_GROUP, 3, 7, 8, 9]].concat());
        let error = decode(&words).unwrap_err();
        assert_eq!(
            error,
            ScoselError::Undecoded {
                opcode: OP_EXPLICIT_GROUP,
                index: 5
            }
        );
        assert_eq!(
            error.to_string(),
            "SCOSEL opcode 100001 已识别但布局未查清（下标 5）"
        );

        // 落在 `100009` 段内时也不能当成 class id 吞掉，后面的字一个都不猜。
        let words = scosel(&class(&[OP_EXPLICIT_GROUP, 3, 7]));
        assert_eq!(
            decode(&words),
            Err(ScoselError::Undecoded {
                opcode: OP_EXPLICIT_GROUP,
                index: 5
            })
        );
    }

    #[test]
    fn a_class_count_of_zero_or_of_every_remaining_word_both_decode() {
        let words = scosel(&[class(&[]), rule(&before_name("/A"))].concat());
        let decoded = decode(&words).unwrap();
        assert!(decoded.classes.is_empty());
        assert_eq!(decoded.rules.len(), 1);

        let mut words = scosel(&class(&[21, 22, 23]));
        assert_eq!(
            decode(&words),
            Ok(Scosel {
                classes: vec![21, 22, 23],
                rules: vec![]
            })
        );
        words[4] += 1;
        assert_eq!(
            decode(&words),
            Err(ScoselError::Truncated {
                index: 3,
                needs: 9,
                end: 8
            })
        );
    }

    #[test]
    fn a_filter_length_that_disagrees_with_its_words_never_reads_past_the_segment() {
        let good = scosel(&[class(&[]), rule(&before_name("/A"))].concat());
        let filter_at = at(&good, OP_FILTER);

        // 长度比剩下的字多：段尾越过数组
        let mut words = good.clone();
        words[filter_at + 1] += 1;
        let end = words.len();
        assert_eq!(
            decode(&words),
            Err(ScoselError::Truncated {
                index: filter_at,
                needs: end + 1,
                end
            })
        );

        // 长度比表达式短：字面量读过段尾即停，不往段外接着读
        let mut words = good.clone();
        words[filter_at + 1] -= 2;
        let text_at = at(&words, OP_TEXT);
        assert_eq!(
            decode(&words),
            Err(ScoselError::Truncated {
                index: text_at,
                needs: text_at + 4,
                end: text_at + 3
            })
        );

        // 长度偏长、段后还有容器层的字：读到容器层 opcode 即报错
        let mut words = scosel(&[class(&[]), rule(&before_name("/A")), vec![100_012]].concat());
        let filter_at = at(&words, OP_FILTER);
        words[filter_at + 1] += 1;
        assert!(
            matches!(decode(&words), Err(ScoselError::Malformed { index, .. }) if index == words.len() - 1)
        );
    }

    fn rule_of(filter: ScoselExpr) -> ScoselRule {
        ScoselRule {
            class_noun: RULE_NOUN,
            filter,
        }
    }

    fn prefix_rule(prefix: &str) -> ScoselRule {
        rule_of(before_node(prefix))
    }

    fn rules_only(rules: Vec<ScoselRule>) -> Scosel {
        Scosel {
            classes: vec![],
            rules,
        }
    }

    /// decode 单测里出现过的形状，外加右嵌套、多种 OF/WRT 组合、非 4 attr_type、自定义下标与全空。
    fn shapes() -> Vec<(&'static str, Scosel)> {
        vec![
            (
                "纯 NAME 前缀",
                rules_only(vec![prefix_rule("/AREA01_PIPE")]),
            ),
            (
                "两个前缀用 301 合并",
                rules_only(vec![rule_of(ScoselExpr::Or(
                    Box::new(before_node("/AREA01_PIPE")),
                    Box::new(before_node("/AREA02_PIPE")),
                ))]),
            ),
            (
                "同一属性两个条件用 302",
                rules_only(vec![rule_of(ScoselExpr::And(
                    Box::new(before_node("/AREA01")),
                    Box::new(ScoselExpr::StrEq(
                        name_node(),
                        text_node("/AREA01_PIPE-100"),
                    )),
                ))]),
            ),
            (
                "右嵌套：前缀 OR（前缀 AND 相等）",
                rules_only(vec![rule_of(ScoselExpr::Or(
                    Box::new(before_node("/A")),
                    Box::new(ScoselExpr::And(
                        Box::new(before_node("/B")),
                        Box::new(ScoselExpr::StrEq(name_node(), text_node("/B-1"))),
                    )),
                ))]),
            ),
            (
                "OF + WRT IdExpr",
                rules_only(vec![rule_of(ScoselExpr::StrEq(
                    Box::new(ScoselExpr::Attr {
                        attr_type: 1,
                        hash: NAME,
                        start_subscript: 1,
                        end_subscript: 50,
                        int_qualifier: 2,
                        of: Some(IdExpr {
                            words: vec![2, RULE_NOUN as i32, 6],
                        }),
                        wrt: AttributeWrt::Wrt(IdExpr {
                            words: vec![2, 640_493, 6],
                        }),
                    }),
                    text_node("VAL"),
                ))]),
            ),
            (
                "1601 无 OF + 1703 \\NOUN[idx]",
                rules_only(vec![rule_of(ScoselExpr::StrEq(
                    Box::new(ScoselExpr::Attr {
                        attr_type: ATTR_TYPE_TEXT,
                        hash: NAME,
                        start_subscript: -1,
                        end_subscript: 80,
                        int_qualifier: 0,
                        of: None,
                        wrt: AttributeWrt::Noun {
                            noun: 640_493,
                            index: 3,
                        },
                    }),
                    text_node("X"),
                ))]),
            ),
            (
                "class 段",
                Scosel {
                    classes: vec![11, 12],
                    rules: vec![prefix_rule("/A")],
                },
            ),
            (
                "空 rules",
                Scosel {
                    classes: vec![11],
                    rules: vec![],
                },
            ),
            (
                "空 classes、两个规则组",
                rules_only(vec![prefix_rule("/A"), prefix_rule("/B")]),
            ),
            ("全空", Scosel::default()),
        ]
    }

    #[test]
    fn encode_writes_the_layout_that_decode_reads() {
        let x = Scosel {
            classes: vec![11, 12],
            rules: vec![prefix_rule("/AREA01_PIPE")],
        };
        let segment = [11, 12, OP_RULE_GROUP, RULE_NOUN as i32];
        let expr = before_name("/AREA01_PIPE");
        let expected = scosel(
            &[
                [&[OP_CLASS, word(1 + segment.len())][..], &segment[..]].concat(),
                [&[OP_FILTER, word(2 + expr.len()), 1][..], &expr[..]].concat(),
            ]
            .concat(),
        );
        assert_eq!(encode(&x), expected);
        assert_eq!(decode(&expected), Ok(x));
    }

    #[test]
    fn every_decoded_shape_survives_an_encode_round_trip() {
        for (shape, x) in shapes() {
            assert_eq!(decode(&encode(&x)), Ok(x), "{shape}");
        }
    }

    #[test]
    fn the_first_encoded_word_counts_the_whole_array() {
        for (shape, x) in shapes() {
            let words = encode(&x);
            assert_eq!(words[0], word(words.len()), "{shape}");
        }
    }

    #[test]
    fn an_empty_scosel_encodes_to_a_header_and_an_empty_class_segment() {
        let words = encode(&Scosel::default());
        assert_eq!(words, scosel(&class(&[])));
        assert_eq!(decode(&words), Ok(Scosel::default()));
    }

    #[test]
    fn unicode_literals_round_trip_and_invalid_code_points_are_refused() {
        let unicode = rules_only(vec![prefix_rule("/管线-α")]);
        let words = encode(&unicode);
        assert_eq!(decode(&words), Ok(unicode));

        for bad_cp in [-1_i32, 0xD800, 0x11_0000] {
            let mut bad_words = encode(&rules_only(vec![prefix_rule("/A")]));
            let at_char = bad_words.iter().position(|&w| w == 'A' as i32).unwrap();
            bad_words[at_char] = bad_cp;
            assert!(
                matches!(decode(&bad_words), Err(ScoselError::Malformed { index, .. }) if index == at_char),
                "非法码点 {bad_cp:#x} 应在下标 {at_char} 报 Malformed"
            );
        }
    }

    /// 真库取出的 27 条 `SCOSEL` 原字（aps250204 的 27 个 GPSET），最高证据。
    ///
    /// 验收线是逐字相等：`encode(decode(样本)) == 样本`。近似相等不算——`SCOSEL` 是栈机，
    /// 长度口径差一个字，E3D 读到的就是另一段字节。
    fn real_samples() -> Vec<(String, Vec<i32>)> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/group-contract/scosel-real-samples.json"
        );
        let text = std::fs::read_to_string(path).expect("read scosel-real-samples.json");
        let value: serde_json::Value = serde_json::from_str(&text).expect("parse json");
        let samples = value["samples"].as_array().expect("samples array");
        samples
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

    #[test]
    fn every_real_sample_decodes() {
        let samples = real_samples();
        assert_eq!(samples.len(), 27, "样本数");
        for (name, words) in &samples {
            if let Err(error) = decode(words) {
                panic!("{name} 解不开：{error}");
            }
        }
    }

    #[test]
    fn every_real_sample_round_trips_word_for_word() {
        let samples = real_samples();
        assert_eq!(samples.len(), 27, "样本数");
        let mut failures = Vec::new();
        for (name, words) in &samples {
            match decode(words) {
                Ok(parsed) => {
                    let re = encode(&parsed);
                    if &re != words {
                        let at = re
                            .iter()
                            .zip(words.iter())
                            .position(|(a, b)| a != b)
                            .unwrap_or(re.len().min(words.len()));
                        failures.push(format!(
                            "{name}: 往返不等，首个差异在下标 {at}（写出 {} 字，样本 {} 字）",
                            re.len(),
                            words.len()
                        ));
                    }
                }
                Err(error) => failures.push(format!("{name}: 解不开：{error}")),
            }
        }
        assert!(
            failures.is_empty(),
            "{} / 27 条未逐字往返：\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}
