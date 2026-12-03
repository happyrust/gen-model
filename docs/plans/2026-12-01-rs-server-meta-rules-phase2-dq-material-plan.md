# rs-server 电气专业大宗材料属性映射表入库与管理计划（第二阶段）

将 `rs-server` 静态文件 `resource/电气专业大宗材料属性对应关系表.xls` 迁入第一阶段建成的 `RuleSet`、`RuleSnapshot`、SurrealDB 事务仓储与 `deploy-dash` 多站点管理体系。第二阶段交付完成后，电气 `BRAN` 与电气支吊架的在线发布和预览全面经由不可变内存快照读取大宗材料映射，支持站点级增删改、两步 Excel 导入、实时热更新、版本回滚与跨站点规则包复制。

本计划按依赖顺序拆分为 5 个独立可验证单元，依次为 `P2-PR-1`、`P2-PR-2`、`P2-PR-3`、`P2-PR-4` 与 `P2-PR-5`。所有改造遵循零新增 Rust 依赖约束，沿用 `schema = 1` 增量字段兼容性原则。

## 一、源表实证基线与切流范围

### 1.1 源表数据特征

源文件为 `d:/work/plant-code/old/rs-server/resource/电气专业大宗材料属性对应关系表.xls`（292,864 字节，OLE2 二进制 `.xls` 格式），仅含单个工作表 `电气专业大宗材料属性对应关系表`。表结构共 9 列，包含 `元件等级名称`、`标准号`、`物项代码`、`名称`、`DESIGNATION`、`单位`、`UNIT`、`数量` 与 `质保等级`。

- 有效数据共 1,485 行，归属于 728 个不重复的 `元件等级名称` 键，其中 586 个键对应 2 至 4 行材料，组内行序决定首行物项编码选取及清单输出顺序。
- `元件等级名称` 空值为 0 行；`物项代码` 空值有 37 行，由此引发 17 组同键下的空代码多行条目；非空 `(元件等级名称, 物项代码)` 重复为 0 组。
- `标准号` 列包含 982 个数值单元格、461 个文本单元格与 42 个空单元格；`数量` 列包含 669 个整数单元格与 816 个 PML 表达式文本（例如 `RPRO TLEN /450`、`before(string(RPRO TLEN / 1000),'mm')`、`RPRO NCG`）；`UNIT` 列 1,485 行均非空。
- 线上 `aios_core::material::dq::DqMaterial` 读取前 8 列对应的语义字段，不使用 `UNIT` 列。数据库建模保留可选 `unit_en` 字段供面板展示与整包导出，快照投影保持 8 字段完全兼容。

### 1.2 在线读取点与停用边界

- 在线读盘入口共 3 处，分别是 `src/datacenter/dq.rs` 的 `get_dq_bran_data_to_data_center`、`src/datacenter/dq.rs` 的 `get_dq_support_data_to_data_center`，以及 `src/metadata_web/preview.rs` 的 `RealPayloadBuilder`（电气 `BRAN` 分支）。3 处调用均已持有 `RuleStore` 与 `rule_store.snapshot()`。
- 下游 `src/datacenter/dq_bran.rs` 与 `src/datacenter/dq_fixing.rs` 均通过 `&HashMap<String, Vec<DqMaterial>>` 借用传参，切流时无需修改下游函数签名。
- `src/mysql/material.rs` 已在 `src/mysql/mod.rs` 中注释禁用，不纳入在线路径；`dq::dq_material_map()` 与 `dq::read_dq_material_excel()` 保留用于离线基线对照测试及冷启动/升级回填。

## 二、核心架构与并发升级不变量

### 2.1 领域模型与 SurrealDB 表结构

