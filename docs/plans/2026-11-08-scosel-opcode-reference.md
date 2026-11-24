# SCOSEL 序列化栈机 —— opcode 参考（真实字节 + IDA 权威取证）

GPSET 的规则成员存在 `SCOSEL` 隐式属性里，是一段 int 数组（type-20 二进制 hunk）。本文供 G3 / M4 实现与后续扩展 `scosel.rs` / `scosel_eval.rs` 使用。

**证据优先级**：真实字节与 IDA 反编译互相印证；2026-11-23 已完成 `core.dll.i64`（imagebase `0x5170000`）与 `Core3D.dll` 的权威反编译核验，推翻此前 §3.1「复合条件结构」、§1「`100007` 为属性 hash」与 §3「`120` 为独立 opcode 修饰符」等旧推断。

- **实测**：`AvevaPlantSample` 的 `aps250204` 里全部 27 个带 `SCOSEL` 的 GPSET，
  基准 `tests/fixtures/group-contract/scosel-real-samples.json`，
  取数探针 `src/bin/scosel_sample_probe.rs`（只读）。
- **确证**：`core.dll.i64`（imagebase `0x5170000`）与 `Core3D.dll` 反编译地址（`idalib-14972`，`D:\ida_scratch\plant3\core.dll.i64`）。

## 0. 真实字节长什么样

27 个样本全部同形，只有文本与规则数不同。最短的一条（`/AREA01_PIPE`）：

```
35, 100016, 1, 100009, 3, 100007, 640493, 100015, 27, 1,
106, 4, 604480, 1, 120, 0, 1602, 4, 2, 640493, 6, 1701,
118, 10, 65, 82, 69, 65, 48, 49, 80, 73, 80, 69,
402
```

`65,82,69,65,48,49,80,73,80,69` 是 `AREA01PIPE` 的 UTF-32 / Unicode 码点数组（ASCII 子集码点值相同）。

两条规则合并的一条（60 字，`/AREA01_GRID`）：

```
60, 100016, 1, 100009, 3, 100007, 67635315, 100015, 52, 1,
106, 4, 604480, 1, 120, 0, 1602, 4, 2, 67635315, 6, 1701,
118, 10, <AREA01GRID 的 10 个码点>, 402,
106, 4, 604480, 1, 120, 0, 1602, 4, 2, 67635315, 6, 1701,
118, 9,  <PLANTGRID 的 9 个码点>,  402,
301
```

**按 IDA 反编译拆解，27 条真实样本只用到以下指令**：

- **容器层**：`100016`（版本头）、`100009`（class 段）、`100007`（`ALL <NOUN>`）、`100015`（`WITH` 过滤表达式段）；
- **表达式层（纯后缀栈机）**：`106`（`DBE_Attribute`，整体消费 12 字，内部自带 `1602` 与 `1701` 子标记，**其中 `120` 是 `DESC` 的 `end_subscript` 长度，不是独立 opcode `120`**）、`118`（UTF-32 文本字面量）、`402`（区分大小写全串相等）、`301`（OR）。

**`1306` / `1307` / `1317` 一个都没有**。这 27 组是**等值分组**（`402` 全串相等），
不是前缀分组——先前「27 组是前缀规则、要用 `1307`」的说法已被真实字节与反编译共同推翻。

## 1. 整体形状

```
[word_count] 100016,1  (100009,<N> <class-body>)*  [100015,<len>,1 <postfix-expr>*]
```

- `[word_count]` = 数组总字数，含自身。27 条全部成立。
- `100016, 1` 是版本头部，值恒为 `1`。
- `100009, <N>` 是 class 段（可出现 0 / 1 / 多段；多段时外层以 `100011` / `100012` 括起）。
- `100007, <noun_hash>` 是 **NOUN（类）hash（`ALL <NOUN>`）**，**不是**属性 hash（27 条里为 `640493` = `ZONE`、`67635315` = `REFGRD`）。
- `100015, <len>, 1 <postfix-expr>*` 是 `WITH (...)` 过滤表达式段（0 或 1 段），与 `100009` **不强绑定 1:1 配对**。
- 多条条件在同一个 `100015` 表达式里以 `301`（OR）/ `302`（AND）合并（如 GRID 组的两条 `402` + `301`）。

## 2. 三个长度口径（实测 + IDA 确证，三个都容易错）

