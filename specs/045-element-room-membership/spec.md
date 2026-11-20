# Spec 045：构件的房间归属由 gen-model 回答（「房间」页签与「查看所属房间」）

**Created**: 2026-11-20  
**Status**: Clarified（2026-11-20：Q1–Q3 定 A，另两处未给推荐的一并定下，见 Clarifications）  
**Input**: 「复制粘贴管道后增量更新了，房间还是没有——分析调试并修复」；2026-11-20「审核目前的实现，还有哪些地方需要完善」
「先审核我们的代码实现逻辑」「先使用 spec driven 完善我们的开发方案」。  
**涉及两仓**：gen-model（接口）+ plant-ui（客户端）。代码先于本 spec 写了一版：gen-model 分支 `work/element-rooms-endpoint`
（`771893776` / `dcf6db95e` / `670ecf625`），plant-ui 分支 `work/element-rooms-client-master`（`c0c842951` / `2ef51ecfb` / `b1729cd6e`）。
本 spec 把那一版的审核结论写成要求，已写的代码按本 spec 返工；**两仓都未合并、未推送**。

## 背景事实

下面几条决定了这个特性的形状，写在前面免得实现时重新发现：

1. **旧查法只认 `pe` / `pe_owner`**。plant-ui 的 `plant_ui_data::room::element_rooms` 直连 SurrealDB：取元素自身与 `pe_owner`
   直接子层的 `room_relate` 边，同一间房保留最强一条，`via_member` 记最强那条是不是来自子层。平表化的库里 `pe` / `pe_owner`
   空或不全，它就恒返回空——这就是「复制粘贴的管道增量更新后房间还是没有」：服务端算出了房间边，界面问不到。
   全量解析的落盘库里它是对的（AMS rocksdb 站点 `ams-rooms-e2e-20261120`，10 个测试构件新旧查法逐个一致）。
2. **「自己没边、成员有边」很常见**。AMS 里 646 条支管自己没有房间边、只有子件有；565 条 `Copy-of` 支管里 11 条是这样。
   只看构件自身的查法对它们一律答「无房间归属」。
3. **0.1.48 离线包里已经带了一版草稿接口**。0.1.48 是从带未提交改动的主工作区编的，`GET /api/v1/element/rooms` 的草稿
   被一起编进去了（`v0.1.48` 标签里没有这条路由）。草稿少了 `array::flatten`：子件压两间房时只回一间（AMS 10 个构件里 4 个），
   子层查询整表扫描，每次 340–380 ms。**现场已经有在跑这版草稿的服务端。**
4. **分支实现的口径与性能已核实**。口径是「元素自身 + `inst_relate` 直接成员（`anc[1] = 元素`）」；子层查询加
   `anc CONTAINS` 后走 `idx_inst_relate_anc`，库上实测 24–25 ms（不加是 469–561 ms），结果相同。边遍历写法
   `array::flatten(($targets)<-room_relate)` 与旧查法的 `array::flatten(SELECT VALUE <-room_relate FROM $targets)` 在 AMS 上
   对拍 500 个目标（其中 436 个有两条以上边，共 3,762 行）0 差异（`output/ams-rooms-e2e-20261120/parity-edge-forms.txt`）。
5. **plant-ui 读面有三条既有纪律**：
   - 读面二选一（ADR-0026，`read_face/mod.rs`）：服务供数（出厂默认）/ 库供数（保留档：落盘 rocksdb、老版本模型服务、对拍）；
     「**数据线程内不许根据错误自行换面**」。同一文件头写着「房间只有库一条路，服务供数下经 `/health.mirror` 门控懒连」
     ——本特性要改这一句。
   - 不探测服务端版本、不做能力协商，只问「这一格给了没有」（ADR-0027）。
   - 房间树只走服务供数；老服务端没有路由是注释态加「重试」，不是故障（ADR-0033 D2）。
