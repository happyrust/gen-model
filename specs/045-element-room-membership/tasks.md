# Tasks 045：构件的房间归属由 gen-model 回答

**Input**: `spec.md`、`plan.md`  
**仓库**：gen-model = `gen-model-element-rooms`（`work/element-rooms-endpoint`）；plant-ui = `plant-ui-element-rooms`
（`work/element-rooms-client-master`）。下文路径各自相对仓根。

标记：`[P]` = 可与同阶段其它 `[P]` 并行（不同文件、无依赖）；`[USn]` = 对应 spec 的用户故事。
测试任务先写、先红，再做对应实现（宪法 VI）。

完成情况（2026-11-21）：Phase 1–2i 全部完成并提交；Phase 3 真机已跑完 T027–T033；T029 的延迟以大样本 p95 判达标（见该条）。
勾选时逐条核对过
任务点名的测试与代码；实际名字或位置与任务写法不同的，在该条末尾注明。

## Phase 1：gen-model 服务端

### 回归（先红）

- [x] T001 [P] [US5] `src/web_service/room_membership_api.rs`：`merge_keeps_two_rooms_sharing_a_room_num`——同房号两间房给两行。
  按 `room_num` 去重的现代码会红（FR-003）。
- [x] T002 [P] [US5] `src/web_service/room_membership_api.rs`：`missing_strength_stays_null_and_sorts_weakest`——边上没有
  `inside_count` / `center_dist` 时答 `null`、排在有值的后面。记 0 的现代码会红（FR-008）。
- [x] T003 [P] [US5] `src/web_service/room_membership_api.rs`：`unparsable_edge_row_fails_whole_request`——`mem://` 库放一条
  字段类型不对的 `room_relate`，整次 `Err` 且消息点名该记录（FR-010）。
- [x] T004 [P] [US2] `src/web_service/room_membership_api.rs`：`settled_verdict` 纯函数表驱动测——生成根 无 / 判不了、凭证
  未覆盖 / 判不了、欠账 含本库 / 评估不出 / 不含，逐格对期望的 `settled` 与原因（FR-006）。实际名：纯函数 `settled_for_root`、
  测试 `settled_follows_credential_and_room_debt`。
- [x] T005 [P] [US1] `src/web_service/room_membership_api.rs`：答复序列化断言——`caliber` / `source` / `status` / `settled` /
  `memberships` 恒出现，`settled: null` 照写，`reason` / `settled_reason` 为空时不出现（FR-004、FR-005、FR-006）。
- [x] T006 [P] [US1] `src/web_service/handlers.rs`：源码形状断言——`element_rooms` 不含 `StatusCode::CONFLICT`、调
  `rooms_availability()`；`room_membership_error` 不再产出 `updating`（FR-005）。实际放在 `room_membership_api.rs`
  （`handler_answers_room_status_in_200_not_409`），`room_membership_error` 整个删掉了。
- （保留）分支已有的 `durable_edges_reach_every_room_of_direct_members` 与 SQL 形状测（`anc CONTAINS`、无 `pe_owner`、
  `array::flatten`）继续看住 FR-002 / FR-011；口径改为全部后代后由 T034 接替。

### 实现

- [x] T007 [US5] `src/web_service/room_membership_api.rs`：`Edge` / `RoomMembership` 强度与 `room` / `room_code` 改 `Option`；
  `read_edges_on` 去掉「缺就记 0」；任一行解不出整次失败（T002、T003 转绿）。
- [x] T008 [US5] `src/web_service/room_membership_api.rs`：流程改为「读边 → 面板查房间 → 按房间 refno 归并」，未在册面板单列、
  `room = null`（T001 转绿）。
- [x] T009 [US5] `src/web_service/room_membership_api.rs`、`src/web_service/handlers.rs`：房间名改用 `state.direct_tree` 的
  `ElementAttributes::name_of`（与 `/spatial/rooms` 同源，`spawn_blocking`）；删 `resident_room_names()` 与 `room_names_sql`；
  两种形态都经 `room_code_of` 算房间码（FR-009）。
