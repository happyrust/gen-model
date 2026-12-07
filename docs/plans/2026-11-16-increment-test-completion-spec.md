# Spec: 增量更新自动化测试收口 — V1（跟进型）

Status: proposed

> 类型：跟进型规格（delta spec）。Phase 0 范围检查：本需求是三轨执行顺序问题而非
> 多个独立可交付模块（本机轨/加固轨/环境轨共享同一判据表与登记表），按单一规格处理、
> 不做 capability map 拆分。既有体系是事实基线，不重述、不推翻：
> - 分层架构 L0–L4 与裁判 O1–O5：`docs/plans/2026-10-25-incremental-update-automated-test-suite-plan.md`
> - 收口主干（WP-A~J）：`docs/plans/2026-10-31-incremental-update-closure-plan.md`
> - 工程加固（TH-1~9）：`docs/plans/2026-11-03-increment-test-suite-hardening-plan.md`
> - core3d 一致性矩阵：`docs/specs/core3d-partial-update-test-cases.md`（**已于 2026-11-16 收口**，26 条可测用例全部有受登记表保护的落点）
> - 变更类型 45 格：`docs/specs/incr-gen-audit-aux/increment-change-types.md`
> - 覆盖差集：`docs/specs/incr-gen-audit-aux/test-coverage.md`
>
> 本规格只描述「剩什么、按什么顺序收、怎么算收完」。

## Objective

把增量更新测试体系从「骨架成形、缺口散布」推到「每条缺口都有明确归属轨道与解锁条件」：

- **必绿门禁**（L0/L1/L2）：登记表自洽 + lib 测试全绿 + 回放基线不劣化——这些进 CI/PR 门；
- **报告轨**（L3/L4、corpus）：真机/语料依赖项如实出报告，不挡门；
- **环境轨**：本机与 CI 都跑不了的缺口单列，每条写清解锁条件与操作规程，不留「什么都没有」的空白格。

**读者**：开发执行侧（含 agent）；评审看成功判据一节即可。

**现状（2026-11-17 更新）**：登记表 95 条 = `has` 92 / `corpus` 2 / `wontfix` 1——`partial`/`todo` 双清零，本机可推项全盖。
（2026-11-16 快照备查：登记表 91 条 = `has` 67 / `todo` 16 / `partial` 6 / `corpus` 2；
CT 45 格中 18 类有真值证据、4 类回放已盖、14 类零覆盖；
TH-1 已落、TH-3 在途、TH-2 等用户口令、TH-4~9 待办。）

## Commands

```powershell
# lib（L0，全部必绿）
cargo test --lib
# 登记表钉（CI 门）
cargo test --test increment_cases_registry
# PML 契约（独立 crate，秒级；登记表/清单/宏/变更类型表一致性）
cd pml_increment_contract; cargo test; cd ..
# L2 回放（需 $env:AIOS_REPLAY_PROJECT_ROOT=<影子工程根>；无则逐链 skip 不算红）
cargo test --test increment_replay -- --test-threads=1
# 回放入口脚本（TH-9 后）
scripts/replay/Run-L2Replay.ps1
# 预算门
python scripts/increment_budget.py collect --check <run-dir>
# core3d 对账报告（报告轨，不进必绿门）
cargo test --lib -- --ignored report_noun --nocapture
# L3（真 E3D，隔离副本；报告轨）
cargo run --bin l3_suite -- <scene-id>
```

## Project Structure（只列本规格涉及的）

```
tests/fixtures/increment_cases.json   → 案例登记表单一事实（INC-A~U + M 组矩阵）
tests/increment_cases_registry.rs     → 登记表钉：形状/测试存在/组齐全/CT与资产/片段
tests/increment_replay/               → L2 回放 harness 与 9 条链（⚠ 另一会话在途改动）
tests/fixtures/increment_budget_baseline.json → O5 预算基线
scripts/replay/                       → 影子工程根生成与回放入口脚本
scripts/e3d/increment_suite/          → L3 套件清单/片段/348 宏
scripts/increment_budget.py           → O5 预算门
pml_increment_contract/               → 独立契约 crate
docs/evidence/                        → 取证文（按政策不入库的结论性证据）
docs/specs/incr-gen-audit-aux/        → 变更类型总表与覆盖差集
```

