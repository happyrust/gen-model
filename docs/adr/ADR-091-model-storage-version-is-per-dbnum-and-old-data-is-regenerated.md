# ADR-091：数据库架构版本是一条整库记录，旧数据一律按重新生成处理

- 状态：已采纳（2026-10-28）。同日两次修订：先由「每 dbnum 一列 + 每行一格」收成
  「整库一条记录」；再改为「只在进程启动时全局核对，升级走一键入口」。
  **2026-12-08 第三轮修订**：版本定义统一收口在 `aios_core`（`MODEL_STORAGE_VERSION` 与 `CURRENT_SCHEMA_VERSION`），彻底移除 `storage_upgrade` 与 `POST /api/v1/storage-version/upgrade`，`aios-database` 与 `rs-server` 启动**仅做数据库版本兼容性检查**；全新空库在 `aios-database` 启动写 `pe` 之前即刻写入 `storage_version:current`，见下文「修订记录」。
- 文件名保留 `model-storage-version-is-per-dbnum-…`：它记录的是这篇 ADR 的起点
  （曾经把号摊到每个 dbnum 上）。现行语义以正文为准——**不是 per-dbnum**。
- 相关：`aios_core::model_storage`、`gen-model/src/data_interface/storage_version_reconcile.rs`、
  `gen-model/src/data_interface/startup_reconcile.rs`、
  `gen-model/src/data_interface/task_end.rs`、`gen-model/src/data_interface/fast_delete.rs`、
  `gen-model/src/data_interface/dbnum_state.rs`、`rs-server/src/db_mode.rs`、
  `vendor/old-aios-core/src/rs_surreal/geom.rs`、
  `vendor/old-aios-core/src/pdms_pluggin/heat_dissipation.rs`、
  `docs/plans/2026-10-26-ptset-split-table-plan.md`、
  `docs/plans/2026-10-28-storage-version-closure-plan.md`

## 背景

`pe_ptset` 分表落地后，读侧原本留了一条兜底：

```text
(type::thing('pe_ptset', record::id($pe)).ptset ?? $pe->inst_relate.out.ptset[0]) ?: {} as ptset_map
```

兜底是为了让还没重建的老库照常出点集。但它的失败模式很难看：老库上读不到时返回的是**空集**，
调用方无法区分「这根确实没有 P 点」和「这个库还没按新版发布过」。长度函数同理——老库静默回 `0.0`，
被当成「这根管件长度为 0」。这类静默错误在数据提取链路上会被写进下游元数据，事后极难追。

## 决策

1. **删掉兜底，只读 `pe_ptset`。** 旧的 `->inst_relate.out.ptset[0]` 读法从三个 `*_point_map`
   查询里整段移除（`geom.rs` 的 `ptset_map_projection`）。
2. **引入数据库架构版本号 `MODEL_STORAGE_VERSION`（当前 = 1）**，定义在 aios_core
   （`rs_surreal/model_storage.rs`），读写两侧共用同一个数。它回答的是
   「**整个数据库**的架构，本进程读不读得懂」，不是某张表、也不是某个 dbnum 的属性。
3. **粒度是整库一条记录。**

   ```text
   storage_version:current = {
       version: 1,      // 数据库架构版本，与 aios_core::MODEL_STORAGE_VERSION 同值
       shape:   "…",    // 这一版的架构说明（人读）
       rebuild: "…",    // 历史兼容说明字段（人读）
   }
   ```

   三格永远一起写：`shape` / `rebuild` 是代码里的常量（`SHAPE_NOTE` / `REBUILD_NOTE`），
   随 `version` 同代落库，不靠人工在库里改，所以不会与 `version` 分叉。

   **没有逐库的副本，也没有逐行的副本。** 同一份代码写出来的库不会有第二种架构。
   判「老库」只看这一条记录。**「没有 `pe_ptset` 行」不等于老库**——一根还没按新版发布过、
   或者这件本来就没有 P 点，都会没有行。