- 在 `src/meta_rules/model.rs` 新增 `DqMaterialRule`，包含规则库内稳定主键 `item_id`、键字段 `catr_name`、属性字段 `stander_num`/`code`/`name`/`desc`/`unit`/`unit_en`/`count`/`level`，以及 `sort_order` 与 `enabled`。使用独立 `item_id` 规避 37 行空 `code` 导致联合唯一键失败的问题。
- 在 `src/meta_rules/repo.rs` 新增第 7 张 `SCHEMAFULL` 表 `meta_dq_material`，声明 `(rule_set_id, item_id)` 唯一索引与 `(rule_set_id, catr_name)` 查询索引。整包写入、删除与回滚继续包裹在单一 `BEGIN TRANSACTION; ... COMMIT TRANSACTION;` 事务内。
- `RuleSnapshot` 内部新增 `dq_material_map: HashMap<String, Vec<aios_core::material::dq::DqMaterial>>`。`RuleSnapshot::compile` 仅收录 `enabled == true` 且 `catr_name` 非空的条目，按 `sort_order` 升序排列后构造成与历史 `HashMap<String, Vec<DqMaterial>>` 完全一致的映射表，并计算进 `checksum_sha256`。

### 2.2 空表拦截与存量站点升级回填

- 提供 `RuleSnapshot::require_dq_material_map(&self) -> anyhow::Result<&HashMap<String, Vec<DqMaterial>>>`。当活跃快照的 `dq_material_map` 为空时直接返回错误，保持原链路“材料表缺失或为空时宁可整次报错也不悄悄发空编码”的行为。
- 在 `RuleSetMeta` 与 `meta_rule_set` 表新增增量字段 `dq_material_seeded`（默认 `false`）。
- 空库冷启动阶段同时导入密码本、公称直径与电气大宗材料并置 `dq_material_seeded = true`。针对第一阶段已落库的存量站点，若启动时检测到活跃绑定规则库 `dq_material_seeded == false` 且 `meta_dq_material` 行数为 0，则从 `resource/电气专业大宗材料属性对应关系表.xls` 一次性回填并生成修订记录 `bootstrap_dq_material`，同时将 `dq_material_seeded` 置为 `true`。后续无论人工删改或清空材料条目，重启均严格以数据库为准，不再重复引导。

### 2.3 导入格式与合并策略

- `import_dq_material_bytes(&[u8])` 同时支持 `.xls`（OLE2 `d0 cf 11 e0`）与 `.xlsx`（ZIP `50 4b`），基于现有 `calamine = "0.31.0"` 与 `RangeDeserializerBuilder` 解析，保证数值转文本与空值规则同原代码逐字节一致。
- `ImportStrategy::Replace` 全量替换目标规则库的 `dq_materials`；`ImportStrategy::Merge` 按 `catr_name` 组为单位替换（上传文件中出现过的 `catr_name` 全量以其新行序替换旧组，未出现的 `catr_name` 保留），确保一对多材料清单元件不会发生组内残留或错位。
- 两步导入报告复用的 `ImportPreviewReport` 新增增量统计字段 `dq_material_count`、`dq_empty_code_count` 与 `dq_expr_count_rows`（均带 `#[serde(default)]`）。

---

## 三、分阶段实现计划（5 个 PR）

### P2-PR-1：`rs-server` 电气材料领域模型、导入器与零差异快照编译

**依赖** 无（基于第一阶段提交 `fa41b80`）。

**涉及文件**

- 修改 `d:/work/plant-code/old/rs-server/src/meta_rules/model.rs`
- 修改 `d:/work/plant-code/old/rs-server/src/meta_rules/snapshot.rs`
- 修改 `d:/work/plant-code/old/rs-server/src/meta_rules/importer.rs`
- 修改 `d:/work/plant-code/old/rs-server/src/meta_rules/parity_tests.rs`

**实施内容**