## Code Style / 测试约定

- 测试名：蛇形长句断言式（`xgeometry_subtree_changes_produce_no_work_items`），
  文档注释以「用例号 / 核对表 R<n>」开头并写明**为什么这样断言**（本仓既定风格，新增沿用）。
- mem 库夹具：`surrealdb::engine::any::connect("mem://")` + `pe`/`pe_owner` 种子（参见
  `model_update_plan.rs` 的 `core3d_mem_db`/`seed_pe_row` 与 `helper.rs` C2-3 模式）；
  边表对拍按 `in->out` 端点比（RELATE 行 id 是随机串，不可比 id）。
- 登记表纪律：新 lib 测试承载矩阵用例用 `matrix:` 前缀；其余照旧 `lib:`/`test:`/`replay:` 等。
- 不新增注释除非必要；断言失败信息必须给出实际集合/值便于排障。

## Testing Strategy（判据分层）

| 轨 | 层 | 内容 | 判据 | 去哪 |
|---|---|---|---|---|
| 必绿 | L0 lib | 全部单测（含矩阵 26 条） | 全绿 | PR/CI 必挡 |
| 必绿 | L0 登记 | `increment_cases_registry` 5 钉 + pml_increment_contract 17 断言 | 全绿 | PR/CI 必挡 |
| 必绿 | L1 夹具 | `tests/*.rs` 契约测试 | 全绿 | PR/CI 必挡 |
| 必绿 | L2 回放 | 12 条链；`AIOS_REPLAY_PROJECT_ROOT` 缺失时逐链 skip 不计红 | 有影子根时全绿；skip 数可数 | CI 保编译 + 本机 nightly |
| 报告 | L3/L4 | l3_suite、PML 套件、corpus、对账报告 | 如实出报告 | 本机/专项，不挡门 |
| 环境 | — | 被 live/corpus/观测卡住的缺口（下表） | 每条有解锁条件与操作规程 | 本规格附录 A |

## Work Packages

### WP-T1 本机轨（无环境依赖，可直接做）

| # | 工作 | 归属 | 判据 |
|---|---|---|---|
| T1-1 | CT 45 格逐格盘点：14 类零覆盖逐类给出「lib 可测 / 回放可测 / 只能宏对或 live」分桶与落点映射，结果写回 `increment-change-types.md`（**已决**：分桶表先经用户过目，确认后才进 T1-2 落笔） | 规格内 | 零覆盖清单每类有归属桶与落点；分桶表经用户确认 |
| T1-2 | lib 可测桶的新测试落笔（按 T1-1 分桶结果） | 规格内 | 新测试绿；登记表补 `lib:`/`matrix:` 引用 |
| T1-3 | `partial` 6 条里本机能推的：F03 逐元素对拍补 leg、I 组 4 条重跑预算门后翻 `has` | 规格内 | 状态翻 `has` 或写明剩余环境依赖 |
| T1-4 | B07 收口：`wontfix`/`replaced-by-name-changed`（ADR-089；WP-F F-6 既定；**已决**：用户确认关单） | 规格内 | 登记表状态与 ADR-089 一致，todo −1 |

### WP-T2 加固轨（TH-* 余项）

