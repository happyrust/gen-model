# 旧库数据过渡：AMS 真实验收与两处缺陷修复

日期：2026-12-26
分支：`droid/legacy-export-schema`（基线 `6ebdf6dbb`）
源快照：`_test-r29-ams` 的本地副本，命名空间 / 库名 `1516 / AvevaMarineSample`
规格：`E:\Factory\.factory\specs\2026-12-25-schema.md`

## 结论

旧库数据过渡功能在真实 AMS 数据上通过验收。验收过程中发现并修复了两处缺陷：
五张 E3D 属性表被静默丢弃，以及回滚事务破坏 SurrealDB 表目录导致重复全量失败。

修复后重跑：297 张表、源记录 1,698,416 行，状态 `succeeded`。
五张属性表行数与源库逐表相等，悬空 `pe.refno` 为 0，
模型值链接、关系边、值表 ID 唯一性全部通过。

函数库差异（旧库缺少新系统的函数）不在本次范围。

## 缺陷一：五张 E3D 属性表被静默丢弃

`MDB`、`USER`、`TEAM`、`DBMETA`、`DBMDAT` 在源库存在、在旧库完全缺失，
合计 169 行（旧库 0 行）。旧库因此留下 169 个悬空 `pe.refno`。

原因在 `db_legacy_export/catalog.rs`：`MDB` 被列进 `SKIPPED`；
`is_noun` 排除了 `MDB|CURD|USER|TEAM`；`DBMETA`/`DBMDAT` 不在名词字典里。
这些表既不在投影清单里，也不进跳过说明，预览阶段毫无提示地少导了它们。

旧读侧的实际影响是接口级的：

| 读侧 | 依赖 | 修复前 | 修复后 |
|---|---|---|---|
| 树接口 `old-aios-core/src/rs_surreal/mdb.rs` | 读 `MDB` | 返回 `[]` | 与源库一致 |
| 登录回退 `rs-server-backup/src/login.rs:470` | `select value NAME from USER` | 空 | 正常返回 |

修复：五张表写进 `fixed_projections()`，归为属性组、非 RELATION；
`CURD` 保留跳过并注明它是 `MDB.CURD` 字段而非独立表。

## 缺陷二：回滚事务破坏 SurrealDB 表目录

现象：首次全量之后 `DBMDAT` 有 1 行，但 `INFO FOR DB STRUCTURE` 里没有这张表；
重复全量报 `count_changed:⟨DBMDAT⟩:[[1], /, 0]`，即「期望 1 行、实际 0 行」。

根因（SurrealDB 2.1.4，已用最小复现证实）：一个事务里**隐式建表**再回滚，
会把表目录条目一起回滚；之后成功事务再插入同样数据时**不会**补回定义。
结果是行存在、表定义永久缺失。

| 实验 | 结果 |
|---|---|
| 回滚事务隐式建表 → 再成功插入 | 行存在，**表定义缺失** |
| 回滚事务前先在事务外 `DEFINE TABLE` | 定义在回滚后**仍在**，重试正常 |
| 事务内 `DEFINE TABLE` | 定义也一起回滚，无效 |
| `DEFINE TABLE … TYPE ANY SCHEMALESS`（有行、无定义） | 成功补回定义，行不丢 |
| `REMOVE TABLE` | 连行一起删，不能用来修 |
| `DEFINE TABLE … IF NOT EXISTS` | 2.1.4 不支持该语法 |

连带问题：清单的 `target_count` 只来自 `INFO FOR DB STRUCTURE` 的表清单，
所以「有行、无定义」的表被当成不存在，重复全量必然对不上行数。

修复两处：

1. `ensure_tables()`：导入事务**之外**先给缺失的表补 `DEFINE TABLE … TYPE ANY SCHEMALESS`。
   旧库所有表都是 `kind=ANY full=false`、权限全关，与旧写侧隐式建表的形状完全一致
   （已逐字段比对 `INFO FOR DB STRUCTURE` 条目）。