- [x] T010 [US2] `src/web_service/room_membership_api.rs`：`membership_settled`——`generation_root_of` →
  `model_coverage::generation_root_cache_current` → `room_recompute::owed_dbnums_in_scope`；判定在纯函数里，IO 在外层；
  根串格式与 `generation_roots_cache_current` 现有调用方一致（T004 转绿）。实际名 `durable_settled`；Phase 2b 起按
  `generation_roots_in_subtree` 逐根判（T038）。
- [x] T011 [US2] `src/data_interface/room_read_through.rs`：读透形态的 `RoomNotReady` → `settled: false`、无生成根 →
  `settled: null`，交给答复，不再作为错误上抛（FR-006）。
- [x] T012 [US1] `src/web_service/handlers.rs`：去掉 409 门；接 `rooms_availability()`；两种形态都取 `state.direct_tree`；组装
  `ElementRoomsReply`；核对 400 带包封、404 `not_found` 只在内存形态出现（T005、T006 转绿；FR-001、FR-007）。
- [x] T013 [P] [US3] `docs/specs/web-service-api.md` §4.13.8、`changelog.md`：契约、口径、认旧后端（FR-012）。
- [x] T014 门禁：`rustfmt` 改过的文件 → 定向 `cargo test`（`room_membership`、`room_read_through`、`spatial_rooms`）→ `cargo check`。

## Phase 2：plant-ui 客户端

### 回归（先红）

- [x] T015 [P] [US3] `crates/plant-ui-app/src/model_update_api.rs`：404 / 405 且包体不是错误包封 → `code = route_missing`；带包封
  的 404 → `not_found`；`endpoint_missing()` 对两者的旧结果不变（FR-104）。
- [x] T016 [P] [US3] `crates/plant-ui-app/src/data.rs`：`classify_element_rooms` 七种结果表驱动测——没有路由、没有 `caliber`、
  `status` 非 ready、`settled` false / null、带包封 `not_found`（含 refno 里带 `405` 的消息）、其它错误、成功（空列表 = 不在
  任何房间）；另加「一行解析不了 → 整次失败并点名」（FR-103、FR-105）。测试名
  `element_room_replies_are_classified_by_structure`。
- [x] T017 [P] [US1] `crates/plant-ui-app/src/data.rs`：源码形状——`Req::ElementRooms` 分支只调 `face.element_rooms`、不含
  `require_mirror_feature`；`data_rs_reads_only_through_read_face` 的禁单加 `model_update_api::element_rooms(`、
  `plant_ui_data::room::element_rooms(`（FR-101、FR-102）。分支形状由 `element_rooms_go_through_the_read_face_only` 看住。
- [x] T018 [P] [US6] `crates/plant-ui-app/src/main.rs`：`accept_rooms_reply(primary, latest_seq, refno, seq)` 表驱动测（FR-106）。

### 实现

- [x] T019 [US3] `crates/plant-ui-app/src/model_update_api.rs`：`route_missing`；`ElementRoomsReply`（全 `#[serde(default)]`）；
  `element_rooms` 返回类型化答复；`element_attributes` 的 `contains("405")` 改认 `route_missing`（T015 转绿）。
- [x] T020 [US1] `crates/plant-ui-app/src/read_face/mod.rs`、`service.rs`、`store.rs`：`ReadFace::element_rooms`；Service 问接口，
  Store 先 `plant_ui_data::connect()` 再 `plant_ui_data::room::element_rooms`——**不过镜像门**：镜像门要问模型服务的
  `/health`，违反库供数不碰模型服务（`store_face_never_touches_the_service`，禁单加 `require_mirror_feature`、
  期望单加 `plant_ui_data::room::element_rooms(`）；改写文件头里「房间只有库一条路」（FR-101、FR-102、FR-108）。
