# Spec 047 本机门禁与验收记录（2026-11-24）

- **工作区**: `D:\work\plant-code\old\wt91-collab-gm\gen-model`
- **分支**: `feat/047-collab-topology`

## 1. 本机构建与自动化测试门禁

1. **网页拼装与静态校验**：
   - `node tools/deploy-dash/web/build/build.js --write`：通过（0 未通过、0 提醒）。
   - `node tools/deploy-dash/web/build/build.js --check`：磁盘 `tools/deploy-dash/deploy-agent/src/dashboard.html` 与组装产物逐字节一致。
2. **网页单元测试**：
   - `node tools/deploy-dash/tests/web-unit.js`：全部通过（含 046 组网编排/重试/轮换、047 M1 静态拓扑 31 条单测、047 M3 实况合并/事件重放/降级/轮询间隔/减少动效、047 M4 4 步向导单测）。
3. **协议与部署代理测试（经 `with-build-lock.ps1`）**：
   - `cargo test --manifest-path tools/deploy-dash/Cargo.toml -p deploy-dash-proto`：全部通过（含 `collab-activity.json` 夹具校验与 51 项路由覆盖）。
   - `cargo test --manifest-path tools/deploy-dash/Cargo.toml -p deploy-agent --lib collab`：通过（含 12 秒周期 `mock_activity` 阶段推进单测）。
   - `cargo test --manifest-path tools/deploy-dash/Cargo.toml -p deploy-agent --test collab_api`：全部通过（含 `/v1/collab/activity` 转发、查询串透传、超时与 `setup_mode_fallback`）。
4. **后端中继与控制面测试（经 `with-build-lock.ps1`）**：
   - `cargo test --lib relay::activity`：3/3 通过（阶段序列化、`InFlightGuard` 槽位保护、字节进度单调性）。
   - `cargo test --lib relay::cba::tests`：7/7 通过（含 `clone_progress_counts_are_monotonic_and_capped` 与 `clone_reports_source_progress_up_to_the_archive_size`）。
   - `cargo test --lib web_service::collab::tests`：20/20 通过（含 `activity_rejects_non_loopback`、`activity_rejects_recent_outside_1_to_50`、`activity_without_sqlite_is_empty`、`activity_reports_inflight_published_and_landed`、`dbnum_reads_the_first_number_and_increment_matching_follows_the_spec`、`activity_http_large_archive_clone_records_at_least_three_monotonic_percentages`）。

## 2. 成功标准（SC-1 – SC-10）对照

| 编号 | 标准 | 本机验证结论 |
|---|---|---|
| SC-1 | 发布方提交新会话后，面板在 5 秒内出现这次同步 | 通过（拓扑视图每 2 秒轮询 `activity`，`liveMerge` 即时合成发布与在途批次） |
| SC-2 | 阶段顺序正确、不回退；小文件没抓到在途时也完整重放一遍 | 通过（`web-unit.js` 验证乱序快照下阶段与百分比单调不回退；未抓到在途直接 `landed` 时 `liveEvents` 补齐 `publish,broadcast,download,landed` 四步重放） |
| SC-3 | 大文件全量下载期间百分比单调上升 | 通过（`web_service::collab::tests::activity_http_large_archive_clone_records_at_least_three_monotonic_percentages`、`relay::cba::tests::clone_reports_source_progress_up_to_the_archive_size` 验证 512 KiB 多块真实 HTTP 下载期间百分比单调上升且至少出现 3 个不同值） |
| SC-4 | 增量任务入队后节点活动行显示其状态并能跳到该任务 | 通过（`web_service::collab::tests` 与 `web-unit.js` 验证 `TaskRegistry` 关联及 `go-task` 跳转） |
| SC-5 | 老后端或老代理下页面不报错，按降级规则显示并给出一行说明 | 通过（`liveFallback` 单测验证缺失 `collab.activity.v1` 时退回 `inbox` 摘要并输出降级说明） |
| SC-6 | `activity` 非回环来源回 403；哨兵秘密在应答里命中 0 次且无 `t=` | 通过（`activity_rejects_non_loopback`、`activity_reports_inflight_published_and_landed` 与 `liveFallback` 单测验证） |
| SC-7 | 页面不可见时实况请求为 0；可见时每成员每 2 秒 1 个 `activity` 请求 | 通过（`livePollMs` 与 `collabRefreshLiveOnly` 验证） |
| SC-8 | 8 成员 4 机器的布局单测无重叠；现有网页单测、代理测试全过 | 通过（`topoLayout` 8 成员 4 机器 `fitReport` 为空，`web-unit.js` 与 `collab_api` 全绿） |
| SC-9 | 开了「减少动态效果」后没有动画 | 通过（`a2-extra.css` `@media (prefers-reduced-motion: reduce)` 与 `.ct-reduced-motion` 禁用动画） |
| SC-10 | 向导改版后，046 的 SC-8、SC-9 走查仍通过 | 通过（`web-unit.js` 046 全部向导编排、单成员失败重试、轮换测试通过，双 `--mock` 代理浏览器走查通过） |

## 3. 本机双 `--mock` 代理浏览器走查与截图

已使用 `deploy-agent-dev.exe --mock --fixture running_healthy` 启动双站点（`127.0.0.1:18871`、`127.0.0.1:18872`）并在无头 Chrome（1440×920）下走通完整流程，运行期 `Runtime.exceptionThrown = 0`，截图存档于本目录：

- `collab-047-wizard-1-members-broker.png`：4 步向导第 1 步（成员与 broker 合一、版本一致性检查条）。
- `collab-047-wizard-2-overlap.png`：4 步向导第 2 步（两成员同勾 7997 时卡片标红 `需修正`、右栏 6 项前置校验标出 `自有库两两不重叠：不过`、右栏下方实时渲染「将组成的网」拓扑预览）。
- `collab-047-wizard-2-ok.png`：4 步向导第 2 步（修正为 7997 / 8000 后 6 项前置校验 `全部通过`）。
- `collab-047-wizard-3-precheck.png`：4 步向导第 3 步（掩码密钥卡 + 逐台预检表 + 右栏下发步骤与放行端口提示）。
- `collab-047-wizard-4-deploy.png`：4 步向导第 4 步（逐个成员四步流水线进度标签 + 收敛横幅 + 右栏收敛与证据）。
- `collab-047-overview.png`：入口总览（S15：4 张汇总指标卡 + 协同组卡片 + 可组网工程表 + 右栏 broker 主机卡与防火墙命令）。
- `collab-047-status-list.png`：组状态列表视图（S20）。
- `collab-047-status-topo-live.png`：组状态拓扑与同步实况视图（S23/S24：broker 星形控制面、机器分组框、CBA 下载连线、节点活动行与进度条、右栏「正在同步」五段进度、底部「实况 · 每 2 秒」状态条与 10 分钟 20 格时间轴）。
