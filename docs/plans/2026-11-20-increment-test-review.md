# 增量更新自动化测试审核（2026-11-20）

> 只读审核。对象是 `refactor` 分支 HEAD `c54b0e5ed` 加工作区里尚未提交的改动：登记表 `tests/fixtures/increment_cases.json`（95 条）、回放 `tests/increment_replay/`（14 条链）、PML 宏套件 `scripts/e3d/increment_suite/`（143 条）、页面验收 K16–K32（`scripts/e3d/increment_suite/web/web-cases.json`，17 条）、CI `.github/workflows/windows-tests.yml`。
>
> 没改任何测试、登记表、CI 和产品代码；没起 E3D、后端和回放。回放、登记表、CI 的未提交改动和页面验收属于别的工作线，本文只给改法，由各自的负责人落地。
>
> 本机核对：契约 crate `pml_increment_contract` 经 `output\ops\with-build-lock.ps1 -Jobs 2` 跑 `cargo test`，17/17 过；登记表钉 `cargo test --test increment_cases_registry`（CI 同款特性）：6/6 过（09:29，日志 `.agent-tmp/incr-review-20261120/registry-test.log`）；登记表引用的 103 个 lib/matrix 测试逐个核过：都在、都是测试、6 个带 `#[ignore]`。

## 0. 结论

- 分层和判定的设计是对的：页面验收的判定函数 121 条自测都带反例；回放里有和整库重建、全新初始化逐条比的强用例；私有副本、影子工程根、0 请求到现网这些隔离纪律守得住。
- 现在能当回归门的只有 L0 / L1：lib 单测、登记表钉、4 个 planner 契约测试、db8000 便携用例、issue-019 回放。
- 登记表「92 条 has」说高了：全在未提交改动里；L3 层 13 条 has 里 11 条只有 lib 承载；I06 的承载不测时延。
- 回放在没有影子工程根时整体记作通过，接进 CI 后会永远是绿的。
- 「gen-model 输出对 E3D 真值」（变更类型总表的 ③）在总表上 45 类全空；唯一做了这件事的页面验收没接进登记表和总表，而且整套还是红的。

## 1. 现状

| 层 | 在哪跑 | 规模 | 能不能当门 |
|---|---|---|---|
| L0 lib 单测、登记表钉 | CI | 登记表引用 103 个 lib/matrix 测试 | 能 |
| L1 `tests/*.rs` 契约 | CI | `pipe26229_increment`、`equi_increment`、`hvac_bran_increment`、`ctray_increment` 等 | 能 |
| 契约 crate `pml_increment_contract` | 只在本机 | 17 条 | 没进 git、没接 CI（2026-11-24 已入库，并接入 `windows-tests.yml` 的 `offline-increment-regression`） |
| L2 回放 | 只在有影子工程根的机器 | 14 条链（5 条未跟踪） | 不能：缺环境即通过 |
| L3 PML 宏套件 | 真 E3D，私有副本 | 143 条：verified 14、macro_ok 68、known_gap 15、主清单旧格式 46 | 报告轨 |
| 页面验收 K16–K32 | 真 E3D + 隔离后端 + 页面 | 17 条，三轮都是退出码 1，只有 K30 全过 | 不能：#321 让结论每轮不同 |

## 2. 问题和改法

### 2.1 回放与登记表

涉及 `tests/increment_replay/`、`tests/fixtures/increment_cases.json`、`tests/increment_cases_registry.rs`、`.github/workflows/windows-tests.yml`。这些文件现在都有别的线未提交的改动；按完成规格（`docs/plans/2026-11-16-increment-test-completion-spec.md`），动 `tests/increment_replay/` 和 `.github/workflows/` 要先问用户。

**R1 回放「没跑当通过」（最先做，对应 TH-3）**

- `tests/increment_replay/main.rs` 第 622 行只有一个总测试 `replay_cases_land_in_sync_and_match_their_expectations`。读不到 `AIOS_REPLAY_PROJECT_ROOT` 时 `eprintln!` 一行后 `return`，cargo 记 passed。14 条链在同一个测试里循环，第一条 panic 后面全不跑。
- 未提交的 CI 步骤（`windows-tests.yml` 第 364–374 行）注释写「每条会话链 skip 并在日志里数得出」，现在的代码只打一行，做不到。
- 改法（不加依赖）：一个用例一个 `#[test]`，用宏展开并带 `#[ignore]`；本机用 `-- --include-ignored` 跑全量，CI 汇总行显示「14 ignored」而不是 passed；另加一条不要环境的钉，断言宏里的名单和 `cases/*.json` 一一对应。真跑时缺环境就 panic，不再静默返回。