6. **gen-model 的房间有三条既有口径**：房间边与该根的模型行同一个事务落库（ADR-073 D1）；房间体制状态的词表
   `ready | degraded | initializing | disabled | unsupported | failed` 由 `spatial_rooms` 一处折出（`/spatial/rooms` 已在用）；
   「数不出时不给 0」「认旧后端看键在不在，不比版本号」（`web-service-api.md` §4.13.4，ADR-102）。
7. **分支实现的审核缺口**（2026-11-20）：
   - 客户端问服务端前仍跑 `require_mirror_feature("房间")`：要求不是 `store_mode=mem`、镜像 ready、浏览器能直连 SurrealDB。
     mem 服务端上界面永远显示「镜像不可直连」，服务端为内存库写的现算路径客户端用不上；库端口不对外时同样查不到。
   - 「请升级 gen-model」判得太宽：`message.contains("405")` 是子串匹配；`code == "not_found"` 在 mem 形态下也可能是
     「构件不存在」（`ApiError::from_domain` 把 `NoSuchElement` / `DbNotInMdb` 折成 404 `not_found`）。通用的
     `endpoint_missing()` 同样把 `not_found` 算作「没有路由」，不能直接拿来用。
   - mem 形态下 `room_code` 恒空；`resident_room_names()` 是空实现，注释却说「先问常驻房间模型」。
   - 缺失的 `inside_count` / `center_dist` 按 0 读；归并按房号而不是房间 refno（AMS 有 6 个房号被不同房间共用）。
   - 客户端解析不了的行静默丢弃；`eprintln!` 在浏览器端什么也不输出；同一构件的两次答复只核对 refno、不核对请求序。
   - 落盘形态对没算过的构件回 200 + 空列表，与「算过、不在任何房间」分不开。

## User Scenarios & Testing

### User Story 1 - 成员在房间里，构件就在房间里（Priority: P1）

作为模型查看者，我在服务供数下选中一根自己没有房间边、但子件在房间里的支管（复制粘贴出来的那种），「房间」页签和右键
「查看所属房间」要列出子件所在的**全部**房间，并标出「来自成员」。服务端是落盘库还是内存库，结果都一样。

**Why this priority**: 这是报上来的原始现象；不做这条，其余都没有意义。

**Independent Test**: AMS 落盘站点上选中 `/-CCV-S-3-L-1207`（24381/58940）看到 R321（1RX-R321，来自成员）；选中
24384/23934 看到 R321 与 R211；同一工程的 mem 站点上结果相同。

**Acceptance Scenarios**:

1. **Given** 服务供数、落盘库，**When** 选中 24381/58940，**Then** 列出 R321、房间码 1RX-R321、标「来自成员」。
2. **Given** 一个成员横跨两间房，**When** 查它的上级，**Then** 两间房都列出，不只回第一间。
3. **Given** `store_mode=mem` 的服务端，**When** 查同一构件，**Then** 界面去问服务端并列出同样的房间；
   **不得**出现「镜像不可直连」。
4. **Given** 浏览器只能连到 gen-model 的 HTTP 端口、连不到数据库端口，**When** 查，**Then** 照样列出。

---

### User Story 2 - 「不知道」不说成「没有」，算完了自己跟上（Priority: P1）

作为模型查看者，我在 E3D 里复制粘贴一根管道、增量更新跑完之后，选中它就要看到房间；房间还没算完（这根的生成根还没生成、
生成失败、或所在库欠着房间重算）的时候，界面要说「还没算完」，而不是「无房间归属」。

**Why this priority**: 「无房间归属」会被当成结论；把未知说成没有，正是这次问题被报上来的样子。

**Independent Test**: 在 AMS 站点上对一根支管触发一次增量更新：生成完成之前查，显示「还没算完」；取回工作完成后不重新选中，
页签自己换成房间列表。

**Acceptance Scenarios**:

1. **Given** 选中的构件所在生成根还没生成，**When** 查，**Then** 显示「房间归属还没算完」类注释并带「重试」，不显示「无房间归属」。
2. **Given** 取回工作完成、该根已生成，**When** 宿主按既有触发点重问，**Then** 列出房间，用户不用重新选中。
3. **Given** 该根生成失败或所在库欠房间重算，**When** 查，**Then** 显示原因与「重试」。
4. **Given** 构件已是主选中，**When** 再点「查看所属房间」，**Then** 重问一次（`2ef51ecfb` 的行为保留）。

