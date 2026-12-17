# 模型树双数据源架构设计：E3D 项目数据直读 vs 数据库查询接口

本文档结合 `gen-model`、`plant-ui` 与 `plant3d-web` 当前代码实现，说明模型树与名称搜索的两条取数方案（**E3D 项目数据直读**与**SurrealDB 数据库查询接口**）、能力边界、HTTP 接口契约及双端开关配置机制。

---

## 1. 背景与设计目标

在当前多端协同架构下，模型树（`/api/v1/tree/{roots,children,ancestors}`）与名称搜索（`/api/v1/search`）面对两类典型部署与调试需求：

1. **读透 / 内存运行模式（`store_mode = mem` / `data_face = read-through`）与最新会话读取**：SurrealDB 中不持久化全量 `pe` / `pe_owner` 元素表，或者需要实时读取尚未落库写入的 E3D `SYS` / `DESI` / `ISOD` 项目文件及分组规则（`GPWL` / `GPSET` / `GPITEM` / `SCOSEL`）。此时只能依赖 `e3d-io` 直读链路。
2. **持久化部署与对拍排障（`store_mode = rocksdb`）**：当数据库已落盘全量 `MDB` / `pe` / `pe_owner` 记录时，希望能够通过开关直接切换到数据库查询接口，一方面复用既有图关系/索引查询能力，另一方面可在问题定位时对 `direct` 与 `db` 两条链路的输出结果做运行期对拍。

基于上述需求，双数据源开关遵循以下原则：

- **默认保持 `direct`（E3D 直读）**：保障兼容旧版服务端及内存读透模式开箱可用。
- **单向可选透传参数**：客户端选定 `direct` 时不附带 `?source=` 查询参数，仅在选定 `db` 时透传 `?source=db`。
- **能力探测与快速降级**：`gen-model` 在 `/api/v1/health` 中声明 `tree_sources` 可用性，并在非持久化模式请求 `source=db` 时明确返回 `422 precondition`，网页端据此提供一键回切提示。
- **客户端热切换**：在 `plant-ui` 与 `plant3d-web` 中切换模型树数据源时，仅失效并重载模型树与名称搜索缓存，不卸载已加载的三维场景模型。

---

## 2. 总体架构与切换时序

### 2.1 双端三通道总体架构

```mermaid
flowchart TD
    subgraph UI["plant-ui (桌面端)"]
        UISet["设置: 服务 -> 模型树数据源 (TreeSourceKind)"]
        UIStoreMode["访问面 ReadFaceKind = Store"]
        UISvcMode["访问面 ReadFaceKind = Service"]
        UIApi["model_update_api (HttpApiClient)"]
        UIData["plant-ui-data (直连本地 SUL_DB)"]
        UISet --> UISvcMode
        UISet -. "Store 模式下置灰锁定" .-> UIStoreMode
        UISvcMode --> UIApi
        UIStoreMode --> UIData
    end

    subgraph WEB["plant3d-web (网页端)"]
        WebRibbon["Ribbon 设置 -> 模型树数据源"]
        WebPanel["ModelTreePanel 标题栏开关 (E3D / DB)"]
        WebStore["useModelTreeSourceStore (localStorage + ?tree_source=)"]
        WebTreeSrc["genModelV1TreeSource + genModelV1Api"]
        WebOwnerTree["usePdmsOwnerTree (监听切换并重载)"]
        WebRibbon --> WebStore
        WebPanel --> WebStore
        WebStore --> WebTreeSrc
        WebStore --> WebOwnerTree
    end

    subgraph SRV["gen-model Web 服务"]
        Router["/api/v1/tree/{roots,children,ancestors} & /api/v1/search"]
        Parse["TreeSource::parse (?source=direct|db)"]
        DirectSvc["DirectTreeService (direct_tree.rs -> e3d-io)"]
        DbSvc["db_tree (db_tree.rs -> SurrealDB)"]
        E3DFiles[("E3D 项目文件 (SYS / DESI / ISOD)")]
        Surreal[("SurrealDB (MDB / pe / pe_owner)")]

        Router --> Parse
        Parse -- "direct (默认)" --> DirectSvc
        Parse -- "db" --> DbSvc
        DirectSvc --> E3DFiles
        DbSvc --> Surreal
    end

    UIApi -- "HTTP (?source=db 或缺省)" --> Router
    WebTreeSrc -- "HTTP (?source=db 或缺省)" --> Router
    UIData -- "嵌入式/直连查询" --> Surreal
```

