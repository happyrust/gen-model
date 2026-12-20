# Plan 045：构件的房间归属由 gen-model 回答

**Date**: 2026-11-20  
**Spec**: `specs/045-element-room-membership/spec.md`（Clarified：Q1–Q3 = A；方案复审改口径为自身 + 全部后代、库供数同口径；实现审核补 FR-013 / FR-109；复审第 3 条补 FR-110；复审第 6 条补 FR-111；房间详情遇老边补 FR-112）

## Summary

把「选中构件 → 它在哪些房间」从 plant-ui 直连库拼图查询，改成服务供数下问 gen-model 的
`GET /api/v1/element/rooms`。两仓各有一版未合并的实现（见 spec 头），本 plan 是在它们之上返工：

1. **gen-model：接口契约升到 spec 的形状**——答复加 `caliber`、房间体制 `status` / `reason`（与 `/spatial/rooms`
   同一处折出）、完备性 `settled` / `settled_reason`；按房间 refno 归并；强度两格可空；两种形态都算房间码；
   解析不了整次失败；去掉 409 门。口径是「自身 + 全部后代」（`inst_relate.anc CONTAINS`；读透形态逐生成根算再合并，
   `settled` 逐根折叠），层级容器回 422 `container`。写进 `web-service-api.md` §4.13.8。
2. **plant-ui：房间归属进读面**——`ReadFace::element_rooms`：服务供数问接口、不过镜像门；库供数直连库、与服务端同口径，
   空结果说「判断不了」。答复按类型解、由一个纯函数分成八种界面状态；「没有路由」按结构判；`RoomVm` 加「还没算完」；
   请求带序号；失败进界面日志。

房间详情 / 浏览器 / X-Ray / `PanelRoom` 不动（房间详情只按 FR-112 补成员边的老边读法）；不加版本协商。

## Technical Context

- **Language/Version**：Rust edition 2024，两仓同工具链；plant-ui 另有 wasm32 网页包。
- **Primary Dependencies**：axum（gen-model `http_api`）、fork SurrealDB 2.x、egui / ehttp（plant-ui）。
- **Storage**：只读。落盘形态读 `inst_relate`、`room_relate`、`room_panel_relate`、房间 `pe` 名；内存形态读常驻房间模型与
  进程内存储；`settled` 只读水位行（`model_coverage`）与房间欠账评估（`room_recompute`）。
- **Testing**：纯函数单测（归并、SQL 形状、`settled` 判法、客户端分型、答复解析、序号）、分支已有的 `mem://` 库测、
  源码形状断言（读面路由、服务路径无镜像门）、真机（AMS rocksdb 站点 `ams-rooms-e2e-20261120`：库 8109 / 后端 8122 /
  rs-server 9198）。
- **Target Platform**：Windows / PowerShell；网页端经 rs-server。
- **Constraints**：禁止 `cargo clean`；release 编译走 `output/ops/with-build-lock.ps1`（启动门槛 24 GB、`-Jobs 2`）；
  plant-ui 工作树的 `vendor/registry` 是从主检出镜像来的，**不提交**；不动其它站点；不推送。
  用户 2026-11-20 定了端到端用落盘 rocksdb；mem 形态以进程内测试为主，真机 mem 站点要开时先问。

## Constitution Check

- **I 水位是承诺**：全程只读。`settled` 读 `dbnum_watermark` 与进程内生成根账本，不写、不推进、不重置任何水位。
- **II 一条规则只有一份实现**：
  - 房间体制状态只从 `fast_model::spatial_rooms` 折出（`/spatial/rooms` 同一份），删掉分支里 `room_membership()` → 409 的第二套；
  - `settled` 只用既有权威：`model_coverage::generation_root_cache_current`（生成根凭证，ADR-079）+
    `room_recompute::owed_dbnums_in_scope`（房间欠账）；不读已退役的 `gen_root`；
  - 房间名与 `/spatial/rooms` 同源（`ElementAttributes::name_of`），房间码规则服务端只留 `room_membership_api::room_code_of`
    一份，两种形态共用；
  - **例外**：库供数是 plant-ui 自己直连库的查询，口径（自身 + 全部后代、层级容器拒答）在两仓各写一份 SQL。
    见 Complexity Tracking。
- **III 静默失效**：缺失的强度给 `null`（FR-008），库供数同样留空（FR-109）；解析不了整次失败（FR-010 / FR-105）；客户端分型
  穷尽匹配、无 `_ => Ready`；`eprintln!` 换成界面日志；`settled` 判不了给 `null`，不默认成 `true`；落盘形态先判 `settled`
  再读边，不把提交前的边配上 `true`（FR-013）。