```rust
macro_rules! replay_cases {
    ($($test:ident => $file:literal),* $(,)?) => {
        $(
            #[test]
            #[ignore = "要 AIOS_REPLAY_PROJECT_ROOT；本机用 --include-ignored"]
            fn $test() { run_named($file) }
        )*
        const DECLARED: &[&str] = &[$($file),*];
    };
}
```

- 验收：没有影子根时 `cargo test --test increment_replay` 的汇总是「N passed（自测）; 14 ignored」；有影子根时故意改坏一条用例的期望，只有那一条红、其余照跑。

**R2 未提交的那批要成批提交**

- 登记表里有 7 条引用指向还没进 git 的文件：INC-F03 的 `scripts/check_task_changes_parity.py`；INC-G03、H03、I02、I03、T04 的 5 个回放用例 json；INC-M23 的 `docs/evidence/2026-11-16-c3-4-idlist-active-static-verdict.md`。`resolve()`（`tests/increment_cases_registry.rs` 第 121 行）只查磁盘不查 git，本机看不出来；只提交登记表、不带这 7 个文件，CI 的登记表钉会红。
- 4 套新会话夹具（`tests/fixtures/sessions/` 下 ams7741-merge-chain、ams7997-plan-chain、ams8000-room-structure-chain、amssys-one-session-chain，合计约 30 MiB）没有被 `.gitignore` 挡住，而套件 README 第 59 行定的是「新录的链先用本机终稿，不打进仓库」。成批提交时要明确排除它们，或者先改这条规矩。
- 契约 crate `pml_increment_contract` 被完成规格列为必绿门，但整个没进 git；提交时一起接进 CI（独立 crate，本机连依赖编译 9 秒）。
- 提交前在干净检出（或 worktree）里跑一次登记表钉，确认不依赖未跟踪文件。

**R3 登记表「has」的口径**

- `has_fn`（第 90 行）只做子串匹配 `fn 名字(`：不看 `#[test]`、不看 `#[ignore]`，注释里的同名函数也能过。今天 103 个引用都是真测试，其中 6 个带 `#[ignore]`，CI 和 `cargo test --lib` 都不跑：D02、M25、M26 只有这一个承载；A08 另外只有脚本和夹具；C05 和 E04（corpus）各有一个。
- 层级和证据不配：L3 层 13 条 has 里 11 条（A09、C05、C06、D06、U01–U07）登记的承载只有 lib 单测。它们挂的执行资产是主清单里没有状态字段的宏用例（A09 五条、C05 一条、C06 两条、D06 两条），或原地宏 P79–P85（总表 §0 写着 apply 腿仍待校准）；真环境证据多是 11-04、10-29 的一次性实测，不能复跑。A09「预期 0 重建」的真环境证据是 E3D 侧 RVM 不变，证明不了 gen-model 没重建。
- I06（L2，房间点查 ≤100 ms）登记的 `room_lookup_marks_membership_disabled_instead_of_reusing_the_model_watermark` 不测时延，标题写着「可复跑的计时承载仍欠」，状态却是 has。
- 改法：
  1. 登记表钉按引用种类自动算出每条的「守门位置」：不带 `#[ignore]` 的 lib/matrix、`tests/*.rs` → CI；带 `#[ignore]` 的 → 本机真数据；`replay:` → 本机影子根；`script:` / `fixture:` → 手工。`scripts/increment_cases_report.py` 的汇总按这一列分开数，把「92 has」拆成「CI 守着多少、只能本机复跑多少」。
  2. 承载和判据对不上的降级：I06 → partial；L3 那 11 条要么补回放承载（见 S1），要么降 partial。
  3. `has_fn` 顺带要求函数前几行有 `#[test]` / `#[tokio::test]`，免得注释或同名普通函数顶数。

**R4 偏弱的回放用例**