### 2.2 网页端热切换与 422 自动引导回退时序

```mermaid
sequenceDiagram
    participant User as "用户"
    participant Panel as "ModelTreePanel / DockLayout"
    participant Store as "useModelTreeSourceStore"
    participant Provider as "genModelV1 (tree.invalidate)"
    participant Tree as "usePdmsOwnerTree"
    participant API as "gen-model (/api/v1)"

    User->>Panel: "切换为 DB (数据库查询)"
    Panel->>Store: "setSource('db')"
    Store->>Store: "写入 localStorage 并通知订阅者"
    Store-->>Provider: "subscribeModelTreeDataSourceChange('db')"
    Provider->>Provider: "tree.invalidate() 清空节点缓存"
    Store-->>Tree: "watch 触发 reset & 重新加载根节点"
    Tree->>API: "GET /api/v1/tree/roots?nouns=SITE&source=db"
    alt "服务端 store_mode = rocksdb"
        API-->>Tree: "200 OK { source: 'db', nodes: [...] }"
        Tree-->>Panel: "渲染数据库模型树"
    else "服务端 store_mode = mem (读透)"
        API-->>Tree: "422 precondition (未持久化 pe / pe_owner)"
        Tree-->>Panel: "设置 treeLoadError 展示回切按钮"
        User->>Panel: "点击 切回 E3D 直读"
        Panel->>Store: "setSource('direct')"
        Tree->>API: "GET /api/v1/tree/roots?nouns=SITE (省略 source)"
        API-->>Tree: "200 OK { source: 'direct', nodes: [...] }"
    end
```

---

## 3. 方案一：直接使用 E3D 项目数据（`source=direct`）

该方案是 `gen-model` 模型树接口的默认实现，代码位于 `src/data_interface/direct_tree.rs`，底层通过 `vendor/e3d-io` 直接解析 E3D 二进制文件。

### 3.1 核心组件与数据链路

- **`DirectTreeService` 与 `TreeMetadata`**：在进程级维护 MDB 成员元数据、定位器与读取句柄。
- **`MdbMembership`**：解析项目 `SYS` 库中的 `MDB.CURD`，确定当前 `MDB` 所包含的 `DESI` 与 `ISOD` 元素库号（`dbnum`）及其挂载顺序。
- **`MdbReadStore` / `MdbReadProvider` 与 `DirectStore`**：按元素记录与库文件直读节点基础属性（`noun`、`name`、`owner`、`op`、`status_code`）、成员列表存储顺序（`children`）以及所属 `dbnum`（注意 `refno` 前半段为 `Ref0`，而非 `dbnum`，必须由服务端定位器映射到 `dbnum`）。
- **索引与分组解析组件**：
  - `DbIndexes`：提供全库名称快照索引，支持 `/api/v1/search` 大小写不敏感的子串搜索与游标分页。
  - `GroupIndex`：反向索引 `GPITEM` 的 `GPREF` 显式成员，在 `/api/v1/tree/ancestors` 响应中输出 `secondary_parents`。
  - `MdbScoselScope`：在 `GET /api/v1/tree/children?resolved=1` 模式下，除替换 `GPWL` / `GPSET` 下 `GPITEM -> GPREF` 外，对非空规则分组 `SCOSEL` 进行规则求值展开，并汇总 `unresolved` 坏槽列表。
- **查询缓存**：服务内部维护 `children_memo` 与 `resolved_memo`，加速同一父节点的重复展开访问。

### 3.2 支持范围与约束