1. 在 `model.rs` 定义 `DqMaterialRule`、`DqMaterialListReply`、`UpsertDqMaterialInput`，在 `RuleSetMeta` 增量添加 `dq_material_seeded: bool`，在 `RuleBundle` 增量添加 `dq_materials: Vec<DqMaterialRule>`，在 `RuleSetSummary` 添加 `dq_material_count: usize`，在 `ImportPreviewReport` 添加 `dq_material_count`/`dq_empty_code_count`/`dq_expr_count_rows`。
2. 在 `snapshot.rs` 实现 `compile` 对 `dq_materials` 的排序、过滤与 `HashMap<String, Vec<DqMaterial>>` 投影，补充 `dq_material_map()`、`require_dq_material_map()` 与只读 `list_dq_materials` 支撑字段，并让 `checksum_sha256` 纳入规范化的 `dq_materials` 序列。
3. 在 `importer.rs` 实现 `import_dq_material_bytes(&[u8])`，按魔数分支读取 `.xls` 或 `.xlsx`，提取含 `UNIT` 在内的 9 列数据（兼容缺少 `UNIT` 列的工作簿），生成确定性 `item_id`（例如基于组内序号与键生成无碰撞稳定标识），统计空 `code` 与表达式 `count` 告警。
4. 在 `parity_tests.rs` 新增黄金对拍用例，校验真实 `resource/电气专业大宗材料属性对应关系表.xls` 经 `import_dq_material_bytes` 与 `RuleSnapshot::compile` 后的 728 键、1,485 行及 `code`/`weight_list`/`material_list` 投影输出与原 `dq::read_dq_material_excel()` 完全零差异，同时测试禁用条目、空表 `require_dq_material_map()` 报错、`.xlsx` 导入及兼容反序列化无 `dq_materials` 的旧版 `RuleBundle` JSON。

**自动化单元测试**

- 运行 `cargo test --manifest-path d:/work/plant-code/old/rs-server/Cargo.toml --bin rs-server "meta_rules::"`，确认全部用例通过（含 `1,485` 行全字段零差异断言）。

**实机验证**

- 在 `rs-server` 目录使用真实 `.xls` 字节流运行 `parity_tests`，核对输出汇总与既有 `EQUI`/`BRAN` 对拍无回退。

---

### P2-PR-2：SurrealDB 第 7 张表事务仓储、平滑升级回填与 3 处在线切流

**依赖** `P2-PR-1`。

**涉及文件**

- 修改 `d:/work/plant-code/old/rs-server/src/meta_rules/repo.rs`
- 修改 `d:/work/plant-code/old/rs-server/src/meta_rules/store.rs`
- 修改 `d:/work/plant-code/old/rs-server/src/datacenter/dq.rs`
- 修改 `d:/work/plant-code/old/rs-server/src/metadata_web/preview.rs`
- 修改 `d:/work/plant-code/old/rs-server/src/metadata_web/tests.rs`

**实施内容**

1. 在 `repo.rs` 的 `SCHEMA_SQL` 补充 `meta_rule_set.dq_material_seeded` 字段与 `meta_dq_material` 表及双索引，将 `load_bundle`、`save_bundle`（含分批事务写入 1,485 行，校验 SurrealDB 单事务负载上限）、`delete_rule_set` 与 `count_rule_set_items` 全面扩展至第 7 张表，并保持 `MemoryRuleRepository` 同步语义。
2. 在 `store.rs` 实现以下能力。
   - 冷启动及测试内存构造函数 `bootstrap` / `from_local_resources_in_memory` 同时加载 `resource/电气专业大宗材料属性对应关系表.xls`。
   - 新增升级一次性回填逻辑 `backfill_dq_material_if_needed`，在检测到已绑定规则库 `dq_material_seeded == false` 且 `meta_dq_material` 计数为 0 时原子补入材料表并置位，后续重启严格数据库优先。
   - 实现 `list_dq_materials`（支持按 `catrName`/`code`/`name`/`desc`/`level` 大小写不敏感检索与分页）、`upsert_dq_material`、`delete_dq_material`（受写锁、`expected_revision` 乐观锁与事务提交保护，写后热切换 `RuleSnapshot`）与 `import_dq_material`（`preview` / `apply`，支持 `replace` 与按 `catr_name` 组替换的 `merge`）。
   - 更新 `rollback` 同时恢复并持久化 `dq_materials`（兼容旧修订快照 JSON 无 `dqMaterials` 字段时的空数组默认）。