- **IV 队列**：不碰队列。
- **V 标识只用真值**：归并键是房间 refno；房间码、强度、`settled` 拿不到一律留空并写原因。
- **VI 可执行守护**：每条要求对应一条「回退就红」的测试，清单见 tasks（先红后绿）。

结论：通过，带一项 Complexity Tracking。

## Complexity Tracking

| 偏离 | 为什么避不开 | 缓解 |
|---|---|---|
| 库供数保留客户端自己的口径实现（II） | 库供数本来就是「不经模型服务」的保留档；改成问服务端就不是库供数了 | 两仓 SQL 各由单测钉同一组形状（`anc CONTAINS`、无 `pe_owner`、`array::flatten`）；强度缺失两仓同按最弱归并、留空（FR-008 / FR-109）；`--read-face-parity` 加一项房间归属对拍，AMS 上两面逐个一致；库供数空结果不下结论（它查不到生成凭证） |

## Referenced Decisions

- gen-model ADR-073：房间边与该根的模型行同事务落库——「根已生成」就是「这根的房间边已在」，`settled` 的依据。
- gen-model ADR-079：`gen_root` 退役，生成根凭证 = 库级水位承诺 ∨ 进程内账本；`settled` 照它读，不读逐根表。
- gen-model ADR-102 与 `web-service-api.md` §4.13.4：房间体制 `status` 词表、「数不出不给 0」「宁可整次不给也不少算」、
  「认旧后端看键在不在」。
- plant-ui ADR-0026：读面二选一，数据线程不随错误换面（Q1 = A 的依据）。
- plant-ui ADR-0027：不探版本，按格缺席降级（`caliber` 的依据）。
- plant-ui ADR-0033 D2：服务端聚合的房间功能在老服务端上是注释态加「重试」。
- plant-ui 读面双模计划 D6（`docs/plans/2026-09-07-read-face-dual-mode.md`）：「房间只有库一条路」。**本特性修订它**：
  构件归属进读面，其余房间功能仍只走库。补 plant-ui ADR-0035 记下这次修订（号到提交时复核）。

## 契约（写进 `web-service-api.md` §4.13.8 的底稿）

```json
{ "refno": "24384_23934",
  "caliber": "self_and_descendants",
  "source": "durable | memory",
  "status": "ready | degraded | initializing | disabled | unsupported | failed",
  "reason": "仅 status 非 ready 时出现",
  "settled": true,
  "settled_reason": "仅 settled 不是 true 时出现",
  "memberships": [
    { "room": "24381_34978", "room_num": "R321", "room_code": "1RX-R321", "panel": "24381_34980",
      "inside_count": 8, "center_dist": 2586.29, "via_member": true } ] }
```

- `caliber` / `source` / `status` / `settled` / `memberships` **恒出现**；`settled` 可为 `null`；`room`、`room_code`、`inside_count`、
  `center_dist` 可为 `null`。
- `status` 非 `ready` / `degraded`：`memberships = []`、`settled = null`。
- 错误一律带包封：400 `bad_request`（refno 解析不了）、404 `not_found`（构件不认识 / 不在 MDB）、422 `container`
  （WORL / SITE / ZONE）、500 `internal`（含解析不了的行）。
- 认旧后端：没有路由 = 404 / 405 且包体不是错误包封；0.1.48 草稿 = 200 但没有 `caliber`；只到直接成员的旧口径 =
  `caliber` 是 `self_and_direct_members`。不要比版本号。

## Project Structure