- **`/api/v1/tree/roots`**：支持 `?nouns=SITE,APPLDW,GPWL`（逗号分隔、大小写不敏感、缺省 `SITE`；未知 noun 返回 `400 bad_request`），返回每个库 `WORL` 下按存储顺序平铺的根节点。
- **`/api/v1/tree/children`**：支持存储视图（`view=stored`，缺省）与分组解析视图（`resolved=1` / `view=resolved`）。
- **`/api/v1/tree/ancestors`**：沿 `owner` 上溯到库顶（自己在前），若 `GroupIndex` 可用则附带 `secondary_parents`；建表不可用时省略该字段以区分「无分组归属」与「索引不可用」。
- **无名节点处理**：元素 `name` 为空时直接回填 `noun`（不拼装额外短名细节）。
- **适用边界**：即使 `gen-model` 启动于 `data_face = read-through` / `store_mode = mem`（数据库中不存在 `pe` 表），该方案依然完整可用，且能覆盖 `GPWL` / `GPSET` / `SCOSEL` 分组语义。

---

## 4. 方案二：直接使用数据库查询接口（`source=db` 与 `StoreReadFace`）

数据库查询方案分为两条落地路径：**服务端 HTTP 查询通路（`gen-model` `db_tree.rs`）** 与 **桌面端直连嵌入式/本地数据库通路（`plant-ui` ADR-0026 `StoreReadFace`）**。

### 4.1 服务端 HTTP 查询通路（`gen-model/src/data_interface/db_tree.rs`）

当请求 `/api/v1/tree/*` 或 `/api/v1/search` 携带 `?source=db`（或别名 `database` / `surreal`）时，handler 先调用 `ensure_db_tree_available()` 校验 `crate::options::store_mode().is_durable()`：

- 若处于非持久化模式（如 `mem`），返回 `DbTreeError::NotDurable`，由 `web_service::mod.rs` 中的 `ApiError::from_domain` 统一映射为 **HTTP `422 precondition`**。
- 若处于持久化模式（如 `rocksdb`），则直接针对 `aios_core::SUL_DB` 执行以下 SurrealDB 查询：

1. **根节点查询 `db_tree_roots_on`**：
   - 先执行 `MDB_ELEMENT_DBNOS_SQL`，从 `MDB` 记录读取 `CURD.refno` 并按 `type::string(STYP)` 过滤出 `DBType::DESI` 与 `ISOD_STYP` 的库号列表；如配置了额外扩展库，则合并 `extra_dbnums`。
   - 再从 `pe` 表查询对应 `dbnum` 的 `WORL` 记录（`noun = 'WORL' AND dbnum IN $dbnos AND deleted != true`），按 MDB `CURD` 顺序排列。
   - 沿 `{world_key}<-pe_owner` 反向边筛选 `in.noun IN $nouns` 的直接子节点，按 `record::id(id)[1]`（`edge_order`）排序去重，并内联统计 `in<-pe_owner` 数量作为 `children_count`。
2. **子节点查询 `db_tree_children_on`**：
   - 先验证 `{parent_key}` 存在且 `deleted != true`，不存在则返回 `DbTreeError::NotFound`（HTTP `404 not_found`）。
   - 查询 `{parent_key}<-pe_owner` 下所有有效子节点并按 `edge_order` 升序排列，封装为 `DbTreeNode`（复用与 `direct` 一致的 `EleTreeNode` + `dbnum` 外包结构）。
   - 注意：`source=db` 查询数据库图边关系，**不提供 `GPWL`/`GPSET`/`SCOSEL` 规则展开**；当请求 `children?source=db&resolved=1` 时仍返回 `"view": "stored"`（如前端需分组解析，应保持 `direct` 数据源）。
3. **祖先链查询 `db_tree_ancestors_on`**：
   - 校验起始节点存在后，循环执行单条 16 跳 `SELECT VALUE [id, owner, ..., owner^15] FROM ONLY {pe_key}` 查询沿 `owner` 上溯，最大深度受 `MAX_ANCESTOR_DEPTH = 64` 限制，遇到 `0` refno 或环路自动结束。返回顺序与 `direct` 一致（自身在索引 `0`）。