3. 将 `dq.rs` 第 453 行与第 675 行切换为 `rules.require_dq_material_map()`，并将 `preview.rs` 第 1293 行切换为 `rules.require_dq_material_map()`。
4. 更新 `metadata_web/tests.rs` 的源码顺序守卫 `preview_bran_reads_material_table_before_payload`，校验 `require_dq_material_map()?` 先于 `get_dq_bran_data(` 调用且不绕过快照直接读盘。

**自动化单元测试与集成测试**

- 运行 `cargo test --bin rs-server "meta_rules::"` 与 `cargo test --bin rs-server "metadata_web::tests::"`。
- 扩充并运行被忽略的实库测试 `live_surreal_bootstrap_crud_and_restart`（接入隔离 `bin/surreal.exe` 端口 18020），验证第一阶段无材料库平滑升级回填、重启后数据库优先不覆盖删除项、1,485 行事务保存以及修订回滚。

**实机验证**

- 若本机存在 `ams-8009` 副本，启动临时 SurrealDB + `rs-server`，校验电气 `BRAN` 预览接口返回非空材料编码；当活跃规则库材料为空时，触发接口返回明确错误而非空编码。

---

### P2-PR-3：`rs-server` 电气材料管理 HTTP 接口与路由回归

**依赖** `P2-PR-2`。

**涉及文件**

- 修改 `d:/work/plant-code/old/rs-server/src/meta_rules/http.rs`

**实施内容**

1. 在 `meta_rules::http::router` 注册 4 条受 `auth_middleware` 保护的管理接口。
   - `GET /api/v1/meta-rules/sets/{id}/dq-materials`（查询参数 `q`、`page`、`limit`）
   - `PUT /api/v1/meta-rules/sets/{id}/dq-materials/{item_id}` 与 `DELETE /api/v1/meta-rules/sets/{id}/dq-materials/{item_id}`
   - `PUT /api/v1/meta-rules/sets/{id}/import-dq-material`（`DefaultBodyLimit::max(8 * 1024 * 1024)`，查询参数 `mode=preview|apply`、`strategy=replace|merge`、`expected_revision`、`filename`）
2. 在 `http.rs` 单测模块新增端点鉴权（缺失令牌返回 401）、分页检索、单行新增/修改/删除及 409 版本冲突、两步 `.xls` 导入预览/应用以及非绑库改写不触发活跃快照切换的用例。

**自动化单元测试与构建**

- 运行 `cargo test --bin rs-server "meta_rules::"`、`cargo test --bin rs-server "spec_dsaf_preservation_route_table"` 与 `cargo build --bin rs-server`。

**实机验证**

- 启动单实例 `rs-server.exe`，使用 `Invoke-RestMethod` 带 `X-Internal-Rules-Token` 验证分页检索 `GET .../dq-materials?q=CFL00005`、`PUT` 修改后实时生效与 `PUT .../import-dq-material?mode=preview` 返回 1,485 行统计。

---

### P2-PR-4：`deploy-dash-proto` 与 `deploy-agent` 电气材料代理及 Mock 对齐

**依赖** `P2-PR-3`。

**涉及文件**

- 修改 `d:/work/plant-code/old/gen-model/tools/deploy-dash/deploy-dash-proto/PROTOCOL.md`
- 修改 `d:/work/plant-code/old/gen-model/tools/deploy-dash/deploy-dash-proto/src/meta_rules.rs`
- 修改 `d:/work/plant-code/old/gen-model/tools/deploy-dash/deploy-agent/src/http.rs`
- 修改 `d:/work/plant-code/old/gen-model/tools/deploy-dash/deploy-agent/src/meta_rules.rs`
- 修改 `d:/work/plant-code/old/gen-model/tools/deploy-dash/tests/webcheck.ps1`