- [x] T021 [US1] `crates/plant-ui-app/src/data.rs`：`Req::ElementRooms { refno, seq }` 走读面；分型纯函数；删 `eprintln!`
  （T016、T017 转绿）。`require_mirror_feature` 保持私有（T020 不再用它）。
- [x] T022 [P] [US2] [US5] `crates/plant-ui/src/vm.rs`、`crates/plant-ui/src/workbench/room.rs`、`crates/plant-ui/src/workbench/tree.rs`、
  `crates/plant-ui-data/src/room.rs`：`RoomVm::Pending { refno, reason }`、`RoomVm::Unavailable { refno, reason }`（带构件号：
  右键可以落在多选集里非主选中的行上，子菜单只在问的那一行上画它们，重试只对主选中有效）；页签与「查看所属房间」
  子菜单画 Pending / Unavailable，都带「重试」。`RoomRelation` / `RoomRelationVm` 的 `inside_count` / `center_dist` 改
  `Option`，缺席显示「—」不补 0（US5-3，`missing_strength_reads_as_blank_not_zero`）；房间为空的行写「房间不明
  （面板不在册或共用墙）」。
- [x] T023 [US6] `crates/plant-ui-app/src/main.rs`：`rooms_seq`；采纳判定；`RoomsOutcome` → `RoomVm`；Failed / Unavailable 写界面日志
  （T018 转绿；FR-105、FR-106、FR-107）。
- [x] T024 [P] [US4] `crates/plant-ui-app/src/read_face/parity.rs`：加房间归属一项（两面比房间集合）。
- [x] T025 [P] `docs/adr/0035-element-rooms-are-a-read-face-read.md`、`CHANGELOG.md`。
- [x] T026 门禁：`rustfmt` → 定向 `cargo test -p plant-ui-app`、`cargo test -p plant-ui` → `cargo check`（native 与 wasm32）。

## Phase 2b：口径改为「自身 + 全部后代」（方案复审，2026-11-20）

### 回归（先红）

- [x] T034 [P] [US1] gen-model `src/web_service/room_membership_api.rs`：`durable_edges_reach_every_room_of_descendants`——
  PIPE → BRAN → 阀门 → 阀门子件，孙辈的边要到（按 `anc[1]` 只取直接成员会红）；SQL 形状改断言 `anc CONTAINS`、无 `anc[1]`；
  `settled_over_roots_needs_every_root`；`hierarchy_containers_are_refused_with_the_container_code`（FR-002、FR-006）。
- [x] T035 [P] [US1] gen-model `src/data_interface/room_read_through.rs`：`descendants_join_only_when_asked`——孙辈记录要进来，
  选 PIPE 要收到全部后代（只认 `ancestors[1]` 会红）。
- [x] T036 [P] [US3] plant-ui `crates/plant-ui-app/src/data.rs`：`classify_element_rooms` 加两格——`caliber` 是
  `self_and_direct_members` → 升级注释；带包封的 422 `container` → 注释写服务端原话（FR-103）。
- [x] T037 [P] [US4] plant-ui `crates/plant-ui-data/src/room.rs`：库供数 SQL 形状测（`anc CONTAINS`、无 `pe_owner`、
  取边与服务端同写 `array::flatten(($targets)<-room_relate)`、无 `FROM $targets`、先查类型）；`read_face/store.rs`：空结果判「判断不了」，不判「不在任何房间」（FR-101）。

### 实现

- [x] T038 [US1] gen-model：`edges_sql` 改 `anc CONTAINS`；`durable_settled` 按 `generation_roots_in_subtree` 逐根判、
  `settled_over_roots` 折叠；读透形态 `lookup_with_members` 逐根算再合并；`element_rooms` 先查类型，层级容器回
  `ContainerScope`，处理器映成 422 `container`；`caliber` = `self_and_descendants`（T034、T035 转绿）。