2. 清单侧：按源库给出的表名逐个补查缺失定义的表，按**实际行数**计入，
   指纹按补完定义之后数据库会报告的那份定义计算，保证补定义前后清单自洽。

关系表继续用 `INSERT RELATION INTO`：该形式在 `ANY SCHEMALESS` 表上给出边遍历语义
（`za:1->zrel_a` 返回 `zrel_a:1`），普通 `INSERT INTO` 不给。

## 真实 AMS 复验

对已迁移过的旧库副本（其五张表当时正处于「有行、无定义」状态）再跑一次全量：

| 项 | 修复前 | 修复后 |
|---|---:|---:|
| 投影表数 | 292 | 297 |
| 源记录数 | 1,698,247 | **1,698,416**（+169 = 五张表） |
| 耗时 | 716.1 s | 1,169.3 s |
| `MDB` / `USER` / `TEAM` / `DBMETA` / `DBMDAT` 目录 | 缺失 | 全部在列 |
| 五表行数 | 0 | **50 / 38 / 67 / 7 / 7**，与源库逐表相等 |
| 悬空 `pe.refno` | 169 | **0** |
| `USER.NAME` | 空 | `STRUADMIN`、`PIPEADMIN`、`HVACADMIN` |
| `MDB.CURD` | 空 | 记录链接数组，指向 `pe` 行 |
| 重复全量 | `count_changed` 失败 | 成功 |

源库与迁移后旧库的逐表对账（全部一致）：

| 表 | 源 | 旧 |
|---|---:|---:|
| pe | 313,354 | 313,354 |
| inst_relate | 71,981 | 71,981 |
| tubi_relate | 7,609 | 7,609 |
| room_relate | 86,118 | 86,118 |
| pe_owner | 436,448 | 436,448 |
| geo_relate | 16,888 | 16,888 |
| MDB / USER / TEAM / DBMETA / DBMDAT | 50 / 38 / 67 / 7 / 7 | 50 / 38 / 67 / 7 / 7 |

引用完整性（全部为 0）：悬空 `pe.refno`；`inst_relate`/`tubi_relate` 的
`aabb.d`、`world_trans.d` 为 NONE；链接值与内联值不一致；
`aabb`/`trans` 链接目标缺失；`inst_relate.in`、`inst_relate.out`、`tubi_relate.out` 缺失。

值表 ID 唯一：`aabb` 157,164 行 / 157,164 唯一，`trans` 157,942 行 / 157,942 唯一。

树查询在源库与迁移后旧库返回**完全相同**的结果（都是空集），
因此该快照的树结果为空是源数据状态，不是过渡缺陷。

## 补充验收：索引共存、旧读侧 SQL 对照、已知边界

日期：2026-12-26（同一分支的追加验收）
验收副本：`ams-old-fix1`（旧库形状），源库 `source-r29`（新系统形状）

本节记录三件事：旧读侧唯一索引与导出共存、真实旧读侧 SQL 在源库/导出库上的逐项对照、
以及本次刻意不做的边界。

### 索引共存

旧读侧的真实索引定义在 `vendor/old-aios-core/src/rs_surreal/index.rs`：

```sql
DEFINE INDEX unique_room_relate ON TABLE room_relate COLUMNS in, out UNIQUE;
DEFINE INDEX unique_room_panel_relate ON TABLE room_panel_relate COLUMNS in, out UNIQUE;
DEFINE INDEX IF NOT EXISTS unique_pe_owner ON TABLE pe_owner COLUMNS in, out UNIQUE;
```

这三张表的 `(in, out)` 在 AMS 快照上的唯一性实测：

| 表 | 行数 | `(in, out)` 分组数 | 能否建唯一索引 |
|---|---:|---:|---|
| `pe_owner` | 436,448 | 436,448 | 能 |
| `room_relate` | 86,118 | 86,118 | 能 |
| `tubi_relate` | 7,609 | 1,456 | **不能**（重复度高） |