**实施内容**

1. 在 `deploy-dash-proto/src/meta_rules.rs` 增量补充 `DqMaterialRule`、`DqMaterialListReply`，并同步为 `RuleSetMeta`、`RuleBundle`、`RuleSetSummary`、`ImportPreviewReport` 添加带 `#[serde(default)]` 的第二阶段字段；同步补充 `PROTOCOL.md` 接口说明。
2. 在 `deploy-agent/src/http.rs` 为 `/v1/meta-rules/sets/*/import-dq-material` 与 `/v1/sites/*/meta-rules/sets/*/import-dq-material` 配置 `8 MiB` 请求体上限 `MAX_META_DQ_EXCEL_BODY`。
3. 在 `deploy-agent/src/meta_rules.rs` 为 `method_allow` 与 `match_route` 注册新路由（`GET`、`PUT, DELETE`、`PUT`），补齐 `audit_action`（`meta_rules.dq_upsert`、`meta_rules.dq_delete`、`meta_rules.import_dq_material`）；在 `MockMetaRulesState` 预置样本电气材料条目并实现完整模拟增删改、检索分页与两步导入预览/应用。
4. 在 `tools/deploy-dash/tests/webcheck.ps1` 增加 mock 模式下的电气材料列表读取、条目新增、导入预览与状态统计校验。

**自动化单元测试与构建**

- 运行 `cargo test --manifest-path d:/work/plant-code/old/gen-model/tools/deploy-dash/Cargo.toml -p deploy-agent --lib --offline --locked`。
- 运行 `cargo build --manifest-path d:/work/plant-code/old/gen-model/tools/deploy-dash/Cargo.toml --bin deploy-dash-agent --offline --locked`。

**实机验证**

- 运行 `pwsh -NoProfile -File d:/work/plant-code/old/gen-model/tools/deploy-dash/tests/webcheck.ps1`，确认新增 mock 校验项全部输出 `OK`。

---

### P2-PR-5：`deploy-dash/web-vue` UI 扩展、无头走查与双站点实机端到端验收

**依赖** `P2-PR-4`。

**涉及文件**

- 修改 `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/stores/metaRulesStore.ts`
- 修改 `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/views/meta-rules/MetaRulesView.vue`
- 修改 `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/views/meta-rules/RuleSetBar.vue`
- 修改 `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/views/meta-rules/ImportExcelModal.vue`
- 新增 `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/views/meta-rules/DqMaterialTable.vue`
- 修改 `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/styles/meta-rules.css`
- 修改（仅当产物超预算时） `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/scripts/gate.mjs`
- 重新生成 `d:/work/plant-code/old/gen-model/tools/deploy-dash/deploy-agent/src/dashboard.html`
- 修改 `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/tests/stores/metaRulesStore.test.ts`
- 修改 `d:/work/plant-code/old/gen-model/tools/deploy-dash/tests/walk-meta-rules.json`
- 修改 `d:/work/plant-code/old/gen-model/tools/deploy-dash/tests/meta-rules-e2e.ps1`
- 修改 `d:/work/plant-code/old/gen-model/.agents/skills/verify/features/deploy-dash-meta-rules.md`

**实施内容**