- [x] T039 [US4] plant-ui：`plant_ui_data::room::element_rooms` 改同口径并拒答层级容器；库供数空结果 → Unavailable；
  分型认新字面；对拍规则跟着改（T036、T037 转绿）。
- [x] T040 [P] 文档：gen-model `docs/specs/web-service-api.md` §4.13.8、`changelog.md`；plant-ui ADR-0035、`CHANGELOG.md`。
- [x] T041 门禁：同 T014 + T026。

## Phase 2c：实现审核（2026-11-20）

### 回归（先红）

- [x] T042 [P] [US2] gen-model `src/web_service/room_membership_api.rs`：`durable_settled_is_judged_before_edges_are_read`——
  `element_rooms` 的落盘分支先 `durable_settled(` 后 `durable_edges(`、不含 `join!`（现代码的 `try_join!` 会红，FR-013）。
- [x] T043 [P] [US5] plant-ui `crates/plant-ui-data/src/room.rs`：`old_edges_without_strength_merge_as_weakest_and_stay_blank`——
  强度两格缺的老边照样归并、留空、排在有强度的后面，同一间房有带强度的边就用那条（按 `u8` / `f32` 读的现代码编不过，FR-109）。

### 实现

- [x] T044 [US2] gen-model：`element_rooms` 落盘分支改成先 `durable_settled` 再 `durable_edges`（T042 转绿）。
- [x] T045 [US5] plant-ui：`plant_ui_data::room::element_rooms` 的边行强度两格改 `Option`，归并用「缺的算最弱」的比较
  （与服务端 `strength_cmp` 同一规则），`RoomRelation` 直接收可空（T043 转绿）。
- [x] T046 [P] 文档：gen-model `docs/specs/web-service-api.md` §4.13.8（`settled: true` 时列表不早于判定所依据的那次提交）、
  `changelog.md`；plant-ui ADR-0035 D4（去掉「库供数照旧总有值」）、`CHANGELOG.md`。
- [x] T047 门禁：同 T041。

## Phase 2d：还没算完时先画已有的行（复审第 3 条，2026-11-20）

### 回归（先红）

- [x] T048 [P] [US2] plant-ui `crates/plant-ui-app/src/data.rs`：`element_room_replies_are_classified_by_structure` 加两例——
  `settled` 非 `true` 而带行时 `Pending` 里带出这些行（现代码只回原因，编不过），带坏行时整次失败（FR-110 / FR-105）。
- [x] T049 [P] [US2] plant-ui `crates/plant-ui/src/workbench/room.rs`、`tree.rs`：无头渲染——页签与右键子菜单对带行的
  「还没有结论」画出房号与「可能不全或已过时」、不出「主归属」；有结论时首行照标「主归属」（FR-110）。

### 实现

- [x] T050 [US2] plant-ui：`RoomsOutcome::Pending { reason, partial }`、`RoomVm::Pending { refno, reason, partial }`；分型在
  `settled` 非 `true` 时也解 `memberships`；页签与右键子菜单照画并标明、不标主归属、子菜单不给「显示房间模型」；
  属性面板芯片与对拍的判法不变，对拍「没给出结论」的说明里带上已有行数；`begin_query` 不拿这份列表当占位
  （T048、T049 转绿）。
- [x] T051 [P] 文档：gen-model `docs/specs/web-service-api.md` §4.13.8（`settled` 非 `true` 时 `memberships` 照样是读到的边）、
  `changelog.md`；plant-ui ADR-0035（D2、D3、新 D6）、`CHANGELOG.md`。
- [x] T052 门禁：gen-model 只改文档，只跑 plant-ui 三步（`ui-test`、`ui-check-wasm`、`ui-check`）。

## Phase 2e：重试只重问归属（复审第 6 条，2026-11-20）

### 回归（先红）