`tubi_relate` 一个管段有多条同端点的边（`tubi_relate:[pe:24381_101412, 0..4]` 都指向
同一个 `inst_geo`），7,609 行只对应 1,456 个端点对。旧读侧没有给 `tubi_relate` 定义唯一索引，
导出层也不给它加。若将来要加，必须先决定重复边的去重规则。

导出完成后目标库里的索引状态（`INFO FOR TABLE`）：

```text
pe_owner    → unique_pe_owner:    DEFINE INDEX unique_pe_owner ON pe_owner FIELDS in, out UNIQUE
room_relate → unique_room_relate: DEFINE INDEX unique_room_relate ON room_relate FIELDS in, out UNIQUE
```

导出层不删、不改目标库既有索引：表结构通过 `INFO FOR TABLE` 读取，
表定义只补缺失的 `TYPE ANY SCHEMALESS`，索引原样保留。

P0 集成测试 `db_legacy_export::live::full_export_coexists_with_old_reader_unique_indexes`
（ignored，需要本地 SurrealDB 2.1.4）在真实导出路径上覆盖了这个场景：

- 目标库预置上述两条唯一索引；
- 源库造三层 `pe`、两条 `pe_owner` 边、一条 `room_relate`；
- 走真实的 `Connection::manifest` / `Connection::run`；
- 断言边 ID、`room_num`、`pe->pe_owner` 与 `<-room_relate` 遍历结果正确；
- 断言两条索引仍然存在；
- 再跑一次全量，断言结果不变。

实测结果：

```text
PASS db_legacy_export::live::full_export_coexists_with_old_reader_unique_indexes
PASS db_legacy_export::live::independent_databases_cancel_rollback_retry_and_read_old_schema
```

补充实测（SurrealDB 2.1.4）：在 `TYPE ANY SCHEMALESS` 表上预置唯一索引后，
`INSERT RELATION INTO` 仍保留边遍历语义（`pe->pe_owner` 返回边 ID），
重复 `(in, out)` 被索引正确拒绝：

```text
Database index `unique_pe_owner` already contains [pe:b, pe:a]
```

### 旧读侧 SQL 对照

逐条把旧读侧实际使用的 SurrealQL 跑两遍：源库（新系统形状）与导出库（旧库形状）。
脚本 `reader_sql_compare.py`，报告 `reader_sql_compare.json`。

| 旧读侧 SQL | 出处 | 源库 | 导出库 |
|---|---|---|---|
| `type::thing('inst_relate', record::id($pe)).aabb_d` | old-aios-core `fn_query_room_height.surql:56` | 一致 | 一致 |
| `type::thing('inst_relate', record::id($pe)).world_trans_d` | old-aios-core `material_common.surql:103` | 一致 | 一致 |
| `record::exists(type::thing('inst_relate', ...))` | old-aios-core `material_common.surql:103` | 一致 | 一致 |
| `record::id(type::thing('inst_relate', ...))` | 同上 | 一致 | 一致 |
| `(->inst_relate.aabb.d.mins[2])[0]` 楼层高度 | rs-server `query.rs` | 一致（都 null） | 一致（都 null） |
| `(->inst_relate.aabb.d.mins)[0][2]` 楼层高度 | 对照：`fn_query_room_height.surql:14` 修正形 | null | **24990.0** |
| `->inst_relate.world_trans.d.translation[0]` | rs-server `query.rs` | null | **[29000, 0, 24995]** |
| `array::flatten(->inst_relate.world_trans.d.translation)` | rs-server 备份 `material_common.surql:107` | `[[]]` | **[[29000, 0, 24995]]** |
| `math::sum(select value world_trans.d.scale[2] from $pe->tubi_relate)` | rs-server 备份 `gy_common.surql:9` | 4382.611976 | 4382.611976 |
| `(->inst_relate.out->geo_relate)[0]` 弯头/法兰长度 | rs-server 备份 `gy_common.surql:20/29` | 一致（都空） | 一致（都空） |
| `(<-room_relate.in.owner.owner.owner.name)[0]` 房间归属 | rs-server `query.rs` | 一致（null） | 一致（null） |
| `(<-room_relate.in.id->inst_relate.aabb.d.mins[2])[0]` 底标高 | rs-server 备份 `fn_query_room_height.surql:14` | 一致（null） | 一致（null） |
| `(->nearest_relate.dist)[0]` 最近楼层 | rs-server `query.rs` | 一致 | 一致 |