---

### User Story 3 - 遇到老服务端说清楚，不误导、不少画（Priority: P1）

作为模型查看者，新界面连到老服务端时，我要看到一句明白的话：缺什么、怎么办；不能看到少了房间的列表，也不能在服务端其实
支持时被叫去升级。

**Why this priority**: 0.1.48 草稿已在现场；新界面一旦先于修好的服务端发出去，就会少画房间而没人发现。

**Independent Test**: 新界面分别连 ≤0.1.47（没有路由）、0.1.48（草稿）、修好的服务端，各查同一构件，看界面状态。

**Acceptance Scenarios**:

1. **Given** 服务端没有这条路由，**When** 查，**Then** 注释「当前 gen-model 不提供构件房间归属查询，请升级；或在设置里切到
   库供数」并带「重试」，不是红色故障。
2. **Given** 服务端是 0.1.48 草稿（答复里没有口径标记），**When** 查，**Then** **不画**它的列表，注释同上并说明该版本的答复会漏房间。
3. **Given** mem 服务端还不认识这个构件（回带 code 的 404），**When** 查，**Then** 显示「服务端还没有这个构件（可能尚未同步）」
   并带「重试」，**不**叫人升级。
4. **Given** 错误信息里碰巧含 `405`（例如 refno 24381/140525），**When** 出错，**Then** 不被认成「服务端不支持」。

---

### User Story 4 - 库供数照旧（Priority: P2）

作为在库供数下工作的人（落盘 rocksdb、对拍），我看到的房间归属与现在一样，界面不为它发 HTTP。

**Why this priority**: 库供数是保留档，本特性不该让它退步，也不在这次给它换口径。

**Independent Test**: 库供数下查 AMS 的 10 个测试构件，与旧查法逐个一致；抓包没有 `/element/rooms` 请求。

**Acceptance Scenarios**:

1. **Given** 库供数，**When** 查，**Then** 走旧查法（镜像门 + 直连库），结果与现在相同。

---

### User Story 5 - 列出来的每一格都可信（Priority: P2）

作为模型查看者，房间码在内存库下也要有（能算出来的时候）；房号相同的两间房不被并成一间；拿不到的数值显示为空而不是 0；
解析不了的行不悄悄消失。

**Why this priority**: 都是「看着像真的」的错，单独都不致命，但会让人不信这张表。

**Independent Test**: 服务端单测与客户端单测分别注入对应数据。

**Acceptance Scenarios**:

1. **Given** mem 服务端、房间名与房号能算出房间码，**When** 查，**Then** `room_code` 有值，与落盘形态一致。
2. **Given** 两间不同的房间房号相同，**When** 一个构件压在两间上，**Then** 列出两行。
3. **Given** 一条边缺 `inside_count`，**When** 查，**Then** 该格为空，不显示 0。
4. **Given** 答复里有一行面板 refno 解析不了，**When** 客户端收到，**Then** 页签显示失败并点名那个值，不画缺行的列表；
   日志在浏览器端也看得到。

---

### User Story 6 - 快速切换选中不串结果（Priority: P3）

作为模型查看者，我连续点同一个构件（或来回切换）时，晚到的旧答复不能盖掉新答复。

**Independent Test**: 纯函数测——两次请求的答复乱序到达，只采纳后发的那次。

**Acceptance Scenarios**:

1. **Given** 对同一构件先后发了两次查询，**When** 第一次的答复后到，**Then** 丢弃它。

---

### Edge Cases

- **构件是房间面板或房间 FRMW 本身**：面板是 `room_relate` 的 `in` 端，不是被归属的构件；本接口照常回它作为成员的归属（通常为空）。
  「这块面板属于哪间房」仍走既有的 `PanelRoom`，不在本特性里。