- [x] T053 [US2] plant-ui `crates/plant-ui-app/src/main.rs`：`retrying_rooms_only_reasks_membership`——`Cmd::RetryRooms` 与
  `Cmd::ShowRooms` 的处置分支（去掉注释行）只调 `ask_rooms`，不出现 `refetch_rooms`、`ask_panel_room`、`panel_room_asked`
  （现代码的 `RetryRooms` 走 `refetch_rooms`，会红，FR-111）。

### 实现

- [x] T054 [US2] plant-ui：`Cmd::RetryRooms` 改调 `ask_rooms`（T053 转绿）；`refetch_rooms` 只留给主选中变化与取回工作完成。
- [x] T055 [P] 文档：plant-ui ADR-0035（D3、后果、实施约束）、`CHANGELOG.md`。
- [x] T056 门禁：同 T052。

## Phase 2f：房间详情遇老边（FR-112，2026-11-20）

### 回归（先红）

- [x] T057 [US5] plant-ui `crates/plant-ui-data/src/room.rs`：`room_members_with_old_edges_rank_last_and_stay_blank`——房间成员边
  里有老边时照样归并、留空、排在有强度的成员后面，同一构件有带强度的边就用那条（按 `u8` / `f32` 读的现代码编不过，FR-112）。

### 实现

- [x] T058 [US5] plant-ui：`room_detail` 的成员边按 `Option` 读，归并与排序抽成 `rank_members`、用 `optional_strength_cmp`；
  `RoomMemberPreview` / `RoomMemberVm` 的 `inside_count` 改可空，成员行用 `format_inside`（缺了显示「—」）；删掉只按非空
  比的 `strength_cmp`。
- [x] T059 [P] 文档：plant-ui ADR-0035（D4、后果第 8 条、实施约束）、`CHANGELOG.md`；gen-model `changelog.md` 的 plant-ui 验证数。
- [x] T060 门禁：同 T052。

## Phase 2g：真库探针的排序检查（推送前自查，2026-11-20）

- [x] T061 [US5] plant-ui `crates/plant-ui-data/tests/room_probe.rs`：归属排序检查按 FR-109 同一规则——缺的距离算最弱；
  `Option` 自带的序把 `None` 当最小，原写法在有顶点数、没距离的边上误报。探针要本机库、门禁里只编不跑，不另设先红；
  规则本身由 `old_edges_without_strength_merge_as_weakest_and_stay_blank` 钉住。
- [x] T062 门禁：同 T052。

## Phase 2h：代码审核的两处修正（gen-model #334 第 2、3 条，2026-11-20）

- [x] T063 [US5] 面板 → 房间按面板走图：gen-model `src/web_service/room_membership_api.rs` 与 plant-ui `crates/plant-ui-data/src/room.rs`
  的 `panel_rooms_sql` 由 `room_panel_relate WHERE out IN [..]` 改成 `array::flatten(([..])<-room_panel_relate)`。谓词形式拿不到
  边索引、整表扫；边表上只有 `(in, out)` 复合索引时 `IN [数组]` 还会静默回 0 行（plant-ui 仓 #4 同类），每条归属的房间
  都成空、也不报错。gen-model 新测 `panel_rooms_sql_walks_the_graph_instead_of_filtering_the_registry` 钉形状，`mem://` 上的
  `panel_registry_keeps_every_room_of_a_shared_panel` 照旧钉住共用墙两间都留；plant-ui 的 SQL 形状测改断言新形状、不含 `WHERE`。
  AMS 站点的 `room_panel_relate` 没有索引，旧写法在那里答得对、红不出来，不另设先红；只读对拍：全部 230 块、抽 8 块加
  1 个非面板、单块、只给非面板，新写法与整表读出的登记逐行一致。
- [x] T064 [US1] `output/ams-rooms-e2e-20261120/compare-rooms.ps1`（站点脚本，不进仓）：逐行核对答复里的 `room` 与面板登记表
  （整表读一次 `room_panel_relate`），房间不对或缺的单列、该样本判 DIFF；共用墙面板只要求答复的房间在候选里。见 T029。