- `ams7997-plan-chain`（4 步）、`amssys-sys-batch`（1 步）只断言任务状态和预算；`ams8000-catalogue-out-of-scope`、`ams8000-catalogue-stamp-only` 只有 init 一步。建议至少补 `unit_kinds` 和一处 `records_equal_to_step` 或 `rebuild_records_equal`，让它们在「任务成功但结果错」时会红。

### 2.2 PML 宏套件（`scripts/e3d/increment_suite/`）

- **S1** `macro_ok`（68 条）只说明宏在 E3D 里跑通、会话推进，不说明 gen-model 的增量结果对。把 macro_ok 升 verified 的路定下来：`New-SuiteReplayCase.ps1` 把跑出来的会话链转成回放用例，再由回放判。先做 L3 has 那 11 条挂的用例，正好补上 R3 缺的回放承载。
- **S2** 主清单 46 条没有 `status` 字段（状态在 `tty_test_status` 里），片段用 draft / macro_ok / verified / known_gap，登记表用 has / partial / todo / corpus / wontfix。建议主清单迁到片段的状态口径，契约 crate 和登记表钉按一套查。
- **S3** README 开头还写着 75 个宏、34 例、10-28 的 34/34，和现在的 143 例对不上。

### 2.3 页面验收 K16–K32（`scripts/e3d/increment_suite/web/`、`docs/plans/2026-11-18-increment-pml-web-acceptance-report.md`）

- **WEB-1** #321（取最新时版本表 404）落点随机，两轮 256 格里 19 格结论不同，同一条用例这轮记已知缺口、下轮记不过。修好之前把它单列，不让它盖住别的回归。
- **WEB-2** KG3（同库没改到的节点也跟着重载）在 30 条腿、58 格（W2、W5）上放行，「只重载该重载的」只在 K30 上真正生效。建议加一条专门用例：改一个节点，断言同库另一个已装节点没有信号；KG3 修好前这条预期红、修好后转绿，状态始终看得见。
- **WEB-3** PIPE-P 用 count-union（件数加总包围盒）：K24 / K25 增删成员、K26 换等级件这类件数或包络不变的错会漏。管道件导出补上能对上参考号（或名字加序号）的键，改逐件比；K26 的 `truth_compare` 也要核一遍。
- **WEB-4** 页面轨道没接进登记表、变更类型总表、`docs/specs/incr-gen-audit-aux/test-coverage.md`、`Invoke-SuiteAll.ps1`（四处 0 引用）。它的「场景 = E3D」是目前唯一的 gen-model 对 E3D 真值证据，应回填总表 ③ 和对应 INC 条目。

### 2.4 043（库连接中途断开）

- 14 条回放的故障开关只有 `fail_roots`、`AIOS_TEST_FAIL_DATA_ENDS`、`kill_on_log`（杀的是服务），没有「停库」。已在 `specs/043-db-link-loss-fail-fast/tasks.md` 加 T609：给回放加「日志出现某句时停掉本次运行的 surreal、隔 N 秒再起」的步骤开关和一条断库链，登记进登记表；等回放那边落地、问过用户再动。

## 3. 做得好的，保留

- 页面验收判定函数 121 条自测，每个看点都有反例。
- 回放 harness 对拼错的键报出路径（`unknown_case_keys_are_reported_with_their_path`），对 junction / 硬链接写穿真工程有防护（`clear_for_replay_init`）。
- 强回放用例：`ams8000-equi-rotate-chain`、`ams8000-equi-room-cross` 和整库重建逐条比；`ams8000-room-structure-chain` 和全新初始化比；`ams8000-two-db-park-isolation` 验了一个库失败不连坐另一个。
- 隔离：宏只认带 `.private-copy.json` 的私有副本；页面验收发往现网的请求 0 个，29 次复原全部核过。

## 4. 建议的先后

1. R1：回放拆测试、缺环境可见。
2. R2：成批提交，契约 crate 接 CI。
3. R3 与 S1 一起做：登记表口径，macro_ok 升 verified 的路。
4. WEB-1 到 WEB-4。
5. 043 开工时做 T609。

## 5. 这次没做的

- 没跑 `cargo test --lib`、回放、宏套件、页面验收：第一项和这次结论关系不大，后三项要影子工程根或 E3D，E3D 正被页面验收那条线占着。
- 没改任何测试、登记表、CI 和产品代码。