4. **名称搜索 `db_search_names_on`**：
   - 对表 `pe` 使用**索引友好的前缀区间扫描**（`WHERE name >= $lo AND name < $hi AND deleted != true`，构造带 `/` 前缀与原始输入的大小写候选区间），避免在大表上触发 `string::contains` 全表扫描。
   - 单次窗口上限 `MAX_DB_SEARCH_WINDOW = 2500`，支持 `cursor` 与 `limit`（夹在 `1..=500`）分页。

### 4.2 桌面端直连库通路（`plant-ui` ADR-0026 `ReadFaceKind::Store`）

`plant-ui` 在桌面端拥有**两层独立控制**：

- **第一层：访问面 `ReadFaceKind`（ADR-0026）**
  - `ReadFaceKind::Service`：通过 `model_update_api`（HTTP 客户端）请求 `gen-model` Web API。
  - `ReadFaceKind::Store`：由 `crates/plant-ui-app/src/read_face/store.rs` 调用 `plant-ui-data` 直接查询 `SUL_DB`（包括 `site_nodes`、`child_nodes`、`ancestor_refnos`、`search_names_by_prefix`），绕过 `gen-model` HTTP 模型树接口。可通过环境变量 `PLANT_READ_FACE` 强制锁定。
- **第二层：HTTP 模型树数据源 `TreeSourceKind`**
  - 仅在 `ReadFaceKind::Service` 下决定 `plant-ui` 向 `gen-model` 发起树/搜索请求时是走默认 E3D 直读还是附加 `?source=db`。
  - 当用户把访问面切换为 `ReadFaceKind::Store` 时，设置窗口「服务 → 模型树数据源」下拉框会**自动置灰禁用**，防止用户误以为数据库直连模式还会去切换远端 HTTP 接口参数。

---

## 5. 两方案能力对比矩阵

| 维度 | 方案一：`direct`（E3D 项目数据直读） | 方案二（HTTP）：`db`（`gen-model` `db_tree`） | 方案二（桌面直连）：`plant-ui` `StoreReadFace` |
| --- | --- | --- | --- |
| 底层实现 | `gen-model/src/data_interface/direct_tree.rs` + `e3d-io` | `gen-model/src/data_interface/db_tree.rs` -> `SUL_DB` | `plant-ui-data` -> 本地/嵌入式 `SUL_DB` |
| HTTP 通路 | `gen-model` `/api/v1/tree/*`（缺省或 `?source=direct`） | `gen-model` `/api/v1/tree/*?source=db` | 无 HTTP（桌面进程内直接读库） |
| `store_mode = mem` / 读透模式 | **支持**（无需持久化 `pe` 表） | **不支持**（返回 `422 precondition`） | 仅本地已有持久化数据时可用 |
| `roots` 过滤（`SITE`/`APPLDW`/`GPWL`） | 支持 | 支持（依赖库内 `pe` / `pe_owner` 已入库） | `site_nodes` 查询 `SITE` 节点 |
| `children` 存储顺序与缓存 | 原生存储序 + `children_memo` | `pe_owner` 边 ID 下标 `edge_order` 排序 | `child_nodes` 查询 `pe_owner` |
| 分组解析（`GPWL`/`GPSET`/`SCOSEL`） | **完整支持**（含 `resolved=1` 与 `unresolved`） | 不展开（`resolved=1` 仍按存储节点返回） | 不支持 HTTP 侧规则分组展开 |
| `ancestors` `secondary_parents` | **支持**（`GroupIndex` 反查 `GPITEM`） | 不返回 `secondary_parents`（仅主链） | 仅主链 `ancestor_refnos` |
| `search` 匹配机制 | 全库名称快照索引，子串大小写不敏感 | `pe.name` 区间前缀扫描，窗口上限 2500 | `search_names_by_prefix` 前缀扫描 |
| 数据实时性 | 与 E3D 会话文件 / `SYS` / `DESI` 同步 | 与 SurrealDB 已同步解析结果一致 | 与直连 SurrealDB 状态一致 |