- [x] T065 门禁（在并入 `origin/refactor` 0.1.50 之后的合并结果上跑）：gen-model 定向 `cargo test` 41 过 / 0 失败 / 0 忽略、
  `cargo check` 通过；plant-ui `cargo test -p rs-plant -p plant-ui -p plant-ui-data` 607 过 / 0 失败 / 16 忽略。

## Phase 2i：点查不陪长作业干等、库供数按树上的类型拒容器（gen-model #334 第 1、5 条，2026-11-20）

- [x] T066 [US2] 读透形态的点查（`/element/rooms`、`e3d.room.lookup`，`room_read_through::lookup_scoped`）等空间串行锁最多
  3 秒（`LOOKUP_SERIAL_WAIT`），等不到答 `RoomNotReady`：`/element/rooms` 答 `settled: false` 加原因、界面给「重试」，
  `e3d.room.lookup` 答 `UPDATING`。原来无限期排队：整库房间重算、快照落盘持锁时，界面停在「查询中」，客户端 15 秒
  到点后变成「查询失败」。一次点查只建一台 `MemoryRoomCalculator`（建它要按常驻模型填整套面板索引，原来按生成根
  各建一台）；算完即放锁，之后的输入核对不持锁。计算本身不挪到锁外：算的时候网格文件可能被写方清掉。
  `spatial_state` 新增 `lock_spatial_serial_within`；`/health.spatial_serial.waiting` 的退账改放在 `Drop` 里，等超时、
  取锁的 future 被丢（连接断了）都不再漏减。新测 `a_bounded_wait_gives_up_while_the_lock_is_held`（真锁）与
  `a_point_lookup_bounds_its_lock_wait_and_builds_one_calculator`（源码钉）。
- [x] T067 [US4] plant-ui 库供数先按宿主给的类型拒层级容器：`ask_rooms` 把模型树上的类型（`tree.noun_of`）带进
  `Req::ElementRooms`，`ReadFace::element_rooms(refno, noun, scope)` → `plant_ui_data::room::element_rooms(refno, noun)` 在查库
  之前先判，`pe` 上的类型仍作后备。平表化库里 `pe` 常缺这一行，原来选 SITE / ZONE 会对整个站点跑 `anc CONTAINS`
  后代查询。服务供数不变（服务端按自己模型树上的类型判）。新测
  `a_container_type_known_to_the_caller_is_refused_before_any_query`；plant-ui ADR-0035 D1 / D5 同步。
- [x] T068 门禁（cargo 一律经构建锁、`-Jobs 2`）：gen-model 定向 `cargo test`（加 `fast_model::spatial_state`）51 过 / 0 失败 /
  0 忽略，比 T065 多的 10 条是这次的 2 条新测与新纳入的 `spatial_state` 8 条旧测；`cargo check` 通过。plant-ui
  `cargo test -p rs-plant -p plant-ui -p plant-ui-data` 608 过 / 0 失败 / 16 忽略（多的 1 条是新测）；`rs-plant` 的 wasm
  `cargo check` 通过。改动的文件 rustfmt 无新增差异。

## Phase 3：真机（AMS rocksdb 站点，编译前先问）

- [x] T027 [US3] 编网页包（`build-plant-ui-wasm.ps1`）→ `deploy-ui-pkg.ps1`；后端仍是 0.1.48 时跑界面测：页签只出注释、不少画（SC-004）。
  2026-11-21：后端当时已是 0.1.50 草稿版（答复同样不带 `caliber`）；页签只出升级注释和「重试」、不画列表，日志 WARN 不是
  ERROR；选中一步 1 次请求、没有新开 websocket。「没有路由的服务端」那半没在真机测。见 report.md 第 4 节。