```text
specs/045-element-room-membership/
├── spec.md
├── plan.md
└── tasks.md

# gen-model（工作树 gen-model-element-rooms，分支 work/element-rooms-endpoint）
src/web_service/room_membership_api.rs   # 契约结构、归并、可空强度、房间名 / 房间码、settled、解析失败上浮
src/web_service/handlers.rs              # element_rooms：去 409 门、接 status 与 settled、400 带包封
src/data_interface/room_read_through.rs  # 内存形态：RoomNotReady / 无生成根 → settled
docs/specs/web-service-api.md            # §4.13.8
changelog.md

# plant-ui（工作树 plant-ui-element-rooms，分支 work/element-rooms-client-master）
crates/plant-ui-app/src/model_update_api.rs   # 答复类型、「没有路由」按结构判、element_attributes 同类修正
crates/plant-ui-app/src/read_face/mod.rs      # ReadFace::element_rooms + 文件头改写
crates/plant-ui-app/src/read_face/service.rs  # 服务供数：问接口，不过镜像门
crates/plant-ui-app/src/read_face/store.rs    # 库供数：等库连接、同口径查询、空结果 → 判断不了
crates/plant-ui-data/src/room.rs              # 库供数 SQL：自身 + 全部后代、层级容器拒答
crates/plant-ui-app/src/read_face/parity.rs   # 对拍加房间归属一项
crates/plant-ui-app/src/data.rs               # Req::ElementRooms 走读面、带序号、分型纯函数、禁单测试
crates/plant-ui-app/src/main.rs               # 序号守门、结果落 RoomVm、失败进界面日志
crates/plant-ui/src/vm.rs                     # RoomVm::Pending
crates/plant-ui/src/workbench/room.rs         # 「房间」页签画 Pending / Unavailable（都带「重试」）
crates/plant-ui/src/workbench/tree.rs         # 「查看所属房间」子菜单同步新状态
docs/adr/0035-element-rooms-are-a-read-face-read.md
CHANGELOG.md
```

## Implementation

**服务端**

1. **契约结构**（`room_membership_api.rs`）：`ElementRoomsReply { refno, caliber, source, status, reason, settled,
   settled_reason, memberships }`；`reason` / `settled_reason` 为 `None` 时不序列化，`settled` 始终序列化（`null` 有含义）。
   `RoomMembership` 的 `room`、`room_code`、`inside_count`、`center_dist` 均为 `Option`。
2. **归并按房间 refno**：流程改为「读边 → 按面板查房间 → 归并」。面板不在册（查不到房间）的边以「未在册 + 房号」为键单列，
   `room = null`。强度比较时 `None` 记为最弱。
3. **可空强度**：`read_edges_on` 的行类型把两格改成 `Option`，删掉「缺就记 0」。任何一行反序列化失败 → 整次 `Err`，消息点名记录。
4. **房间名与房间码**：房间名与 `/spatial/rooms` 同源——那边把 `state.direct_tree` 当 `ElementAttributes` 传给
   `list_rooms_with_model`（`handlers.rs` 约 2537 行，`spawn_blocking` 里调 `name_of`），这里照样取。两种形态都有，
   于是删掉 `resident_room_names()` 桩与 `room_names_sql` 库查兜底。房间码一律经 `room_code_of(name, room_num)`；取不到名
   就是 `null`。AMS 上由 `compare-rooms.ps1` 的房间码列与旧客户端对账。
5. **房间体制状态**：直接调 `spatial_rooms::rooms_availability()`（`/spatial/rooms` 与 `/health.features.room` 的同一处折法），
   取 `status` / `reason`。非 ready / degraded 直接回空答复，不读边。面板 → 房间仍按现在的路子（落盘查
   `room_panel_relate`，内存用常驻模型），不在本期换成 `availability.model`——现路子已经过 AMS 10/10 与 500/0 对拍。
6. **settled**（新函数 `membership_settled`）：
   - 解生成根：`DirectTreeService::generation_root_of(refno, unit_types)`（读树源的 OWNER 链，不读 `pe`，两种形态都能用；
     同步函数，放 `spawn_blocking`），`unit_types` 与 `room_read_through::lookup_scoped` 同一份。`Ok(None)` → `null`（不在任何
     生成单元里）；`Err` → `null`（判不了）。不用 `resolve_live_element_generation_root`：它走 `pe` 链，平表化库上会失败。
   - `model_coverage::generation_root_cache_current(root)`：`Ok(false)` → `false`（「所在生成单元还没按最新数据生成，或生成失败待重试」）；
     `Err` → `null`。
   - `room_recompute::owed_dbnums_in_scope()`：含该根所在库 → `false`（「所在库欠整库房间重算」）；`None` → `null`。
   - 三步都过 → `true`。判定逻辑写成纯函数（输入三个观测结果，输出 `(Option<bool>, Option<String>)`），IO 在外层。
   - 以上三步只用于落盘形态。内存形态：`lookup_scoped` 的 `RoomNotReady` → `false`；`no_generation_root_reply`
     （`calculation_status: not_computed`）→ `null`；正常答复（`computed`，当场现算且经 `require_stable` 核过）→ `true`。
     欠账说的是库上 `room_relate` 要重算，内存形态不落边，不适用。
   - 时间预算：欠账评估自带 2 秒封顶；各步超时一律 `null`，不影响 `memberships` 的返回。
   - **先判后读**（FR-013，实现审核加）：落盘形态先 `durable_settled`、再读边，不放进同一个 `join!`。凭证与整库房间对齐都在
     对应写入提交之后才记，先看到「算完」，之后读到的边就不早于那次提交；倒过来或并发读，生成落在两次读之间时会把
     提交前的边配上 `true`。代价是答复多出读边那一段时间，由 T029 分项计时看住。