- **两层以上的结构**（EQUI → SUBE → 几何件）：只聚合直接成员，EQUI 拿不全房间。与旧查法一致，记为已知限制（见 Assumptions）。
- **构件所在库不在当前 MDB**：服务端回 404 `not_found`（`DbNotInMdb`）；界面按 US3 场景 3 的方式说「服务端没有这个构件」。
- **站点关了房间计算**（`room_enabled = false`）或进程没编房间特性：界面说「本服务端不计算房间」，不给「重试」以外的动作。
- **房间模型初始化中**：界面说「房间模型初始化中」并带「重试」。
- **成员很多的构件**（上千个直接成员的 EQUI）：子层查询走索引，答复行数以房间数为上限；不得退回整表扫描。
- **生成进行中**：读的是读取那一刻的边；同一根的模型行与房间边同事务落库，不会读到「有模型、没房间边」的半截。
- **房号在全库不唯一**：一律以房间 refno 区分，房号只用于显示。

## Requirements

### Functional Requirements

**服务端（gen-model）**

- **FR-001**: MUST 提供只读接口 `GET /api/v1/element/rooms?refno=<a/b|a_b>`，过与其它只读接口相同的身份门
  （`project` / `mdb` / `namespace`）。refno 解析不了 MUST 回 400 `bad_request` 且带错误包封（不得是空包体）。
- **FR-002**: 口径 MUST 是「元素自身 + 直接成员」：直接成员 = `inst_relate` 中 `anc[1]` 等于该元素的行，查询 MUST 带
  `anc CONTAINS <元素>` 以走 `idx_inst_relate_anc`。落盘与内存两种形态 MUST 同口径。
- **FR-003**: 每间房 MUST 只出一行，取最强的一条边（`inside_count` 大者优先，再比 `center_dist` 小者），强度相同优先元素自身的边；
  `via_member` MUST 标明最强那条是否来自成员。归并键 MUST 是**房间 refno**，不得是房号。
- **FR-004**: 答复 MUST 带口径标记 `caliber`（固定字面，建议 `"self_and_direct_members"`）与形态 `source`（`durable | memory`）。
  `caliber` 是客户端把本接口与 0.1.48 草稿分开的唯一依据，MUST NOT 省略。
- **FR-005**: 答复 MUST 带房间体制状态 `status`（与 `/spatial/rooms` 同一词表、**同一处折出**）与 `reason`（非 ready 时）。
  `status` 不是 `ready` / `degraded` 时，`memberships` MUST 为空、`settled` MUST 为 `null`。房间体制状态 MUST 用 200 + `status`
  表达，本接口 MUST NOT 再用 409 `unsupported` / `updating`（Q2 = A）。
- **FR-006**: 答复 MUST 能区分「算过」与「还不知道」：增加完备性一格（建议 `settled: true | false | null`，`false` / `null` 时带
  `settled_reason`）。构件所在生成根还没生成、生成失败、或所在库欠房间重算时 MUST 是 `false`；判断不了 MUST 是 `null`；
  只有 `true` 时空列表才表示「不在任何房间」（Q3 = A，本期做）。内存形态里「房间模型正在按新数据更新」
  （分支现在回 409 `updating`）MUST 是 `false`；「构件不在任何生成单元里」MUST 是 `null`。
- **FR-007**: 构件服务端不认识时，MUST 回带错误包封的 404 `not_found`（mem 形态的既有分类），或回 `settled` 非 `true` 的 200；
  MUST NOT 回 `settled: true` 的空列表。
- **FR-008**: 边上缺失的 `inside_count` / `center_dist` MUST 输出 `null`，MUST NOT 补 0。
- **FR-009**: `room_code` MUST 在两种形态下按同一规则计算（房间名 + 房号，与 `fn::room_code` 同构）；算不出为 `null`。
  `resident_room_names()` MUST 要么实现、要么删除，注释 MUST 与代码一致。
- **FR-010**: 读库得到的行解析不了时 MUST 整次失败（500 `internal`，消息点名那条记录），MUST NOT 返回缺行的列表。
  与 ADR-102 房间构件数「宁可整次不给也不少算」同一口径：少一行就是少一间房。