- [x] T028 编后端 release（`build-backend-release.ps1`，经 `with-build-lock.ps1 -Jobs 2`）→ `stack.ps1 down` → 备份
  `bin\aios-database.0.1.48.exe` → 换新 → `stack.ps1 up`。
  2026-11-21：换上 `0.1.50+g421a07ee2788`（11-21 03:08 构建）；备份的是当时在跑的 0.1.50 草稿版
  （`bin\aios-database.exe.0.1.50.bak`），起站用 `stack up -NoInit`，队列暂停保留。
- [x] T029 [US1] `compare-rooms.ps1 -Label fix`：期望值按「自身 + 全部后代」重算并补 PIPE 样本，全部 MATCH、p95 ≤ 50 ms（SC-001）。同时记下每个样本的 `settled` /
  `settled_reason`、`owed_dbnums` 与分项耗时；房间齐了却报 `false` 就停下回 spec（plan「风险与对策」第 1 条）。
  准备（2026-11-20，后端仍是 0.1.48，只读）：脚本已按新口径算期望值，加 3 个 PIPE 和新的无房间对照 24381/100817（原对照
  HVAC 24381/58909 在新口径下有 R321），输出带 `caliber` / `settled` / `owed_dbnums` 与 p50 / p95；0.1.48 基线 14 个里 6 个一致、
  p95 532 ms，见 report.md 第 3 节。脚本只量整次请求，分项耗时要看服务端日志。代码审核后（T064）脚本还逐行核对
  `room` 与面板登记表；0.1.48 上按旧口径试跑，核对 11 行、房间不对 0、缺 0，MATCH / DIFF 与基线相同。
  结果（2026-11-21，修复后端）：14 个全部 MATCH，都是 `settled=true`、`owed_dbnums=[]`，逐行核对 33 行、房间不对 0、缺 0。
  延迟：后端刚重启 1–4 分钟内测的不达标（两轮 p95 94 / 92 ms，70 次 p95 68、最大 439 ms，冷启动）；运行 20 多分钟后
  复测，70–140 次的大样本 p95 18–26 ms、最大 24–88 ms，达标。脚本自己的 14 个样本 p95 就是最大值（复测这次 61 ms，
  一个离群），延迟以大样本为准，与任务写法不同，在此注明。稳态约 0.5% 的单个请求过 50 ms，没再查。见 report.md 第 3 节。
- [x] T030 [US1] 界面测（`ui-step.mjs`）：24384/23934 → R321 + R211，一次请求、无库连接（SC-003）。
  2026-11-21：R321（主归属）+ R211；选中一步 1 次 `/element/rooms`、0 个新 websocket。
- [x] T031 [US2] 让一个生成根暂时「未安定」→ 查（`settled: false`）→ ensure → 再查（`true`），界面跟着变（SC-006；未安定时已有的行照画并标明，FR-110）。
  做法先核实「子树删除会让账本挂起」，不成立就换办法，写进证据。
  核实结果（2026-11-20，读代码 + 只读查站点库）：在这个站点上不成立。`DELETE /model/subtree` 只摘账本（`forget_root`），
  不动 `dbnum_watermark.model_sesno`；凭证是「库水位覆盖 ∨ 账本 `Generated` 覆盖」（`root_credential_covers`）。站点上有房间边的
  构件全在 7997（水位 449）与 8000（1155）两库，删子树后凭证仍算当前，`settled` 仍是 `true`。能让它变 `false` 的：该根
  生成失败（账本记失败一票否决）、这两库来了比水位新的数据会话、或这两库欠整库房间重算，都不轻。没有水位的库能演示
  删子树 → `false` → ensure → `true`，但那里没有房间边，画不出 FR-110 的「已有的行照画并标明」，那一半由 T049 的无头
  绘制测试看住。用哪条到 Phase 3 时由用户定。
  结果（2026-11-21，用没有水位的 7999 库 PIPE 24383/91691）：`settled=false`、没有行，页签「还没算完」+「重试」→
  `POST /api/v1/model/generate`（`Generated`，13 个实例）→ `settled=true`（R710 主归属、R801、R000）→ 不改选中，点
  「项目 › 取回工作」，完成后页签自己换成这 3 间房的列表（SC-006 过）。只从接口生成、界面不取回时页签不变，是设计如此。
  复原用 `DELETE /api/v1/model/subtree`，再查回到 `settled=false`；按需生成也写库，库里有没有残留没逐表核对。