| 段 | 计数字 | 口径 | 验算 |
|---|---|---|---|
| `[word_count]` | 首字 | 数组总字数，**含自身** | 35 字数组首字 35 |
| `100009, <N>` | `N` | 段总字数，**含 `N` 自身，不含 `100009` opcode** | `N=3` → 段是 `3, 100007, 640493`，下一个字正好是 `100015` |
| `100015, <len>` | `len` | 段总字数，**含 `len` 自身，不含 `100015` opcode**；含那个 `1`、含表达式、含 `402`/`301` | `len=27` → 从 `27` 到 `402` 正好 27 字，段末即数组末 |

**`100009` 的 `N` 含自身，这一点必须钉死。** 把 `N` 当「不含自身」会让 `100015` 被当 class id
吃掉，解码在 `100015` 的 `len`（27）处报 `unsupported opcode 27`。

## 3. 表达式层（权威反编译确证：纯后缀栈机）

分派入口：`DBE_Builder::getExpressionTree` @ `0x59C8F70`，按 `opcode / 100` 分族。

### 3.1 推翻旧推断：表达式层是标准纯后缀栈机，`106` 整段消费 12 字

旧版文档曾误把 `106, 4, 604480, 1, 120, 0, 1602, 4, 2, 640493, 6, 1701` 拆成 `106`（4 字）+ `120`（2 字）+ `1602`（5 字）+ `1701`（1 字），由此推导出「纯后缀栈会多剩一个元素，必然是复合条件结构」的错误结论。

**IDA 权威反编译（`DBE_Attribute::constructFromIntArray` @ `0x59D7B30`，对照编码器 `DBE_Attribute::asIntArray` @ `0x59D7350`）证实**：整段 **12 字**由 `DBE_Attribute::constructFromIntArray` **一次消费**，向表达式栈压入 **恰好 1 个 `DBE_Attribute` 节点**！

逐字解剖 `106, 4, 604480, 1, 120, 0, 1602, 4, 2, 640493, 6, 1701`：

| 偏移 | 值 | 权威字段（`DBE_Attribute::constructFromIntArray` @ `0x59D7B30`） | 纠偏说明 |
|---|---|---|---|
| 0 | `106` | `DBE_Attribute` opcode | 入口在 `getTreeValues` case `106` |
| 1 | `4` | `DB_Attribute::type(attr)`（`4` = Text） | **不是字数！** 旧文档误当成「含 `106` 自身的 count=4」 |
| 2 | `604480` | 属性 hash = **`DESC`** | **不是 `NAME`！** `db1_hash("DESC") = 604480` |
| 3 | `1` | `start_subscript` | 文本下标起点（1-based） |
| 4 | `120` | `end_subscript`（`DESC` 长度 120） | **不是独立 opcode `120`！**（`120` 仅在独立出现于 `getExpressionTree` 顶层时才是 `addDotNameMember`） |
| 5 | `0` | `int_qualifier` | 属性整型限定参数（0 = 无） |
| 6 | `1602` | `OF` 子句标记 | `1601` = 无 `OF`；`1602` = 有 `OF`，紧跟一个 `DBE_IdExpression` |
| 7..10 | `4, 2, 640493, 6` | `DBE_IdExpression`（`0x59CF930`） | 首字 `len=4` **不含 `1602`、不含 `1701`、但含 `len` 自身与末字类型码 `6`**；`vec[1]=2` 表示 **`OF` 导航模式**（`1` 表示 `GOTO` 严格模式）；`640493` = `ZONE` noun hash；`6` = `DBE_IdNoun`（`4`=IdName，`3`=IdRef） |
| 11 | `1701` | `WRT` / `\NOUN` 独立尾部标记 | `1701` = 无 `WRT` / 无 `\NOUN`；`1702 <IdExpr>` = `WRT <IdExpr>`；`1703 <noun_hash> <int>` = `\NOUN` |

**纯后缀栈演算完全自洽**：

1. `106, 4, 604480, 1, 120, 0, 1602, 4, 2, 640493, 6, 1701` → 压栈 **1 个** `DBE_Attribute`（`ATTRIB DESC OF ZONE`），栈深 = 1；
2. `118, 10, <AREA01PIPE>` → 压栈 **1 个** 字符串字面量，栈深 = 2；
3. `402` → 弹 2 压 1（`EQ` 布尔结果），栈深 = 1；
4. GRID 组第二条条件同上（栈深 1 → 2 → 3 → 2），末尾 `301`（OR）弹 2 压 1，段末栈深 = **1**。

不存在什么「复合条件结构」，表达式层从头到尾就是标准纯后缀栈机。