4. **版本只在进程启动时全局核对一次（仅检查兼容性，不触发升级）。**
   - 版本常量（模型架构 `MODEL_STORAGE_VERSION` 与 SurrealQL 函数库 `CURRENT_SCHEMA_VERSION`）统一定义在 `aios_core`，写入同一个 `storage_version:current` 记录，确保 `aios-database` 与 `rs-server` 使用完全一致的基准版本。
   - gen-model 启动早期（向 `pe` 写任何必备库/房间数据前）检查 `storage_version:current`：
     - 全新空库（既无 `version` 记录也无 `pe` 行）立即写入当前 `MODEL_STORAGE_VERSION` 并刷新 `/health.storage_version`；若早期写库遇到瞬态错误，由 `run_batch_worker` 主循环无门槛直接重试补写。
     - 已有数据但缺记录或版本不匹配时只报告兼容检查未通过（日志、`/health.storage_version` 与运维面板），**不阻断自身启动、不触发升级、不覆盖已有记录**。
   - rs-server 启动时只读核对 `storage_version:current`（同时核对模型架构 `version` 与函数库 `schema_version`），严格模式下任意不兼容（缺记录、更旧或更新）**直接拒绝启动**，错误文本带稳定码 `MODEL_STORAGE_VERSION_MISMATCH` / `SURREAL_SCHEMA_MISMATCH`，**彻底移除 `storage_upgrade` 闸门与后台升级器**。开发机可用 `AIOS_STORAGE_VERSION_CHECK=warn` 临时降成告警（默认严格）。
   - **运行期不对任何表、任何查询、任何 SurrealQL 函数做版本判断。** SurrealQL 的
     `fn::pe_ptset_of` 不再 `THROW`；aios_core 的 `query_*_point_map` 不再带版本列、
     不再 `check`；rs-server 的 409 映射与文本解析整段删除。没有行就是 NONE / 空集。
   - `ModelStorageVersionMismatch` 保留给启动核对。

5. **已彻底下线在线升级入口：**

   - `aios-database` 的 `storage_upgrade` 模块、`POST /api/v1/storage-version/upgrade` 路由、`storage_upgrade:current` 进度表及 `/health.storage_version.upgrade` 均已删除；
   - `rs-server` 的 `storage_upgrade` 模块、`POST /api/metadata/database/upgrade` 及前端升级按钮均已删除；
   - 版本不兼容时只保留启动检查报错，通过对齐双服务版本或备份数据目录重起新库解决。

6. **写入时机收口。** `storage_version:current.version` 只在以下场景写入：
   - **全新空库启动写入（唯一自动写入路径）**：`aios-database` 在启动写 `pe` 前确认既无版本记录也无 `pe` 行后立即落库（瞬态失败时由 `run_batch_worker` 主循环无额外门槛直接重试）；已有 `pe` 行却缺版本或异版本的库绝不自动写入或覆盖。

## 修订记录

### 第一轮：从两层收成一条

初版把号摊在两处：`dbnum_watermark:{dbnum}.model_storage_version` 管整库，
`pe_ptset.storage_version` 管单行。实现完发现第二层没有意义，且带来实际成本：

- 行形状不是某一行的属性。同一份代码写出来的行只有一种形状，
  不存在「这一行是旧形状、那一行是新形状」这种可靠可分辨的状态。
- 行上多一格 = 多一处会分叉的副本，也要求每个写点记得带上它。
- 判据顺序问题：两层判据要先判库再判行，而库级那格本身随水位盖章写，
  与「这份库的模型面是哪一版代码建的」并不是同一件事。

收成一条之后，语义变成单一问题：「这份库有没有那条记录、`version` 是不是我读得懂的」。

### 第二轮：从「读侧逐次判」收成「启动一次判」

Plannotator 批注指出：这个号指的是**整个数据库的架构版本**，不要和 `pe_ptset` 做版本检测；
启动时做全局检测，不对就提示用户用 aios-database 升级。据此：

- 删除 surql 的版本常量与 `THROW`、aios_core 读点集时的 `check`、rs-server 的 409 映射
  及其测试；读点集路径不再有任何版本判断。
- 写入点从 `task_end.rs` 迁到升级流程；单库 `model/rebuild` 不再是升级手段
  （它只重算模型、不清旧数据）。
- 版本核对只剩两处，且都在进程启动：gen-model 点名放行、rs-server 拒绝启动。

### 第三轮（2026-12-08）：启动仅做兼容性检查，不触发升级，空库启动即落版本

此前 D-7 将空库写入 `storage_version:current` 延迟到 `batch_worker` 首次 `model_ready` 翻真，存在两处隐患：一是在写 `pe` 之后、`model_ready` 之前发生进程崩溃或重启时，`pe` 已非空且内存中空库状态丢失，重启后全新空库被永久误判为老库；二是 `rs-server` 缺省会因版本未写入进入 `Waiting` 或触发后台自动升级。

经 2026-12-08 用户拍板收口：