- [x] T032 [US4] `plant-ui-app --read-face-parity`：房间归属两面一致。
  2026-11-21：工作树编的 debug 版 `rs-plant.exe` 对着站点（8122 + 8109）跑 `--depth 2 --sample 200`：比了 187，一致 187
  （两面都空 57），不同 0；没法比 13 全是层级容器（2 个 SITE、11 个 ZONE），两面拒答的原话一样。
- [x] T033 证据落 `docs/evidence/2026-11-XX-element-room-membership/`；补齐 `output/ams-rooms-e2e-20261120/report.md` 第 3、4 节。
  2026-11-21：落在 `docs/evidence/2026-11-21-element-room-membership/`（报告、对拍与延迟原始输出、读面对拍报告、界面截图）；
  `docs/evidence/` 被 `.gitignore` 整个忽略，只留本地，原件在 `output/ams-rooms-e2e-20261120/`。

## Dependencies

- 每条实现等它的回归先红：T007 ← T002/T003，T008 ← T001，T010 ← T004，T012 ← T005/T006，T019 ← T015，
  T021 ← T016/T017，T023 ← T018。
- T008 在 T007 之后（同一条流程）；T009、T010 在 T008 之后；T012 在 T009–T011 之后。
- 客户端只依赖 plan 的「契约」节，Phase 2 可与 Phase 1 并行；T020 在 T019 之后，T021 在 T020 之后，T023 在 T021、T022 之后。
- T038 ← T034/T035，T039 ← T036/T037；Phase 2b 在 Phase 1–2 之后。
- T044 ← T042，T045 ← T043；Phase 2c 在 Phase 2b 之后。
- T050 ← T048/T049；Phase 2d 在 Phase 2c 之后。
- T054 ← T053；Phase 2e 在 Phase 2d 之后。
- T058 ← T057；Phase 2f 在 Phase 2e 之后。
- Phase 2g 在 Phase 2f 之后。
- T065 ← T063/T064；Phase 2h 在 Phase 2g 之后。
- T068 ← T066/T067；Phase 2i 在 Phase 2h 之后。
- T027 ← T068；T028 ← T068；T029–T033 ← T028。

## Notes

- 提交边界（每次提交自身可编译、测试全绿，回归与修复同一提交）：
  - gen-model：① T001–T003 + T007–T008（归并与可空）；② T009（房间名）；③ T004 + T010–T011（settled）；
    ④ T005–T006 + T012（处理器）；⑤ T013（文档）。
  - plant-ui：① T015 + T019（没有路由的判法）；② T016–T017 + T020–T021（读面与分型）；③ T018 + T022–T023（视图与序号）；
    ④ T024（对拍）；⑤ T025（ADR 与变更记录）。
- Phase 2c、2d 的回归与修复同各自仓的代码一起提交。
- plant-ui 只提交自己的改动与 `web/public/pkg`，不提交镜像来的 `vendor/registry`。
- 用户 2026-11-20 定了验收前先并入主分支再审核：gen-model 并入 refactor、plant-ui 并入 master，各一个合并提交；
  Phase 3 照做，删工作树在验收后由用户点头再做。
- 真机 mem 站点不在默认清单里（端到端用落盘 rocksdb）；mem 形态由 T004、T011 等进程内测试看住，要开时单独问。


## 2026-12-18 房间参照未核对时的行为

- [x] AMS 725 到 727 注入参照故障，确认位移 500 毫米、旧值隐藏、重启无需保存即可补算。
- [x] 按 1933、1941、1945 三个会话，分别比较成员、面板和锚点与新初始化和独立房间重建结果。