### 3.2 表达式层 opcode 汇总（确证）

| opcode | 语义 | 权威编码形状 |
|---|---|---|
| `106` | `DBE_Attribute`（`0x59D7B30` / `0x59D7350`） | `106, <attr_type>, <attr_hash>, <start_sub>, <end_sub>, <int_qual>, (1601 \| 1602 <IdExpr>), (1701 \| 1702 <IdExpr> \| 1703 <noun_hash> <int>)`；压 1 个值 |
| `120` | 点号成员名（`addDotNameMember` @ `0x59E1570`） | 顶层独立 opcode 时为 `120, <n>`（修饰前一个引用）；**27 条真样本里未出现独立 `120`**，样本里的 `120` 是 `106` 内的 `end_subscript` |
| `122` | 点号属性名（`addDotNameAttribute` @ `0x59E14E0`） | 顶层独立 opcode 时同 `120` |
| `118` | 文本字面量 | `118, <len>, <UTF-32 codepoint>×len`；`len` **只是码点数**，不含 `118` 与 `len` 自身；载荷经 `CHFRAN` 转 UTF-8 |
| `402` | 字符串全串相等 | 1 字，二元，弹 2 压 1 |
| `301` | OR（并集） | 1 字，二元，弹 2 压 1 |
| `302` | AND（交集） | 1 字，二元，弹 2 压 1 |

`DBE_IdExpression`（`0x59CF930`）自身格式：`[<len>, <mode>, <payload...>, <type_code>]`，其中 `len` 含 `len` 自身与末字 `type_code`（不含外层 `1602` / `1702` 标记与后续 `1701`）：
- `mode`（`vec[1]`）：`2` = `OF` 导航模式，`1` = `GOTO` 严格模式；
- `type_code`（末字）：`6` = `DBE_IdNoun`，`4` = `IdName`，`3` = `IdRef`。

### 3.3 `402` 与 `118` 的权威语义（确证）

- **`402`（`LicFeatureCheckOut_StrEq` @ `0x5819BF0`）**：先比长度，不等直接 false，再逐 4 字节比。**区分大小写、不裁剪尾空格、全串相等**（不是 startswith，也不做 case folding）。真实样本的 `/AREA01_PIPE` 组选的是 **`DESC`** 恰好等于 `'AREA01PIPE'` 的 `ZONE`（`ALL ZONE WITH ( ATTRIB DESC OF ZONE EQ 'AREA01PIPE' )`）。
- **`118`（文本字面量）**：载荷是 **UTF-32 / Unicode 码点数组**，E3D 读回时经 `CHFRAN` 转 UTF-8（ASCII 文本只是其 `0..=127` 子集；未来出现中文等非 ASCII 字符时应按 UTF-32 码点解码，而不是只按 ASCII 拒绝）。

### 3.4 `1306` / `1307` 是字符串函数，不是比较（确证，v1 用不上）

`getTreeStringFunctions` @ `0x59CC790`：`1306`=`DBE_After`（取 b 之后）、`1307`=`DBE_Before`
（取 b 之前），都返回子串，**不能当布尔谓词**。`1308`/`1311`=`DBE_Match`（返回匹配位置+1，
double），`1317`–`1319`=`DBE_MatchWild`（通配 `*`=42、`?`=63，`matchWild` @ `0x59B7E70`
是标准回溯通配匹配）。

真实样本里它们一个都没出现，v1 不需要实现，遇到报 `unsupported`。

## 4. 容器层权威语义（IDA 确证）

解码入口：`DB_Collection::decodeStack` @ `0x59BAA30`、`decodeClass` @ `0x59BA470`；
编码对称入口：`encodeClass` @ `0x59BB000`；
文本反渲染参考：`CLARTX` @ `0x5384750`、`ATTRTX` @ `0x538114C`。