| # | 工作 | 前置 | 判据 |
|---|---|---|---|
| T2-1 | TH-3 承接：另一会话 `#[test]` 拆分落笔后跑全量编译与逐用例列表 | 在途落笔 | `--list` ≥ 9 链；故意弄红一条其余照跑 |
| T2-2 | TH-4 登记表双向钉：`replay:` 引用与用例 `registry` 字段互查 | — | 负向两例能红；现状零不一致 |
| T2-3 | TH-5 CI 保编译：`offline-increment-regression` 加 `--test increment_replay`（skip 计数可见） | — | workflow 改动 + CI 绿 |
| T2-4 | TH-6 硬时延断言降为记录（D3） | — | 功能断言不含量化时延 |
| T2-5 | TH-7 `derive_config` 结构化 + 底本指纹（D4） | — | toml 解析而非逐行匹配 |
| T2-6 | TH-8 `record_identity` 唯一化 | — | 同 refno 多行不错位 |
| T2-7 | TH-9 `Run-L2Replay.ps1` 入口可用性 | TH-3 | 新缺省下八链全绿一次 |
| T2-8 | nightly 接线：`nightly-local.ps1` 跑 lib+registry+回放（影子根在则实跑；**已决**：只覆盖本机，常驻机参数化不做） | T2-1 | 脚本存在、文档化、本机跑通一次 |

注：TH-1 已落；TH-2（harness 提交）口令仍归用户，但**已授权**：TH-3 落笔后由我按 10-31 附录 A 做逐 hunk 归类核对并给出提交窗口建议（D6 推荐①：WP-A ⑫ 单独先提），实际 commit 仍需用户明确口令。

### WP-T3 回放承接（在途归属声明）

`tests/increment_replay/` 632 行未提交改动（`rooms_equal_fresh_init`、`rvm_compare` 等新断言、
`#[test]` 拆分）属另一会话工作线。本规格**只做承接检查点**：其落笔后（a）C08 rotate-chain
补 `registry` 引用并把 `partial`→`has`（WP-F F-1）；（b）预算门重跑。落笔前不动该目录。

### 附录 A 环境轨（每条含解锁条件）

