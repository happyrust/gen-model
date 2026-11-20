# Tasks 045：构件的房间归属由 gen-model 回答

**Input**: `spec.md`、`plan.md`  
**仓库**：gen-model = `gen-model-element-rooms`（`work/element-rooms-endpoint`）；plant-ui = `plant-ui-element-rooms`
（`work/element-rooms-client-master`）。下文路径各自相对仓根。

标记：`[P]` = 可与同阶段其它 `[P]` 并行（不同文件、无依赖）；`[USn]` = 对应 spec 的用户故事。
测试任务先写、先红，再做对应实现（宪法 VI）。

## Phase 1：gen-model 服务端

### 回归（先红）

- [ ] T001 [P] [US5] `src/web_service/room_membership_api.rs`：`merge_keeps_two_rooms_sharing_a_room_num`——同房号两间房给两行。
  按 `room_num` 去重的现代码会红（FR-003）。
- [ ] T002 [P] [US5] `src/web_service/room_membership_api.rs`：`missing_strength_stays_null_and_sorts_weakest`——边上没有
  `inside_count` / `center_dist` 时答 `null`、排在有值的后面。记 0 的现代码会红（FR-008）。
- [ ] T003 [P] [US5] `src/web_service/room_membership_api.rs`：`unparsable_edge_row_fails_whole_request`——`mem://` 库放一条
  字段类型不对的 `room_relate`，整次 `Err` 且消息点名该记录（FR-010）。
- [ ] T004 [P] [US2] `src/web_service/room_membership_api.rs`：`settled_verdict` 纯函数表驱动测——生成根 无 / 判不了、凭证
  未覆盖 / 判不了、欠账 含本库 / 评估不出 / 不含，逐格对期望的 `settled` 与原因（FR-006）。
- [ ] T005 [P] [US1] `src/web_service/room_membership_api.rs`：答复序列化断言——`caliber` / `source` / `status` / `settled` /
  `memberships` 恒出现，`settled: null` 照写，`reason` / `settled_reason` 为空时不出现（FR-004、FR-005、FR-006）。
- [ ] T006 [P] [US1] `src/web_service/handlers.rs`：源码形状断言——`element_rooms` 不含 `StatusCode::CONFLICT`、调
  `rooms_availability()`；`room_membership_error` 不再产出 `updating`（FR-005）。
- （保留）分支已有的 `durable_edges_reach_every_room_of_direct_members` 与 SQL 形状测（`anc CONTAINS`、无 `pe_owner`、
  `array::flatten`）继续看住 FR-002 / FR-011。

### 实现

- [ ] T007 [US5] `src/web_service/room_membership_api.rs`：`Edge` / `RoomMembership` 强度与 `room` / `room_code` 改 `Option`；
  `read_edges_on` 去掉「缺就记 0」；任一行解不出整次失败（T002、T003 转绿）。
- [ ] T008 [US5] `src/web_service/room_membership_api.rs`：流程改为「读边 → 面板查房间 → 按房间 refno 归并」，未在册面板单列、
  `room = null`（T001 转绿）。
- [ ] T009 [US5] `src/web_service/room_membership_api.rs`、`src/web_service/handlers.rs`：房间名改用 `state.direct_tree` 的
  `ElementAttributes::name_of`（与 `/spatial/rooms` 同源，`spawn_blocking`）；删 `resident_room_names()` 与 `room_names_sql`；
  两种形态都经 `room_code_of` 算房间码（FR-009）。
- [ ] T010 [US2] `src/web_service/room_membership_api.rs`：`membership_settled`——`generation_root_of` →
  `model_coverage::generation_root_cache_current` → `room_recompute::owed_dbnums_in_scope`；判定在纯函数里，IO 在外层；
  根串格式与 `generation_roots_cache_current` 现有调用方一致（T004 转绿）。
- [ ] T011 [US2] `src/data_interface/room_read_through.rs`：读透形态的 `RoomNotReady` → `settled: false`、无生成根 →
  `settled: null`，交给答复，不再作为错误上抛（FR-006）。
- [ ] T012 [US1] `src/web_service/handlers.rs`：去掉 409 门；接 `rooms_availability()`；两种形态都取 `state.direct_tree`；组装
  `ElementRoomsReply`；核对 400 带包封、404 `not_found` 只在内存形态出现（T005、T006 转绿；FR-001、FR-007）。
- [ ] T013 [P] [US3] `docs/specs/web-service-api.md` §4.13.7、`changelog.md`：契约、口径、认旧后端（FR-012）。
- [ ] T014 门禁：`rustfmt` 改过的文件 → 定向 `cargo test`（`room_membership`、`room_read_through`、`spatial_rooms`）→ `cargo check`。

## Phase 2：plant-ui 客户端

### 回归（先红）

- [ ] T015 [P] [US3] `crates/plant-ui-app/src/model_update_api.rs`：404 / 405 且包体不是错误包封 → `code = route_missing`；带包封
  的 404 → `not_found`；`endpoint_missing()` 对两者的旧结果不变（FR-104）。
- [ ] T016 [P] [US3] `crates/plant-ui-app/src/data.rs`：`classify_element_rooms` 七种结果表驱动测——没有路由、没有 `caliber`、
  `status` 非 ready、`settled` false / null、带包封 `not_found`（含 refno 里带 `405` 的消息）、其它错误、成功（空列表 = 不在
  任何房间）；另加「一行解析不了 → 整次失败并点名」（FR-103、FR-105）。