- 版本唯一标准在 `aios_core` 中定义（`MODEL_STORAGE_VERSION` 与 `CURRENT_SCHEMA_VERSION`），保证 `aios-database` 与 `rs-server` 共用同一版本定义；
- 两个服务均在启动时对数据库版本进行兼容性检查，**并彻底移除 `storage_upgrade` 升级流水线与升级接口**；
- `aios-database` 对确认的全新空库（无 `version` 且无 `pe` 行）在写入任何 `pe` 前立即写入 `storage_version:current`；若当时写库瞬态失败，由 `run_batch_worker` 主循环直接补写重试，不绑定 `model_ready`；
- `rs-server` 启动版本或函数库校验失败时直接拒绝启动；
- `deploy-dash` 首次自动暂停（`pending_initial_pause`）改为等待 `caught_up && startup_settled`（避免提前暂停卡住 `data-wait`），`deploy-dash` / `stack.ps1` / `stack.sh` 统一优先暴露明确版本不兼容状态并移除升级分支。

## 为什么是并列而不是扩展 `data_face_signature`

`data_face_signature:current.schema_version` 记的是「这个库归谁、是什么数据面」，
不匹配时 gen-model **直接拒绝启动**（`data_face_signature.rs` 的 `DATA_FACE_SIGNATURE_MISMATCH`）。
拿它管架构版本有两个问题：一是所有现存库会被一起拒在门外；二是它答的是数据面归属，
与「模型行的形状」是两件互不蕴含的事，混在一起会让两个升级节奏互相牵制。

## 三条正交的版本轴（不得混用）

| 轴 | 载体 | 回答的问题 |
|---|---|---|
| 数据库架构版本 `MODEL_STORAGE_VERSION` | `storage_version:current.version` | 架构**能不能读** |
| 点集求值版本 `PTSET_EVAL_VERSION` | `pe_ptset.generator` | 点**算得对不对** |
| 几何生成器指纹 | `dbnum_watermark.model_generator` | 哪一版 e3d-model **算的几何** |

求值规则改了只动 `PTSET_EVAL_VERSION`（老行照样读得懂，只是数值要重算）；
换 e3d-model 只动生成器指纹；**只有架构变了才动 `MODEL_STORAGE_VERSION`**：
字段增删或改类型、点号的键语义变化、坐标单位或参考系变化。改读法但形状没变不加。
动 `MODEL_STORAGE_VERSION` 时必须同时改 `SHAPE_NOTE` 与 `REBUILD_NOTE`。

## 为什么不静默重建（以及 2026-12-08 收口为纯兼容检查）

与 `generator_reconcile`（发现生成器变了就自动整库重排）刻意不同：架构变更涉及全库旧数据兼容性，绝不在进程启动或检测时静默清空或自动升级。按照 2026-12-08 第三轮修订，统一由 `aios_core` 声明版本号并彻底移除在线 `storage_upgrade` 流水线：两服务启动均只做版本兼容性检查，版本不一致时 `gen-model` 标出不兼容、`rs-server` 直接拒绝启动。

## 后果

- 升级到新架构后，**所有不兼容的库都读不懂**：gen-model 启动点名、rs-server 拒绝启动。
  这是有意为之：宁可显式拒绝，不要静默空集。
- `storage_upgrade` 模块、升级清库入口与进度表已全部移除；重来新库时由运维按 `stack down` 改名留底后重启空库初始化。
- 版本记录是新增表，老库没有它即「前版本化」，对旧代码无害；回退只需 `git revert`。
  曾经写过 `dbnum_watermark.model_storage_version` 与 `pe_ptset.storage_version` 的库，
  那两处残留列不再被读，`CONTENT` 写会自然把它们挤掉。
- 运行期不再有「架构版本不匹配」这条错误：不匹配的 rs-server 根本不会开始监听；
  gen-model 读点集永远不会因为版本抛错。
- rs-server 的 `resource/surreal/gy_common.surql` 已删除（gen-model 是唯一出厂方），
  否则 rs-server 每次启动都会把旧函数体打回库里、覆盖新版本。
- `history.txt` 里基于 `inst_relate.out.ptset` 的旧查询已标注退役。

## 未做的事

- 没有数据迁移脚本：旧数据不转换，按重新生成处理。
- 没有把版本号做进 `inst_relate` 的 `pts` 槽位（该槽位沿 ptset 计划 D6 恒为 NONE）。
- 没有处理 `common.surql` / `material_common.surql` 里其它跨仓重名函数（本 ADR 只覆盖 ptset 相关三件）。