| 案例 | 卡点 | 解锁条件 | 解锁后动作 |
|---|---|---|---|
| INC-A09 | 同值写回零重建，L3 | ~~E3D 隔离副本~~ | ✅ 2026-11-17 翻 has（lib 同值无差语义钉 + suite 5 对资产 2026-11-04 跑绿） |
| INC-B07 | 同路径换文件撤回待定 | ADR-089 已决 → wontfix | ✅ 已关单（T1-4） |
| INC-C05/C06 | 刚体便宜路扩展（NOZZ/只动方位） | ~~回放链或 L3 录制~~ | ✅ 2026-11-17 翻 has（lib 刚体拒/transform 语义钉 + suite 资产 2026-11-04 跑绿） |
| INC-C07 | 整 PIPE 拒走刚体路 | Paragon 语料（corpus） | 语料到位→对拍报告 |
| INC-C08 | rotate-chain 已录未跑 | 影子工程根（T3 承接） | 跑一次→partial→has |
| INC-D06 | ZONE 移/转 | ~~同上~~ | ✅ 2026-11-17 翻 has（lib 子树重建语义钉 + suite 两对资产实测） |
| INC-F03 | /tasks 与宏逐元素对拍 | ~~回放基线对拍数据~~ | ✅ 2026-11-17 翻 has（task-changes items 对拍脚本入 nightly live 轨） |
| INC-T04 | MERGE CHANGES S 端锚点 | ~~真 E3D MERGE 录制~~（ams7741 存量文件自带合并缺口） | ✅ 2026-11-17 翻 has：`ams7741-merge-window` 全绿；顺带修出两处真缺陷——apply_one/manual_update 模型基锚 Exact(被并会话) 停跑（改滑留存锚），startup 退化原因不落账（补 stdout+任务 warnings） |
| INC-G03 | PANE/FRMW→room_rebuild | ~~真机录制~~（隔离副本存量会话复用） | ✅ 2026-11-17 翻 has：`ams8000-room-structure-chain` 首跑全绿，三步 apply 房表==全新初始化 |
| INC-H03 | 一库失败不阻另一库 | ~~真机录制~~ | ✅ 已 has（ams8000-two-db-park-isolation 2026-11-17 绿） |
| INC-I01/02/04/05 | 预算门已挂未重跑 | ~~影子工程根跑一次~~ | ✅ 已 has |
| INC-I03/I06 | SYS 批次/点查预算 | ~~真机计时环境~~（amssys live 文件存量会话链可回放） | ✅ 2026-11-17 翻 has：`amssys-sys-batch` 实测 620/736ms ≤2000，`sys_batch_ms` 预算门 required；顺带修出两个真缺陷——meta 库模型覆盖门永假（`model_coverage_current` 对 `DataPhase::Meta` 早退）、harness 对 /dbnums 缺席的 meta 库直查水位表兜底 |
| INC-U01–07 | 原地宏对 P79–P85 | ~~DB_UserChanges 观测~~ | ✅ 2026-11-17 翻 has（lib 折叠/分桶语义钉 + P79–P85 实况全 passed） |
| core3d C3 组 e2e | 生成器→落库整条链 | live E3D | tests/*e2e*.rs 或录回放链 |
| core3d C2-4 旧粒度 | 九行五种队列表 | **不可解**——表已退役，语义迁移已落 | 不补（矩阵已改口 ◐ 语义迁移） |
| core3d C3-4 触发条件 | VIEW 无有效 IDLN 何时发生 | 仅在决定复现该分支时才需 live 抓 | 移植纪律下不需要（取证篇已记） |

## Boundaries

- **Always**：改完跑聚焦测试；落覆盖时同步 `increment-change-types.md`/`test-coverage.md` 与登记表；
  新测试遵守命名/注释/夹具约定；代码改动走 sigmap 四步（scaffold→verify-plan→verify-ai-output→review-pr）。
- **Ask first**：动 `tests/increment_replay/`（另一会话在途，落笔前零接触）；改 `.github/workflows/`；
  录制新语料/宏资产；翻任何 options 默认值（`model_xgeometry_gate`、`model_significant_over_point` 等）；
  TH-2 提交口令。
- **Never**：假设 CI 有 E3D/真机；把报告轨判据写进必绿门；接管或重写他人的未提交改动；
  `rm -rf` worktree/junction（拆 reparse point 先）；提交秘密/端点进仓。

## Success Criteria

1. `increment_cases.json`：todo 16 → 本机轨可关的全关（B07 wontfix、I 组按需翻 has），
   其余每条在附录 A 有解锁条件与下一步动作；`partial` 6 条同理。
2. CT 45 格：零覆盖 14 → lib/回放可测桶全落，其余映射到具体 suite/replay/live 资产（总表更新）。
3. TH-4~9 全关；TH-3 承接检查点过；nightly-local.ps1 存在且本机跑通一次。
4. 全量绿：`cargo test --lib`、`--test increment_cases_registry`、`pml_increment_contract` 全绿；
   有影子根时 `increment_replay` 12 链全绿。
5. 矩阵 M 组 26 条登记表引用持续绿（matrix: 落点不漂）。

## Out of Scope（Deferred → V2/其他立项）

- plant3d-web K 组前端联动（O6 裁判）——另案；
- vendor `e3d-model` 仓内工作——另案；
- CI 节点配置 E3D 许可证——环境升级决策，不押注；
- 变更类型总表扩格（新 CT 族）——有真实新类型时再做；
- 回放在途改动本身的完成——属另一会话，本规格只做承接。

## Open Questions

已决（2026-11-16 访谈）：B07 按 wontfix 关单；TH-2 授权评估但口令归用户；
nightly 只本机；CT 分桶先过目再落笔。其余留开：

1. **`AIOS_REPLAY_PROJECT_ROOT`**：影子根由谁维护/放在哪台机？L2 必绿判据依赖它存在。
2. **C2-4 旧粒度**确认「不补」——矩阵已改口 ◐ 语义迁移，要不要顺手把矩阵 ✅/◐ 状态再升一档？
