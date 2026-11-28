# Spec 047 — 异地协同拓扑与同步实况

- **状态**: 定稿（2026-11-24）
- **前置规范**: `specs/046-collab-networking/spec.md`（M0–M6 已验收）
- **设计稿**: `specs/047-collab-topology-live/design/S15–S25`（来自 Pencil 画板）
- **分支**: `feat/047-collab-topology`

---

## 1. 目标

在 `specs/046-collab-networking` 已完成的异地协同能力之上，把部署面板的「异地协同」页升级到 Pencil 设计稿 S15–S25：

1. **组状态新版式与静态拓扑（S20–S23）**：顶部指标卡 + 左列成员卡（列表 / 拓扑切换，记住上次选择）+ 右列「最近同步」与「组定义」；按机器分组展示 broker 控制面与成员间 CBA 下载数据面，标出死信/滞后红线，点击连线弹出详情条与一键重试/推送。
2. **同步实况（S24–S25）**：动态展示每次增量同步正在传什么（库号、会话号从几到几、CBA 大小、阶段与下载百分比、元素变更数、落盘后触发的自动增量状态），附右栏「正在同步」五段进度与底部近 10 分钟时间轴。
3. **入口总览与 4 步组网向导（S15–S19）**：入口页升级为协同组卡 + 可组网工程表 + broker 主机卡；向导由 5 段合并为 4 步，第 2 步并入实时前置校验和「将组成的网」拓扑预览，编排顺序与 046 接口调用不变。

---

## 2. 已确认的关键决定

1. **推进顺序**：先组状态新版式与静态拓扑（M1），并行做后端与代理 `activity` 接口（M2），再接同步实况（M3），最后做入口与向导改版（M4），终验（M5）。
2. **内容粒度**：库号、会话号区间（`sesno_from → sesno_to`）、CBA 字节数、阶段与下载字节进度、元素变更数（`inserted / deleted / modified`）；不做参考号清单。
3. **数据通道**：后端新增只读回环路由 `GET /api/v1/collab/activity`；代理加转发路由 `GET /v1/collab/activity` 与能力名 `collab.activity.v1`；老后端或老代理自动降级（改用 `inbox` + `status`，不显示百分比/大小/变更数/增量状态，并在实况条写一行说明）。
4. **刷新方式**：轮询。拓扑视图打开且页面可见时每 2 秒；其余沿用 10 秒；页面不可见时暂停。广播动画按事件时间戳事后重放。
5. **增量联动**：后端在 `activity` 里直接附带每次落盘对应的增量状态与任务号，与 `/api/v1/tasks` 同源（读 `TaskRegistry::global()` 的 `data_batch` 记录）。
6. **默认视图**：默认列表，`localStorage` 记住上次选的视图。
7. **规模上限**：自动布局支持最多 8 个成员、4 台机器（机器横排、超 4 台换行）；超过时提示改看列表。
8. **向导合并**：合并为 4 步（① 成员与 broker → ② 分库与地址含实时校验与预览 → ③ 预检 → ④ 下发并激活），编排与 046 第 8.4 节一致。

---

## 3. 技术核实（M0）

- **发布台账写入点**：`src/relay/file_sync.rs` 的 `MqttFilePublisher::publish_source_files` 在发布成功后为每个文件写入 `Direction::Outbound` 台账行（`e3d_sync_ledger`），包含 `file_name`、`sesno_from`、`sesno_to`、`diff_inserted`、`diff_deleted`、`diff_modified`、`verify_status`、`created_at`。CBA 字节大小可由 `RelayPaths.archives` 中对应版本化文件 `cba_file_name(file_name, sesno_to)` 的 `metadata().len()` 读出（文件已清理时为 `null`）。
- **增量状态来源**：`crate::data_interface::task_registry::TaskRegistry::global().list(None, Some("data_batch"), 160)` 与 `GET /api/v1/tasks` 同源。每条 `TaskEntry` 带 `task_id`、`dbnum`、`state`（`Queued / Running / Succeeded / Partial / Yielded / Failed`）、`start_sesno`、`end_sesno`、`created_at`。对一条落盘记录 `(dbnum, sesno, finished_at)`：
  - 优先匹配 `dbnum` 相同且 `start_sesno <= sesno <= end_sesno` 的最近一条 `data_batch` 任务；否则匹配 `dbnum` 相同且 `created_at >= finished_at` 的最早一条。
  - 状态映射：`Queued | Yielded → queued`，`Running → running`，`Succeeded → done`，`Failed | Partial → failed`；未找到时若距 `finished_at` 不足 60 秒返回 `waiting`，否则返回 `unknown`。

---

## 4. 新增接口契约（只加不改）

### 4.1 后端 `GET /api/v1/collab/activity?recent=<1–50，缺省 20>`

- **访问控制**：同 046 控制面路由，只收回环（非回环回 403 `collab.loopback_only`）。
- **参数校验**：`recent` 超出 `1..=50` 回 400 `collab.invalid_param`。
- **脱敏**：不返回任何 URL 查询串、口令或共享密钥。
- **应答 200**：