- **FR-011**: 落盘形态下 BRAN 级构件的一次查询，AMS 上 p95 MUST ≤ 50 ms；SQL 形状 MUST 由单测钉住（带 `anc CONTAINS`、不含
  `pe_owner`、边遍历带 `array::flatten`）。
- **FR-012**: `docs/specs/web-service-api.md` MUST 新增 §4.13.7 写明本接口的契约，含「调用方怎么认旧后端」一段
  （没有路由 → 404/405 空包体；0.1.48 草稿 → 没有 `caliber`）。

**客户端（plant-ui）**

- **FR-101**: 构件房间归属 MUST 成为读面的一项：`ReadFace::element_rooms`。服务供数 → 本接口；库供数 → 既有
  `plant_ui_data::room::element_rooms`（照旧过镜像门）。`read_face/mod.rs` 文件头「房间只有库一条路」MUST 改写；
  `data_rs_reads_only_through_read_face` 的禁单 MUST 加上从 `data.rs` 直调这两条路。
- **FR-102**: 服务供数这条路 MUST NOT 经过 `require_mirror_feature`，MUST NOT 连接 SurrealDB。
- **FR-103**: 结果分型 MUST 是一个纯函数，七种结果各有界面状态：
  1. 没有路由（404 / 405 且包体不是错误包封）→ 注释「请升级 gen-model，或切到库供数」+「重试」；
  2. 答复没有 `caliber` → 同上，并说明该版本的答复会漏房间；
  3. `status` 不是 `ready` / `degraded` → 注释写 `reason` +「重试」；
  4. `settled` 不是 `true` → 「房间归属还没算完」（写 `settled_reason`）+「重试」；
  5. 带错误包封的 404 `not_found` → 「服务端还没有这个构件（可能尚未同步）」+「重试」；
  6. 其它错误 → 失败态，带原文；
  7. 成功 → 列表；空列表 =「不在任何房间」。
- **FR-104**: 「没有路由」MUST 按结构判（HTTP 状态 + 包体是否为错误包封），MUST NOT 用子串匹配，MUST NOT 把
  `code == "not_found"` 算作没有路由。同文件 `element_attributes` 的同类子串判法 MUST 一并改掉。
- **FR-105**: 答复里有解析不了的行时，整次答复 MUST 判为失败并点名那个值，MUST NOT 丢掉这一行照画其余（只可能是两边契约
  对不上，应当响亮）；失败 MUST 写进浏览器端也看得到的日志通道，不得只用 `eprintln!`。
- **FR-106**: 每次查询 MUST 带请求序号；答复 MUST 只在序号是该构件最新一次时采纳。
- **FR-107**: 重问的触发点 MUST 是：主选中变化、取回工作完成、已选中时点「查看所属房间」、点「重试」。MUST NOT 新增定时轮询。
- **FR-108**: 库供数下 MUST NOT 发出本接口的请求。

### Key Entities

- **归属行**：一间房对一个构件的归属——房间 refno、房号、房间码（可空）、命中的面板、强度两格（可空）、是否来自成员。
- **口径标记 `caliber`**：答复按什么范围聚合。它的存在本身就是「这是修好后的接口」的证据。
- **房间体制状态 `status`**：这台服务端此刻能不能算房间，与 `/spatial/rooms` 同一份。
- **完备性 `settled`**：这个构件的归属是不是已经算完；`null` 表示判断不了，不等于「算完了」。
- **读面**：服务供数 / 库供数，宿主启动或热切时选定，数据线程内不随错误改变。

## Success Criteria

- **SC-001**: AMS 落盘站点上，修好的服务端对 10 个测试构件的答复与库里手查逐个一致（`compare-rooms.ps1` 10/10 MATCH），
  p95 ≤ 50 ms。
- **SC-002**: 同一工程的 mem 站点上，同 10 个构件的房间集合与落盘站点一致，房间码一致。
- **SC-003**: 新界面 + 修好的服务端在浏览器里：24384/23934 显示 R321 与 R211；每次选中恰好一次 `/element/rooms` 请求，
  这次查询不建立任何数据库连接。
