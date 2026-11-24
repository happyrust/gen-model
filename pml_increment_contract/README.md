# PML 增量更新测试案例契约校验

把 PML 增量更新这套测试资产（案例登记表、套件清单、清单片段、348 个宏、变更类型总表）
里**已经声明但可能不成立**的事实，钉成一组可重复执行、秒级跑完的单元测试。

不需要 E3D，不需要 SurrealDB，不需要 `aios-database` 的依赖图。

## 为什么单独一个 crate

仓库根 `aios-database` 要编 manifold / OCC / axum / SurrealDB，一次 `cargo test` 是几十分钟量级，
而且要 MSVC + C++ 工具链；PML 宏的真机执行还需要 E3D 本体。

但这套资产有一整层是**纯文件契约**：案例在哪一层、认哪条裁判、由哪些测试承载、宏文件在不在、
变更类型合不合法、片段与登记表对不对得上。这一层不依赖任何库、任何进程，所以单独成 crate，
只依赖 `serde_json`，在任何一台装了 Rust 的机器上都能跑。

`[workspace]` 空表让它独立于根 workspace，根 `Cargo.toml` 一个字都不用改。

## 跑法

```powershell
cd pml_increment_contract
cargo test
```

默认从本 crate 的父目录找仓库资产。资产不在父目录时用环境变量指定：

```powershell
$env:PML_REPO_ROOT = "C:\path\to\repo"
cargo test
```

看资产清点表：

```powershell
cargo test -- --nocapture print_pml_increment_asset_inventory
```

## 读的四份事实源

| 文件 | 内容 |
|---|---|
| `tests/fixtures/increment_cases.json` | 案例登记表：65 条，层 / 裁判 / 状态 / 承载测试 / 执行资产 |
| `scripts/e3d/increment_suite/suite-manifest.json` | 套件主清单：46 个宏对用例 + 3 个探针 + 1 条链 |
| `scripts/e3d/increment_suite/manifest.d/*.json` | 清单片段：14 个文件、97 个用例（新用例先落这里） |
| `scripts/e3d/increment_suite/ams-inplace-manifest.json` | 原地宏对清单：120 条，把 action/restore 与 setup/teardown 绑在一起 |
| `scripts/e3d/increment_suite/**/*.mac` | 348 个 PML 宏 |
| `docs/specs/incr-gen-audit-aux/increment-change-types.md` | 变更类型总表：45 格（按 Markdown 表格解析，不抄常量） |

## 17 条断言分组

**登记表**（3）
- `registry_is_well_formed` — 格式、计划文档、编号唯一、组位一致、层/裁判/状态定义域；`has`/`partial` 必须真挂着测试，`todo`/`corpus` 必须写明落地段
- `every_plan_group_is_registered` — A–J 与 U 每组至少一条
- `registry_assets_and_suite_registration_agree` — `assets: suite:<用例>` 与主清单 `registration` 互为逆映射

**变更类型**（2）
- `every_referenced_change_type_exists_in_the_master_table` — 登记表与片段引用的每个 `CT-*` 都在总表里
- `uncovered_change_types_are_all_accounted_for` — 打印覆盖账（当前 45 格里被引用 37 格）

**套件清单**（2）
- `suite_manifest_is_well_formed` — 版本、用例号唯一、`registration` 指得到、`expected_net` 定义域
- `suite_and_fragment_case_ids_are_disjoint` — 主清单与片段不撞号

**清单片段**（1）
- `manifest_fragments_are_well_formed` — 文件名与 `owner` 一致、版本、`copy` 取值、用例号形状、必填字段、`known_gap` 要写原因

**宏可达性**（1）
- `every_referenced_macro_exists` — 主清单/片段/chain/探针提到的每个宏都在磁盘上；`chain` 支持「链 id」与「腿列表」两种写法

**宏内容契约**（4）
- `every_macro_has_log_bookends_and_matched_sentinels` — `ALPHA LOG` 首尾 + `-ALIVE`/`-DONE` 哨兵配对（崩溃判据）
- `macro_placeholders_are_known` — 占位符只能是替换器认识的 8 个
- `probes_never_save_work_and_savers_are_not_named_probe` — 探针不许 `SAVEWORK`，存盘宏不许叫探针
- `every_suite_case_apply_has_a_restore_leg` — 有 apply 就该有 restore 或挂链

**宏配对**（1）
- `apply_macros_have_matching_restore_or_are_bound_elsewhere` — `_apply.mac` 要有同名 `_restore.mac`，或由原地宏对的 setup/teardown、片段里的跨族 restore、链的中间腿提供

**缺口可执行**（2）
- `unencoded_items_carry_a_next_step` — `not_encoded` 每条要有 `reason` 与 `next`
- `unencoded_probe_macros_exist` — 缺口记录里的 probe 宏真在磁盘上

**清点**（1）
- `print_pml_increment_asset_inventory` — 打印全量清点，永远通过，价值在 `--nocapture`

## 这些断言确实会红

不是「写完就绿」的装饰。逐条注入缺陷验证过（本地与服务器各一遍）：

| 注入的缺陷 | 捕获它的断言 |
|---|---|
| 删掉 `create/box_apply.mac` | `every_referenced_macro_exists` |
| `-DONE` 哨兵改名 | `every_macro_has_log_bookends_and_matched_sentinels` |
| 占位符改成未知的 | `macro_placeholders_are_known` |
| 只读探针加 `SAVEWORK` | `probes_never_save_work_and_savers_are_not_named_probe` |
| 登记表 `CT-A1` → `CT-A99` | `every_referenced_change_type_exists_in_the_master_table` |
| `status` 改成非法值 | `registry_is_well_formed` |
| 套件 `registration` 指不存在的案例 | `suite_manifest_is_well_formed` |
| 片段 `owner` 与文件名不符 | `manifest_fragments_are_well_formed` |
| 片段引用总表没有的变更类型 | `every_referenced_change_type_exists_in_the_master_table` |
| 编号重复 | `registry_is_well_formed` 等 4 条 |

## 当前状态（2026-11-16）

17 条全绿。清点：

```
案例登记表：65 条  status={corpus:2, has:41, partial:6, todo:16}
             layer={L0:14, L1:9, L1':2, L2:24, L3:14, L4:2}
变更类型总表：45 格，被引用 37 格，未覆盖 8 格
套件主清单：46 个用例  net={cancelled:9, deleted:4, modified:28, unchanged:5}
             chains=1  probes=3
清单片段：14 个文件，97 个用例（已挂登记表 49）
             status={known_gap:15, macro_ok:68, verified:14}
PML 宏：348 个（存盘 317，只读探针 31）
缺口记录 not_encoded：2 条
没有承载测试的案例 17 条：INC-A09, B07, C05, C06, C07, D06, G03, H03, I03, I06,
                          U01–U07
```

## 这组测试不覆盖什么

它只校验**资产的内部一致性**，不校验**增量更新的行为正确性**。后者在别的层：

- L0/L1 的 lib 单测在根 crate（`src/data_interface/**` 的 `#[cfg(test)]`，约 40 条）
- L2 回放夹具在 `tests/increment_replay/cases/`（9 条）
- L3 真机在 `src/bin/l3_suite.rs` 与 PML 套件的 TTY 执行
- L4 语料在隔离副本上跑

这组测试的价值是：那些层的登记、引用、宏文件一旦被改名 / 挪走 / 删掉，
这里先红，而不是等到真跑 E3D 时才报「找不到文件」。