- [ ] T017 [P] [US1] `crates/plant-ui-app/src/data.rs`：源码形状——`Req::ElementRooms` 分支只调 `face.element_rooms`、不含
  `require_mirror_feature`；`data_rs_reads_only_through_read_face` 的禁单加 `model_update_api::element_rooms(`、
  `plant_ui_data::room::element_rooms(`（FR-101、FR-102）。
- [ ] T018 [P] [US6] `crates/plant-ui-app/src/main.rs`：`accept_rooms_reply(primary, latest_seq, refno, seq)` 表驱动测（FR-106）。

### 实现

- [ ] T019 [US3] `crates/plant-ui-app/src/model_update_api.rs`：`route_missing`；`ElementRoomsReply`（全 `#[serde(default)]`）；
  `element_rooms` 返回类型化答复；`element_attributes` 的 `contains("405")` 改认 `route_missing`（T015 转绿）。
- [ ] T020 [US1] `crates/plant-ui-app/src/read_face/mod.rs`、`service.rs`、`store.rs`：`ReadFace::element_rooms`；Service 问接口，
  Store 走 `require_mirror_feature("房间")` + `plant_ui_data::room::element_rooms`；改写文件头里「房间只有库一条路」
  （FR-101、FR-102、FR-108）。
- [ ] T021 [US1] `crates/plant-ui-app/src/data.rs`：`Req::ElementRooms { refno, seq }` 走读面；分型纯函数；删 `eprintln!`；
  `require_mirror_feature` 改 `pub(crate)`（T016、T017 转绿）。
- [ ] T022 [P] [US2] `crates/plant-ui/src/vm.rs`、`crates/plant-ui/src/workbench/room.rs`、`crates/plant-ui/src/workbench/tree.rs`：
  `RoomVm::Pending(String)`；页签与「查看所属房间」子菜单画 Pending / Unavailable，都带「重试」。
- [ ] T023 [US6] `crates/plant-ui-app/src/main.rs`：`rooms_seq`；采纳判定；`RoomsOutcome` → `RoomVm`；Failed / Unavailable 写界面日志
  （T018 转绿；FR-105、FR-106、FR-107）。
- [ ] T024 [P] [US4] `crates/plant-ui-app/src/read_face/parity.rs`：加房间归属一项（两面比房间集合）。
- [ ] T025 [P] `docs/adr/0035-element-rooms-are-a-read-face-read.md`、`CHANGELOG.md`。
- [ ] T026 门禁：`rustfmt` → 定向 `cargo test -p plant-ui-app`、`cargo test -p plant-ui` → `cargo check`（native 与 wasm32）。

## Phase 3：真机（AMS rocksdb 站点，编译前先问）

- [ ] T027 [US3] 编网页包（`build-plant-ui-wasm.ps1`）→ `deploy-ui-pkg.ps1`；后端仍是 0.1.48 时跑界面测：页签只出注释、不少画（SC-004）。
- [ ] T028 编后端 release（`build-backend-release.ps1`，经 `with-build-lock.ps1 -Jobs 2`）→ `stack.ps1 down` → 备份
  `bin\aios-database.0.1.48.exe` → 换新 → `stack.ps1 up`。
- [ ] T029 [US1] `compare-rooms.ps1 -Label fix`：10/10 MATCH、p95 ≤ 50 ms（SC-001）。同时记下每个样本的 `settled` /
  `settled_reason`、`owed_dbnums` 与分项耗时；房间齐了却报 `false` 就停下回 spec（plan「风险与对策」第 1 条）。
- [ ] T030 [US1] 界面测（`ui-step.mjs`）：24384/23934 → R321 + R211，一次请求、无库连接（SC-003）。
- [ ] T031 [US2] 让一个生成根暂时「未安定」→ 查（`settled: false`）→ ensure → 再查（`true`），界面跟着变（SC-006）。
  做法先核实「子树删除会让账本挂起」，不成立就换办法，写进证据。
- [ ] T032 [US4] `plant-ui-app --read-face-parity`：房间归属两面一致。
- [ ] T033 证据落 `docs/evidence/2026-11-XX-element-room-membership/`；补齐 `output/ams-rooms-e2e-20261120/report.md` 第 3、4 节。

## Dependencies

- 每条实现等它的回归先红：T007 ← T002/T003，T008 ← T001，T010 ← T004，T012 ← T005/T006，T019 ← T015，
  T021 ← T016/T017，T023 ← T018。
- T008 在 T007 之后（同一条流程）；T009、T010 在 T008 之后；T012 在 T009–T011 之后。
- 客户端只依赖 plan 的「契约」节，Phase 2 可与 Phase 1 并行；T020 在 T019 之后，T021 在 T020 之后，T023 在 T021、T022 之后。
- T027 ← T026；T028 ← T014；T029–T033 ← T028。

## Notes

- 提交边界（每次提交自身可编译、测试全绿，回归与修复同一提交）：
  - gen-model：① T001–T003 + T007–T008（归并与可空）；② T009（房间名）；③ T004 + T010–T011（settled）；
    ④ T005–T006 + T012（处理器）；⑤ T013（文档）。
  - plant-ui：① T015 + T019（没有路由的判法）；② T016–T017 + T020–T021（读面与分型）；③ T018 + T022–T023（视图与序号）；
    ④ T024（对拍）；⑤ T025（ADR 与变更记录）。
- plant-ui 只提交自己的改动与 `web/public/pkg`，不提交镜像来的 `vendor/registry`。
- 不推送。plant-ui 并入 master、删工作树在验收后由用户点头再做。
- 真机 mem 站点不在默认清单里（端到端用落盘 rocksdb）；mem 形态由 T004、T011 等进程内测试看住，要开时单独问。