- **SC-004**: 新界面 + 0.1.48 草稿服务端：显示「请升级 / 切库供数」注释，从不显示少了房间的列表；新界面 + 没有路由的服务端：同一注释，
  不是红色故障。
- **SC-005**: 分型纯函数的单测覆盖 FR-103 的七种结果；把子串判法、`not_found` 算没有路由、或在服务供数路径上加回镜像门，
  对应测试变红。
- **SC-006**: 一次增量更新：生成完成前查，界面显示「还没算完」；取回工作完成后不重新选中，页签换成房间列表。
- **SC-007**: 服务端单测：同房号两间房 → 两行；缺 `inside_count` → `null`；一个构件两条边 → 两行（去掉 `array::flatten` 就红）；
  SQL 形状断言（`anc CONTAINS`、无 `pe_owner`）。

## Assumptions

- **只聚合一层成员**。与旧查法一致；EQUI → SUBE → 几何件这类两层结构不在本期，另开。
- **库供数不换口径**。它仍是 `pe_owner` 子层的旧查法，平表化库下仍可能为空——库供数是保留档，本期不动。
- **其它房间功能不动**。房间详情、房间浏览器、X-Ray、`PanelRoom` 仍只走库，照旧过镜像门。
- **不做版本协商**（ADR-0027）。认旧服务端只看路由在不在、`caliber` 在不在。
- **发布顺序**：修好的服务端（0.1.49 或下一个版本）先发或与新界面同发；新界面先到时按 US3 降级，不少画。
- **0.1.48 离线包不打补丁**。现场修复靠升级服务端。
- **plant-ui master 合并在本 spec 定稿、两仓按 tasks 返工并验收之后**；合并时只提交 `web/public/pkg`，`vendor/registry` 的换行差异不提交。

## Clarifications

### Session 2026-11-20

用户：「按你推荐的方案做。没有明确推荐的，你结合当前情况选最合适的继续，并简要说明理由。」

- Q1 → **A**：老服务端显示注释 +「重试」，提示升级或手动切库供数；数据线程不换面。写入 FR-103、US3。
- Q2 → **A**：200 + `status` / `reason`，与 `/spatial/rooms` 同一份；本接口不再用 409。写入 FR-005。
- Q3 → **A**：本期做 `settled`。写入 FR-006。
- 未给推荐、由实现方定下的两处：
  - 解析不了的行：服务端整次失败（FR-010），客户端整次判失败并点名（FR-105）。理由：ADR-102 已定「宁可整次不给也不少算」，
    少一行就是少一间房，正是本 spec 要治的那类错；客户端解析失败只可能是契约对不上，应当响亮。
  - 内存形态的两种「算不了」：房间模型正在按新数据更新 → `settled: false`；不在任何生成单元里 → `settled: null`（FR-006）。
    理由：与 Q2 的「200 + 状态」是一套说法，客户端不再多分一类错误。

### 当时的选项（留底）

- **Q1 服务供数遇到老服务端怎么办**
  - **A（推荐）**：注释 +「重试」，用户可在设置里手动切到库供数。与读面纪律（不随错误换面）和 ADR-0033 一致，代码最少。
  - B：自动退回旧查法。需要给读面纪律开一个房间例外并补 ADR；老服务端 + 平表化库时退回去照样是空，治不了本 spec 的病。
  - C：不处理，只靠同版发布。草稿服务端会让新界面少画房间而无提示。
- **Q2 房间体制答不了时的答复形状**
  - **A（推荐）**：200 + `status` / `reason`，与 `/spatial/rooms` 同一份；去掉本接口的 409 `unsupported` / `updating`。
  - B：保留分支现在的 409。客户端要多分一类错误，且与房间清单两套说法。
- **Q3 「还没算完」（FR-006）本期做不做**
  - **A（推荐）**：本期做。US2 的核心就是它；依据是生成根是否已生成、是否生成失败、所在库是否欠房间重算，判断不了给 `null`。
  - B：推后。本期只修 P1 的其余部分，「还没算完」的构件暂时仍显示「无房间归属」。