| opcode | 权威语义 | 备注 |
|---|---|---|
| `100016` | 版本头 | `100016, 1` |
| `100009` | class 段 | `100009, <N> <class-body>`，`N` 含自身；可出现 **0 / 1 / 多段**，与 `100015` **不强绑定 1:1 配对** |
| `100007` | `ALL <NOUN>` | 后接 **NOUN（类）hash**（如 `640493`=`ZONE`、`67635315`=`REFGRD`），**不是属性 hash** |
| `100015` | `WITH` 过滤表达式段 | `100015, <len>, 1 <postfix-expr>*`，`len` 含自身；0 或 1 段 |
| `100036` | `JUST` | 禁止 UDET 派生扩展（只匹配精确 noun，不展开用户派生类型） |
| `100008` | `MEMBERS` | 展开成员集合修饰符 |
| `100017` | `ITEMS` | 展开项集合修饰符 |
| `100001` | `100009` 内的 `<id-expr> [MEMBERS\|ITEMS]` | 走 Fortran `sub_5382608`；后接与 `100015` 同格式的 len-prefixed 表达式，不是 refno 列表、没有 index；求值走 `preProcessInclusions` @ `0x59BEE10`，不走 `evaluateDB` |
| `100013` | 无类型限制 `ALL` | 不限定 noun 的全量采集 |
| `100011` / `100012` | `(` / `)` | 多个 `100009` 段组合时的括号边界 |
| `100018..100034` | 旧数据源限定 | `FROM` / `CLAIMLIST` / `HIERARCHY` / `DB` 等旧版数据源范围限定 |
| `100046` | 类型组 | |
| `100003` | scope | |
| `100010` | volume | |
| `100040` / `100043` | 字符串源 | |
| `100050` | 引用属性 | |

**`100001` 没有 refno、没有 index**——它是 `100009` 内的 `<id-expr> [MEMBERS|ITEMS]`（走 Fortran `sub_5382608`）。先前「`100001` 后面是 GPITEM refno 链」的猜测是错的。

## 5. 求值域

- `evaluateMDB` @ `0x59BC330` → `DB_MDB::instance()` + `findELementsTypeActual`：
  求值域是当前 MDB 的**全量元素**，先由 class 列表（`100009` 段）缩窄。
- 单库 `evaluateDB` @ `0x59BBF00`。
- 不是「同一个库内的元素」。规则求值出的成员可以散落在 MDB 任意库，和 `GPREF` 跨库是同一类
  问题，走 store 的按 refno 路由，不要假设同库。

## 6. 核验进展与未实现边界（未知仍按「报错不猜」处理）

原 §6 列出的主要未知项现已全部由 IDA 确证：

| 原未知项 | 现已确证的结论 |
|---|---|
| §3.1 表达式层结构 | 已确证为**纯后缀栈机**；`106` 整体消费 12 字压入 1 个 `DBE_Attribute`（`0x59D7B30`） |
| `106` 第二字与 `120, 0` | `4` = `DB_Attribute::type`（4=Text）；`1` / `120` = `start_subscript` / `end_subscript`；`0` = `int_qualifier` |
| `1602` 与 `vec[1]=2` | `1602` = 有 `OF`（`1601` = 无 `OF`）；`DBE_IdExpression` `len=4` 不含 `1602`/`1701` 但含自身与末字 `6`；`vec[1]=2` 为 `OF` 导航模式（`1` 为 `GOTO`） |
| `1701` 语义 | `1701` = 无 `WRT`/无 `\NOUN`；`1702` = `WRT`；`1703` = `\NOUN` |
| `100007` 语义 | **NOUN（类）hash**（`ALL <NOUN>`），非属性 hash |
| `100008` / `100017` / `100036` | `MEMBERS` / `ITEMS` / `JUST`（禁 UDET 扩展） |
| `100011` / `100012` / `100013` / `100018..100034` | 多 `100009` 时的 `(` / `)`、无类型限制 `ALL`、`FROM`/`CLAIMLIST`/`HIERARCHY`/`DB` 等旧数据源限定 |
| `402` 大小写与尾空格 | 区分大小写、不裁剪尾空格、全串相等（`0x5819BF0`） |
| `118` 文本编码 | UTF-32 / Unicode 码点数组（经 `CHFRAN` 转 UTF-8） |

**当前实现未覆盖的合法特性**（v1 遇到一律报 `unsupported`，不静默跳过）：
- `106` 的 `1601`（无 `OF`）、`1702`（`WRT`）、`1703`（`\NOUN`）、非 `Text` 类型或非整串下标截取；
- `118` 里的非 ASCII UTF-32 码点（若 v1 解码器仅按 ASCII 检查）；
- 容器层 `100001` / `100008` / `100011`–`100013` / `100017` / `100018`–`100036` / `100040`–`100050`；
- 表达式层 `120` / `122` 顶层点号名、`1306`–`1319` 字符串函数与通配匹配。

## 7. G3 实现约束

1. **开关 `group_scosel` 默认关**。关着时不读 `SCOSEL`、不建 `MdbScoselScope`，GPSET 只看 GPITEM 链，响应与 M2 既有快照逐字一致。
2. **未知 opcode 报错，不静默**。错误信息带 opcode 数值与数组下标，拿真库样本能直接定位。
   绝不「跳过不认识的字」继续读——栈机会整体错位。