「一致」表示两库取值相同；标粗的三条是导出库**多**给出的值，原因见下。

关系表行级对照（`id` 与 `in` 端必须逐行相同）：

| 表 | 行数 | `id` 一致 | `in` 一致 | `out` 差异行 |
|---|---:|---|---|---:|
| `pe_owner` | 436,448 | 是 | 是 | 0 |
| `inst_relate` | 71,981 | 是 | 是 | 55,093 |
| `room_relate` | 86,118 | 是 | 是 | 0 |
| `tubi_relate` | 7,609 | 是 | 是 | 0 |
| `geo_relate` | 16,888 | 是 | 是 | 0 |
| `nearest_relate` | 1,657 | 是 | 是 | 0 |

边遍历（`->表`）在六张关系表上：五张完全一致，只有 `->inst_relate` 不一致。

**这两处差异是刻意的旧库形状还原，不是数据丢失。**

源库（新系统）里 `inst_relate` 是普通表、`out` 端有 55,093 行为空；
旧写侧 `old-aios-core/src/export_data.rs:547` 写的是 `INSERT RELATION INTO inst_relate`，
旧读侧 `common.surql:201` 依赖 `$pe->inst_relate`。导出层因此把源库空 `out` 补成
`inst_info:<记录键>`（`db_legacy_export/project.rs:208-211`），并用 `INSERT RELATION INTO`
写入，恢复旧库的边语义。

结果就是：导出库比源库**多**提供旧读侧需要的东西。旧读侧
`->inst_relate.aabb.d.mins[2]` 这类写法在源库上恒为 null（因为源库没有边），
在导出库上能取到真实几何。这正是「旧读侧不改代码即可读」要的效果。

### 全量与重复全量

| 项 | 第一次 | 第二次（重复全量） |
|---|---:|---:|
| 投影表数 | 297 | 297 |
| 源记录数 | 1,698,416 | 1,698,416 |
| 状态 | `succeeded` | `succeeded` |
| 耗时 | 1,094.3 s | 1,707.3 s |
| `pe_owner` | 0 → **436,448** | 436,448 |

第一轮修复了验收副本里被探测清空的 `pe_owner`。修复后逐表对账全部一致：

| 表 | 源 | 导出库 |
|---|---:|---:|
| `pe` | 313,354 | 313,354 |
| `inst_relate` | 71,981 | 71,981 |
| `tubi_relate` | 7,609 | 7,609 |
| `room_relate` | 86,118 | 86,118 |
| `pe_owner` | 436,448 | 436,448 |
| `geo_relate` | 16,888 | 16,888 |
| `MDB` / `USER` / `TEAM` / `DBMETA` / `DBMDAT` | 50 / 38 / 67 / 7 / 7 | 50 / 38 / 67 / 7 / 7 |

引用完整性全部为 0：悬空 `pe.refno`；`inst_relate`/`tubi_relate` 的
`aabb.d`、`world_trans.d` 为 NONE；链接值与内联值不一致；
`aabb`/`trans` 链接目标缺失；`inst_relate.in`、`inst_relate.out`、`tubi_relate.out` 缺失。

值表 ID 唯一：`aabb` 157,164 / 157,164，`trans` 157,942 / 157,942。

### 已知边界

1. **`fn::` 函数不随数据导出。** 源库 `INFO FOR DB` 有 90 个函数，
   导出库 0 个。旧读侧自带 72 个（`rs-server-backup/resource/surreal`）
   / 76 个（`vendor/old-aios-core/resource/surreal`）函数定义，
   旧读侧启动时用自己的那份覆盖即可。导出层不导出函数定义，
   也不负责把新系统的 90 个函数翻译成旧读侧能用的形态。