7. **处理器**（`handlers.rs::element_rooms`）：删掉 `room_membership()` → 409 与 `room_membership_error` 的 409 分支；
   两种形态都取 `state.direct_tree`（房间名与生成根要用）；组装 `ElementRoomsReply`；其余错误仍走 `ApiError::from_domain`。核对 refno 解析失败回的是带包封的 400。
8. **文档**：`web-service-api.md` §4.13.8（上面的契约 + 口径 + 认旧后端）；`changelog.md` 一条。
8a. **口径改为自身 + 全部后代**（方案复审加，覆盖第 6 步里的单根写法）：
   - 落盘：`edges_sql` 用 `SELECT VALUE in FROM inst_relate WHERE anc CONTAINS <元素>` 取全部后代，不再比 `anc[1]`。
   - 生成根：`DirectTreeService::generation_roots_in_subtree(refno, unit_types)`——构件在某个生成单元里就是那一个根，
     在生成单元之上（PIPE）就是子树里的全部根。落盘 `settled` 逐根判（`generation_roots_cache_current` 一次批量），
     `settled_over_roots` 折叠：有一根 `false` 即 `false`，否则有一根 `null` 即 `null`，原因点名那一根。
   - 读透：`lookup_with_members` 对每个根钉住 epoch / 凭证、各自现算，再合并；任一根不稳就是 `RoomNotReady`（`false`）。
     记录是否入选看投影记录的 `ancestors` 是否含该元素。
   - 层级容器：`element_rooms` 先取类型，`generation_root::is_coarse_hierarchy_noun` 为真就回 `ContainerScope`，处理器映成
     422 `container`。`caliber` 字面改 `self_and_descendants`。

**客户端**

9. **传输层「没有路由」**（`model_update_api.rs`）：`error_packet` 在 404 / 405 且包体解不出 `code` 时把 `code` 定为
   `route_missing`，`message` 仍是 `HTTP {status}: …`（`endpoint_missing()` 靠 message 判，行为不变）。
   `element_attributes` 里的 `contains("405")` 改成认 `route_missing`。
10. **答复类型**：`ElementRoomsReply`（全部 `#[serde(default)]`；`caliber: Option<String>`，缺席即草稿）。
11. **分型纯函数**（`data.rs`）：`classify_element_rooms(Result<ElementRoomsReply, Failure>) -> RoomsOutcome`，
    `RoomsOutcome = Ready(Vec<RoomRelation>) | Pending { reason, partial } | Unavailable(String) | Failed(String)`，
    按 spec FR-103 八种：`route_missing` → Unavailable；无 `caliber` 或 `caliber` 不是 `self_and_descendants` → Unavailable；
    `status` 非 ready / degraded → Unavailable(reason)；带包封 `not_found` → Unavailable（服务端没有这个构件）；
    带包封 `container` → Unavailable（服务端原话）；其它错误 → Failed；任一行解析失败 → Failed（点名，`settled` 是不是
    `true` 都一样）；`settled != Some(true)` → Pending（`settled_reason` 加答复里已有的行，FR-110）；否则 Ready。库供数：有边 → Ready；一条边都没有 → Unavailable（判断不了算完没有）；层级容器 → Unavailable；
    出错 → Failed。
12. **读面**：`ReadFace::element_rooms(refno, scope)`。Service → `model_update_api::element_rooms` → 分型；
    Store → `plant_ui_data::connect()` + `plant_ui_data::room::element_rooms`（SQL 与服务端同口径：先取 `pe` 的 `noun`
    拒答层级容器，再 `inst_relate.anc CONTAINS` 取后代），**不过镜像门**（返工时改：镜像门要问模型服务的
    `/health`，违反 `store_face_never_touches_the_service`；`require_mirror_feature` 因此保持私有）。`read_face/mod.rs` 文件头
    「房间只有库一条路」改为「构件归属进读面，其余房间功能只走库」。
    库供数边行的强度两格按 `Option` 读（FR-109，实现审核加）：老边缺这两格时留空、按最弱归并，与服务端 `strength_cmp`
    同一规则，不让一条老边整次失败。房间详情的成员边同样按 `Option` 读（FR-112，后来补）：归并与排序抽成
    纯函数 `rank_members`，用同一个可空比较；只按非空比的 `strength_cmp`（客户端）删掉。