1. 扩展 `metaRulesStore.ts` 支持 `activeTab: 'codebook' | 'dn' | 'dq'`、`importKind: 'excel' | 'dn' | 'dq'`、电气材料分页检索状态、`upsertDqMaterial`、`deleteDqMaterial` 与两步 `import-dq-material` 上传；确保 `resetForTarget` 清空全部电气材料缓存，所有 `id` 属性保持全局唯一且零内联 `<style>`。
2. 在 `MetaRulesView.vue` 与 `RuleSetBar.vue` 增加「电气大宗材料」第 3 分段页签、`#btn-mr-import-dq` 按钮与材料条目数展示；复用 `ImportExcelModal.vue` 支持 `.xls`/`.xlsx` 预览及空物项代码/表达式计数告警展示。
3. 新建紧凑的 `DqMaterialTable.vue`（检索框、分页控件、新增/编辑行内联区与删除确认）。完成后先按 `MAX_BYTES = 2_400_000` 执行门禁构建；如 `dashboard.html` 超出 `2,400,000` 字节，按本阶段拍板结论将 `gate.mjs` 预算微调至 `2_450_000` 字节并校验两次构建逐字节一致。
4. 在 `metaRulesStore.test.ts` 新增电气材料加载、409 冲突重试、切站点重置与两步 `.xls` 上传单测。
5. 扩展无头走查脚本 `walk-meta-rules.json`，验证切换「电气大宗材料」页签、新增条目、打开 `.xls` 导入弹窗、刷新验证持久态与零控制台异常。
6. 扩展 `meta-rules-e2e.ps1` 增加以下真实双站点实机断言。
   - 空库冷启动与第一阶段升级库一次性 `bootstrap_dq_material` 回填（1,485 行自动落库）。
   - 站点 A 通过 `deploy-dash-agent` 上传真实 `resource/电气专业大宗材料属性对应关系表.xls`，验证两步预览计数（1,485 行，空 `code` 37 行）及应用生效。
   - 站点 A 实时修改 `/ACP1000-LS-1-2` 对应的 `物项代码` 为新测试编码并校验跨站点 `export-bundle`/`import-bundle`、站点 B 隔离、版本回滚恢复原编码与站点 B 重启后数据库优先持久化。
7. 更新 `.agents/skills/verify/features/deploy-dash-meta-rules.md` 记录第 3 页签选择器与注意事项。

**自动化单元测试与门禁**

- 运行 `npm --prefix d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue run check`。
- 运行 `node d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/scripts/gate.mjs --write`。
- 运行 `cargo build --manifest-path d:/work/plant-code/old/gen-model/tools/deploy-dash/Cargo.toml --bin deploy-dash-agent --offline --locked`。

**实机验证与独立审查**

- 通过 `verify-meta-rules.ps1` 启动 mock 站点执行 `walk-meta-rules.json` 无头浏览器走查并保存截图至 `output/verify-evidence/`。
- 运行 `pwsh -NoProfile -File d:/work/plant-code/old/gen-model/tools/deploy-dash/tests/meta-rules-e2e.ps1 -RsServerExe d:/work/plant-code/old/rs-server/target/debug/rs-server.exe`，确认全部双站点断言通过。
- 由独立 `thermo-nuclear-review` 子代理审阅两仓全部第二阶段改动并取得 `APPROVE` 结论后，整理作用域明确的提交。

## 四、统一风险守卫

1. **大体积文件事务与导入包上限**
   1,485 条材料记录进入单一 SurrealDB `BEGIN TRANSACTION ... COMMIT TRANSACTION` 时需实测写入耗时长短及单次 JSON 绑定限制；跨站点复制的 `RuleBundle`（密码本 + DN + 1,485 条材料）体积约为 1 至 2 MB，低于当前设定的 8 MiB `import-bundle` 上限。
2. **第一阶段升级站点幂等性**
   `backfill_dq_material_if_needed` 仅针对 `dq_material_seeded == false` 且材料行数为 0 的绑定库执行一次，不得覆盖任何已手工导入或删空后标记为 seeded 的站点。
3. **跨仓库协议演进兼容性**
   `RuleSetMeta.dq_material_seeded`、`RuleBundle.dq_materials` 与 `ImportPreviewReport` 新统计字段全部配备 `#[serde(default)]`，确保新 `deploy-agent` 可对接未升级的 `rs-server` 或读取第一阶段历史修订快照 JSON。