---

## 6. HTTP API 契约与兼容策略

涉及端点（详见 [web-service-api.md](../specs/web-service-api.md#410-get-apiv1treerootschildrenancestorsget-apiv1search--%E7%9B%B4%E8%AF%BB%E6%A8%A1%E5%9E%8B%E6%A0%91) §4.10）：

- `GET /api/v1/tree/roots`
- `GET /api/v1/tree/children`
- `GET /api/v1/tree/ancestors`
- `GET /api/v1/search`
- `GET /api/v1/health`

关键契约规则：

1. **查询参数 `?source=`**：
   - 可选值：`direct`（别名 `e3d`，缺省）、`db`（别名 `database`、`surreal`）。
   - 大小写不敏感，空字符串视为缺省 `direct`；其它非法值返回 `400 bad_request`。
   - **客户端发包约定**：选择 `direct` 时不拼接 `?source=direct`，仅选择 `db` 时拼接 `source=db`，确保向后兼容不支持 `?source=` 的旧版服务端。
2. **响应顶层字段 `"source"`**：
   - `source=direct` 时 `/tree/*` 保持 `"source": "direct"`，`/search` 保持既有 `"source": "snapshot"` 等字段；
   - `source=db` 时四条接口统一在顶层输出 `"source": "db"`，且 `/search` 使用相同页结构（`items`、`total`、`truncated`、`next_cursor`、`project`、`mdb`）。
3. **健康检查 `/api/v1/health`**：
   - 响应体新增 `tree_sources` 对象：`{ "direct": true, "db": <bool>, "default": "direct" }`，其中 `db` 布尔值反映当前 `store_mode().is_durable()` 是否满足 `source=db` 前置条件。
4. **错误语义**：
   - `400 bad_request`：`source` 参数非法或 `query` 为空；
   - `404 not_found`：`db` 模式下目标 `refno` 不存在或 `deleted = true`；
   - `422 precondition`：`store_mode = mem` 下请求 `?source=db`。

---

## 7. 客户端开关配置与交互说明

### 7.1 `plant-ui`（桌面端）

- **类型与字段**：`crates/plant-ui/src/settings.rs` 定义 `TreeSourceKind`（`Direct` 展示为 `E3D 项目数据`，`Db` 展示为 `数据库查询接口`），保存在 `Settings::tree_source`（带 `#[serde(default)]`，反序列化缺失时回落 `Direct`）。
- **UI 配置位置**：设置窗口 **「服务」** 分区 → **「模型树数据源」** 下拉框；当访问面为 `ReadFaceKind::Store` 或被环境变量锁定时置灰不可改。
- **配置优先级与环境变量**：`crates/plant-ui-app/src/settings_store.rs` 按 `PLANT_TREE_SOURCE` 环境变量 > `settings.ron` 配置 > 默认 `Direct` 顺序解析，返回 `ResolvedTreeSource`。若环境变量生效，`App::new` 将 `settings_state.tree_source_lock` 设为真并锁定界面控件。
- **热切换机制**：`crates/plant-ui-app/src/model_update_api.rs` 使用原子字段维护生效中的 `tree_source`，供 `tree_roots`、`tree_root_dbs`、`tree_children`、`tree_children_resolved`、`tree_group_roots`、`tree_ancestors`、`search_names` 统一通过 `append_tree_source` 注入请求参数。在 `main.rs` `show_app` 保存设置时，若仅模型树数据源发生变化，调用 `App::switch_tree_source` 更新数据源并触发 `start_get_work(Vec::new(), false)` 重载模型树，避免重建连接或清空已加载三维模型。

### 7.2 `plant3d-web`（网页端）

- **状态存储**：`src/composables/useModelTreeSourceStore.ts` 管理响应式的 `ModelTreeDataSource`（`'direct' | 'db'`，默认 `'direct'`）。加载优先级为 **URL 参数 `?tree_source=direct|db` > `localStorage['plant3d_model_tree_source_v1']` > 默认 `'direct'`**。
- **UI 入口与交互**：
  1. **Ribbon 菜单**：`src/ribbon/ribbonConfig.ts` 在「设置」页签新增「模型树数据源」分组（`treeSource.direct` / `treeSource.db`），由 `src/components/DockLayout.vue` 响应命令并写入 store。
  2. **模型树面板快捷开关**：`src/components/model-tree/ModelTreePanel.vue` 在标题栏提供 `E3D` / `DB` 快捷切换按钮（`data-testid="model-tree-source-switch"`）。
  3. **异常回退引导**：当请求返回错误（例如 `mem` 模式调用 `db` 触发 `422 precondition`）时，面板展示 `treeLoadError` 提示与 `model-tree-fallback-direct` 按钮，点击即可一键切回 `E3D` 直读并重拉根节点。
- **缓存失效与自动重载**：`src/model-source/genModelV1/index.ts` 通过 `subscribeModelTreeDataSourceChange` 订阅数据源切换，立即执行 `tree.invalidate()` 清空 `genModelV1TreeSource` 缓存；同时 `src/composables/usePdmsOwnerTree.ts` 监听 `treeSourceStore.source` 变化，重置当前树状态与加载标记并重新拉取根节点。

---

## 8. 验证与对拍指南

### 8.1 自动化单测覆盖点

- **`gen-model`**：
  - `cargo test --lib data_interface::db_tree`：使用 `Surreal<Any>` 内存实例（`mem://`）验证 `db_tree_roots_on`（按 MDB 顺序与 `edge_order` 排序、合并 `extra_dbnums`）、`db_tree_children_on`（有序子节点与 `NotFound`）、`db_tree_ancestors_on`（含 >16 跳深链路与自环防护）及 `db_search_names_on`（前缀范围扫描、大小写与游标分页）。
  - `cargo test --lib web_service::handlers`：验证 `TreeReq` / `SearchReq` 的 `?source=` 解析与 `400` 报错，以及 `DbTreeError` 到 `404` / `422 precondition` 的映射与 `/api/v1/health` 的 `tree_sources` 字段。
- **`plant-ui`**：
  - `cargo test -p plant-ui settings`：验证 `TreeSourceKind` 字段布局、禁用态约束（`ReadFaceKind::Store` 与环境变量锁）、以及既有界面锁定规则测试。
  - `cargo test -p rs-plant settings_store` / `model_update_api` / `read_face`：验证 `settings.ron` 兼容反序列化、`PLANT_TREE_SOURCE` 优先级与 `?source=db` 请求构造。
- **`plant3d-web`**：
  - `useModelTreeSourceStore.test.ts`：验证默认 `'direct'`、URL 与 `localStorage` 优先级、订阅广播；
  - `genModelV1Api.test.ts` & `treeSource.test.ts` & `ribbonConfig.test.ts`：验证 `direct` 省略 `?source=`、`db` 透传 `?source=db`、切换失效缓存及 Ribbon 配置。

### 8.2 运行期双通道人工对拍步骤

1. 在持久化模式（`store_mode = rocksdb`）下启动 `gen-model`，确认 `GET /api/v1/health` 返回中 `tree_sources.db` 为 `true`。
2. 分别使用默认模式（`direct`）与 `?source=db`（或在 `plant-ui` / `plant3d-web` 开关间切换）查询同一 `MDB` 的 `/api/v1/tree/roots`、代表性节点的 `/api/v1/tree/children` 与深层元件的 `/api/v1/tree/ancestors`。
3. 核对两路返回的节点顺序、`refno`、`noun`、`dbnum` 及 `children_count` 是否一致；若项目包含 `GPWL` / `GPSET` / `SCOSEL` 分组节点，在 `direct` 通道下可额外观测分组解析视图，而在 `db` 通道下将按存储结构展示原始成员，属于预期设计差异。