2. **`fn_query_room_height.surql:14` 的 `(->inst_relate.aabb.d.mins[2])[0]` 是旧读侧 SQL 的语义问题，
   不是导出缺陷。** SurrealDB 2.1.4 上数组展开后 `[2]` 作用于整个数组：
   源库上同样返回 null。写成 `(->inst_relate.aabb.d.mins)[0][2]` 才返回真实标高。
   本次不改旧读侧 SQL，只记录该事实。

3. **增量不传播源库物理删除。** 增量按 `dbnum` + `sesno` 推进，只处理新版本。
   源库被物理删掉的行不会从旧库消失，因此增量不能完全镜像源库。
   若要求增量等于全量结果，需要另设计删除清单（tombstone）机制。

4. **`tubi_relate` 不能建唯一索引。** 7,609 行只有 1,456 个 `(in, out)` 分组，
   旧读侧也没定义唯一索引。导出层不添加。若将来需要，先定去重规则。

5. **不编译旧读侧。** 本次只验证数据库层的形状与取值等价，
   没有编译或运行 `rs-server` / `old-aios-core`。旧读侧的 Rust 侧行为
   （函数调用、类型解码）不在本次范围内。

## 回归

本次（补充验收）实跑结果：

| 范围 | 结果 |
|---|---|
| `deploy-agent` 单元测试 | 456 passed, 0 failed, 3 ignored |
| `deploy-agent` ignored live 集成测试 | 2 passed（`full_export_coexists_with_old_reader_unique_indexes`、`independent_databases_cancel_rollback_retry_and_read_old_schema`） |
| `deploy-dash-proto` | 58 passed（23 + 35）, 0 failed |
| `web-vue` 全量 `npm run check` | 1596 passed；lint / typecheck / dom-contract / gate 全通过 |
| 真实 AMS 全量导出（两次） | 297 表 / 1,698,416 行，两次均 `succeeded` |
| 逐表对账与引用完整性 | 全部一致，完整性检查全为 0 |
| 旧读侧 SQL 对照 | 13 条 SQL + 6 张关系表行级 + 6 组边遍历全部符合预期 |

证据目录（未纳入 Git 跟踪，位于 `output/`）：

```text
output/verify-evidence/ams-accept-e76227a089-fullfix/
  fullfix-plan.json          计划：表清单、排除项、定义
  fullfix-result.json        实际结果：逐表行数、状态、耗时
  after-catalog.json         迁移后旧库表目录
  reconciliation.json        逐表对账
  reader_sql_compare.json    旧读侧 SQL 对照
output/verify-evidence/ams-accept-e76227a089/
  rollback-catalog-probe.py   回滚破坏表目录的最小复现
  accept_fix.py               全量重跑脚本
  reconcile_fix.py            对账脚本
  reader_sql_compare.py       旧读侧 SQL 对照脚本
```

## 仍未解决

- **增量不传播源库物理删除**：增量按 `dbnum` + `sesno` 推进，只处理新版本。
  源库被物理删掉的行不会从旧库消失，因此增量不能完全镜像源库。
  若要求增量等于全量结果，需要另设计删除清单（tombstone）机制。
- **函数库差异**：源库的 90 个 `fn::` 函数不随数据导出，导出库为 0 个。
  旧读侧自带自己的那份定义（72 / 76 个），启动时覆盖即可。
  若旧读侧要用到新系统的函数，需要另做函数翻译。
- **rs-server 隔离补丁未应用**：`query_inst_height`、世界变换精度、
  管段排序、管段实例编码的修复只存在于隔离读侧副本，
  补丁文件 `output/verify-evidence/ams-accept-e76227a089/reader-compat/rs-server-compat.patch`
  （SHA-256 `0ae39a57ac46e2c76ba7a425cee7e18d40cb8acde71b2be12d3956166791a598`）
  已对原仓库 `git apply --check` 通过，但原仓库仍干净，等待确认后再应用。