```json
{
  "generated_at": "2026-11-24T07:52:08Z",
  "location": "ding-scb",
  "queued": 0,
  "in_flight": {
    "inbox_id": "uuid",
    "from": "yi-scb",
    "file_name": "scb6000_0001",
    "dbnum": 6000,
    "sesno": 113,
    "stage": "download",
    "started_at": "2026-11-24T07:52:05Z",
    "attempt": 1,
    "bytes_done": 2604000,
    "bytes_total": 4200000
  },
  "published": [
    {
      "at": "2026-11-24T07:52:05Z",
      "file_name": "scb6000_0001",
      "dbnum": 6000,
      "sesno_from": 112,
      "sesno_to": 113,
      "cba_bytes": 4200000,
      "diff": { "inserted": 3, "deleted": 0, "modified": 12 },
      "status": "ok"
    }
  ],
  "landed": [
    {
      "inbox_id": "uuid",
      "from": "yi-scb",
      "file_name": "scb6000_0001",
      "dbnum": 6000,
      "sesno": 113,
      "received_at": "2026-11-24T07:52:05Z",
      "finished_at": "2026-11-24T07:52:08Z",
      "outcome": "landed",
      "error": null,
      "next_retry_at": null,
      "increment": { "state": "queued", "task_id": "t-123" }
    }
  ]
}
```

- `in_flight`：没有正在处理的收件箱行时为 `null`；`stage` 取 `judge` / `download` / `verify` / `swap`；`bytes_total` 未知时为 `null`。
- `published`：取自只读打开的 `relay.sqlite` 表 `e3d_sync_ledger`（`direction = 'outbound'`，按 `created_at DESC LIMIT recent`）；没配置或库不存在时为空数组。`diff` 在无 diff 数据时为 `null`。
- `landed`：取自 `relay_inbox`（`state IN ('done','dead','pending')` 且有完成或重试记录，按 `updated_at DESC LIMIT recent`）。`outcome` 映射：`done` 且 `last_status = 'skipped'` → `skipped`，其余 `done` → `landed`；`dead` → `dead`；`pending` 且 `attempts > 0` → `retrying`。`error` 经 `redact_url_queries` 脱敏。

### 4.2 代理与协议

- 能力名：`CAP_COLLAB_ACTIVITY = "collab.activity.v1"`，与 `collab.v1` 一并出现在 `/v1/info` 的 `caps` 中。
- 路由：`GET /v1/collab/activity`（及 `/v1/sites/<名>/collab/activity`），原样转发查询串至 `/api/v1/collab/activity`，超时 10 秒，不记审计。
- `setup_mode_fallback` 业务字段名单补充：`in_flight`、`published`、`landed`。
- 模拟后端（`--mock`）：返回随时间推进的 `activity` 模拟数据，用于无真机时的动效走查。

---

## 5. 前端结构与降级规则

- 保持现有 `tools/deploy-dash/web/build/j-collab.js` 的编排与状态逻辑，新增两个模块并在 `build.js` 的 `JS_MODULES` 中登记：
  - `j2-collab-topo.js`：静态拓扑纯函数（`topoLayout`、`topoEdges`、`topoEdgeState`）与按 key 打补丁的 SVG + HTML 拓扑渲染。
  - `j3-collab-live.js`：实况合并纯函数（`liveMerge`、`liveEvents`、`livePollMs`、`liveFallback`）、连线动效、节点活动行、右栏「正在同步」、底部实况条与近 10 分钟时间轴。
- **降级规则**：若任一成员所在代理未报 `collab.activity.v1` 或后端回 404/501，面板对该成员改用 `inbox` + `status` 拼出降级条目（无字节百分比、无发布大小与变更数、无增量状态），并在实况条给出一行说明。
- **减少动态效果**：`matchMedia('(prefers-reduced-motion: reduce)')` 生效或页面不可见时，不播飞点与虚线流动动画，仅更新颜色、阶段与数字。

---

## 6. 成功标准（SC-1 – SC-10）

| 编号 | 标准 | 验收方式 |
|---|---|---|
| SC-1 | 发布方提交新会话后，面板在 5 秒内出现这次同步 | 模拟走查 + 腾讯云 TTY |
| SC-2 | 阶段顺序正确、不回退；小文件没抓到在途时也完整重放一遍 | `web-unit.js` + 模拟走查 |
| SC-3 | 大文件全量下载期间百分比单调上升，至少出现 3 个不同值 | 后端测试 + 腾讯云大文件全量 |
| SC-4 | 增量任务入队后 5 秒内，节点活动行显示其状态并能跳到该任务 | 后端单测 + 腾讯云 TTY |
| SC-5 | 老后端或老代理下页面不报错，按降级规则显示并给出一行说明 | `web-unit.js` + 模拟走查 |
| SC-6 | `activity` 非回环来源回 403；哨兵秘密在应答里命中 0 次且无 `t=` | 后端接口测试 |
| SC-7 | 页面不可见时实况请求为 0；可见时每成员每 2 秒 1 个 `activity` 请求 | `web-unit.js` |
| SC-8 | 8 成员 4 机器的布局单测无重叠；现有网页单测、代理测试全过 | `web-unit.js` + `cargo test` |
| SC-9 | 开了「减少动态效果」后没有动画 | CSS + 模拟走查 |
| SC-10 | 向导改版后，046 的 SC-8、SC-9 走查仍通过 | `web-unit.js` + 走查 |

---

## 7. 不在范围内

- 台账查看页、健康矩阵、告警中心、参考号（RefNo）清单。
- 服务端推送（SSE / WebSocket）。
- 桌面端（gpui）界面。
- 修改 046 第 8 节既有字段名与错误码。