3. **验收线是真实字节，不是自造样本**。`decode` 必须能解开
   `tests/fixtures/group-contract/scosel-real-samples.json` 的全部 27 条，且
   `encode(decode(样本)) == 样本` 逐字相等。自造样本往返只证明自洽，不证明对。
4. **v1 子集**：容器层 `100016` / `100009` / `100007` / `100015`；表达式层 `106`（12 字 `OF <IdNoun>` + `1701` 形态）/ `118` / `402` / `301` / `302`。其余一律 `unsupported opcode`。
5. **长度口径按 §2 与 §3.1**：`word_count` 含自身、`100009` 的 `N` 含自身、`100015` 的 `len`
   含自身；`DBE_IdExpression` 的 `len` 含自身与末字 `type_code`、不含 `1602`/`1701`；`118` 的 `len` 只是码点数。
6. **树里规则成员为 `via: null, secondary: true, rule: true`**。`ResolvedMember` 加 `Rule { element }` 变体
   （`via()` 回 `None`），`ResolvedMember::element()` 照常给元素，解析视图把它和
   `Reference` 成员一起按存储原序去重。
7. **坏槽单独报**：「规则字节解不出」「有认不出的形状」「规则无命中」「空分组」进 `unresolved`，原因码另起一族
   （`scosel_eval_failed` / `scosel_unsupported` / `scosel_no_match` / `group_empty`），不混进
   `gpref_missing` / `db_not_in_mdb` / `target_missing`。
8. **契约快照**：`group_scosel` 关与开各一份基准（`tree-children-resolved-gpset-switch-off.json` / `tree-children-resolved-gpset-with-rules.json`），键名沿用 `tests/fixtures/group-contract/`
   既有口径；GPITEM 行上 `"rule": false` 在 M2 契约中已存在，开关关着时与 M2 快照逐字相等。

## 8. GPWL / GPSET / GPITEM / GROU 的 IDA 权威结论（`Core3D.dll` & `core.dll`）

本节汇总与分组读写直接相关的 E3D 内部实现核验结论，作为读侧、写侧与增量侧的共同依据：

1. **成员展开与去重顺序（`DB_PseudoGroupSMEMB` @ `Core3D.dll` `0x108B4980`、`DB_PseudoGroupSEXPND` @ `0x108B3360`、`sub_108ABBE0`、`sub_10769D80`）**：
   - 先收存储成员（GPITEM 链），再追加 `SCOSEL` 规则求值成员；
   - 内部用红黑树保序去重（与 gen-model 读侧「存储成员在前、规则成员在后、按先见去重」完全同口径）；
   - 跨库或失效的 `GPREF` 经 `isValid()` 检查后静默跳过（gen-model 读侧则额外显式记入 `unresolved[]` 坏槽，便于可观测性）。
2. **`GPITEM.SITEM` / `GPREF` 与 `GPRFTY`（`DB_PseudoGroupSITEM::getAtt` @ `Core3D.dll` `0x108B4700`、`putAtt` @ `0x108BAB50`）**：
   - `desvir.dat` 里 `GPITEM` 只声明隐式属性 `GPREF`（wide `word_offset=11`、2 字、type 16），`SITEM` 是伪属性入口，最终读写同一个 `GPREF` 隐式槽；
   - `GPITEM.GPRFTY` 在 `DB_PseudoGroupSITEM::getAtt` / `putAtt` 中用于区分隐含管身 `TUBI`（`TUBI` 与其关联管件共享 refno，靠 `GPRFTY` 标出引用的是隐含管身而非管件自身）。
3. **旧分组展开边界（`DB_PseudoOldGroupSEXPND` @ `Core3D.dll` `0x108B3730`）**：
   - 仅对 `GROU` 与 `GPSET` 做递归展开，**不含 `GPWL`**。
4. **`GPITEM` 隐式区字 `6..10` 布局（`core.dll` `sub_5AB2D40` / `sub_5AEA500` / `sub_5AEC110`）**：
   - 隐式区字 `6..9` 存显式属性流与成员块的盘址；
   - 字 `10` 为打包头 `0x20000000 | (explicit_words << 14) | member_words`；
   - 证实 `e3d-io` 新建元素时把字 `6..10` 初始化为 `[0, 0, 0, 0, 0x20000000]` 完全符合 dabacon 盘面格式，安全无副作用。