13. **数据线程**：`Req::ElementRooms { refno, seq }` → `face.element_rooms(..)` → `Evt::ElementRooms { refno, seq, outcome }`；
    删掉 `eprintln!`；禁单测试 `data_rs_reads_only_through_read_face` 加 `model_update_api::element_rooms(` 与
    `plant_ui_data::room::element_rooms(`。
14. **宿主**（`main.rs`）：`rooms_seq` 递增；只采纳 `refno == 主选中 && seq == 最新` 的答复（判定写成纯函数）；
    `RoomsOutcome` → `RoomVm`；Failed / Unavailable 写进界面日志（`logs.warn_of`）。触发点不变（选中变化、取回工作完成、
    已选中时「查看所属房间」、重试）。重试与已选中时「查看所属房间」只发归属这一问（`ask_rooms`）；
    选中变化与取回工作完成才连面板所属房间一起问（`refetch_rooms`），面板那份回包会重开房间 X-Ray
    （FR-111，复审第 6 条补）。
15. **视图**：`RoomVm::Pending { refno, reason, partial }`、`RoomVm::Unavailable { refno, reason }`（带构件号：右键可以落在多选集里
    非主选中的行上，子菜单只在问的那一行上画它们）；`workbench/room.rs` 画中性注释 +「重试」，`Unavailable` 也带
    「重试」；`tree.rs` 的子菜单同步两种状态的文案。强度两格改 `Option`，缺席显示「—」（US5-3）。
    `partial` 不空时页签与子菜单照画这些行，顶上标明可能不全或已过时并给「重试」，不标主归属、子菜单不给
    「显示房间模型」；属性面板芯片只认有结论；`begin_query` 只拿有结论的列表当占位（FR-110，复审第 3 条补）。
16. **对拍与文档**：`read_face/parity.rs` 加房间归属一项（两面比房间集合）；plant-ui ADR-0035；`CHANGELOG.md`。

**顺序与证据**

17. 先落会红的回归再实现；`rustfmt` → 定向 `cargo test` → 两仓 `cargo check` 全过后才编 release。
18. 真机顺序：
    1. 还是 0.1.48 后端时先换新网页包，验「草稿 → 注释、不少画」（SC-004）；
    2. 换修好的后端（备份 `aios-database.0.1.48.exe`），跑 `compare-rooms.ps1 -Label fix`（SC-001）与界面测试（SC-003）；
    3. 让一个生成根「未安定」（子树删除后、ensure 之前）查一次，再 ensure 后查一次（SC-006）；具体做法实现时先确认
       「子树删除会让该根的凭证失效」这一点，不成立就改用其它能让账本挂起的办法；
    4. 库供数对拍（`plant-ui-app --read-face-parity`）。
    证据落 `docs/evidence/2026-11-XX-element-room-membership/`，并补齐 `output/ams-rooms-e2e-20261120/report.md` 第 3、4 节。

## 风险与对策

1. **`settled` 误报 `false`，整库一直「还没算完」**：库级水位从没追平（只靠按需 ensure，重启后进程内账本为空）或某库长期
   欠房间重算时会出现。真机 T029 记下 10 个样本的 `settled` / `settled_reason` 与 `/spatial/rooms?member_counts=1` 的
   `owed_dbnums`；只要出现「房间明明齐了却报 false」就停下回 spec 重定（候选：`settled` 只加注、不挡非空列表——画法
   FR-110 已经这样做了，剩下的是判法本身），不带病合并。
2. **`settled` 拖慢 p95**：生成根是树源逐级点查，欠账评估要读水位；选 PIPE 时要列出子树里的全部根（凭证是一次批量查）；
   先判后读（FR-013）以后，读边的时间也串在后面。T029 分项计时（含 PIPE 样本）；超过 FR-011 的 50 ms 就按生成根缓存
   判定结果。`settled` 内部的凭证与欠账已经并行，**不能**把 `settled` 与读边并行（实现审核改，原写「把三步与读边并行」）。
3. **已发出的 0.1.48 草稿**：新客户端对它只出注释（SC-004），不会画少；老客户端不调这条接口，不受影响。


## 2026-12-18 房间参照未核对时的行为

持久化每库待补算的目标和修订号。重启先恢复可见性限制，再由现有清扫器复核参照并按库重算。新修订覆盖旧修订，旧任务不可清除新欠账。
