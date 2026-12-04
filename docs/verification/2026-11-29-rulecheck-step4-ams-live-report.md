# 规则校验 Step 1–4 隔离 AMS 实例全套前后对比验证报告

- **验证日期**：2026-11-29
- **隔离运行栈**：`D:\work\plant-code\old\_scratch\rulecheck-v411`（SurrealDB `127.0.0.1:8039`、后端 `127.0.0.1:8032`，未触碰共享联调端口）
- **基线版本**：`cursor/rule-check-copy-tag-6f6f`（`#411` 2026-11-27 实测产物 `target/v411/`）
- **当前版本**：`cursor/rule-check-step4-audit-fixes-1918`（汇聚 Step 1–4 全部后端修复，实测产物 `target/v411-step4/`）

---

## 1. 全项目五路主入口前后总表

| 运行入口 | 基线耗时 | 当前耗时 | 规则数 | 有检出规则数（前 → 后） | `violation_total` 合计（前 → 后） | 截断规则数（前 → 后） | 核心变化说明 |
|---|---:|---:|---:|---|---|---|
| `GET /rule-check/run`（空间包围盒） | 68.4 s | **59.9 s** | 82 | 41 → 41 | 91,242 → **91,915** | 17 → 17 | `#422` 补回 `dedup_pairs` 被遮挡次近违规，叠加 `#412` 同属主分支接头相碰免报 |
| `GET /rule-check/run?precise=1`（精确复核） | 200.8 s | **167.7 s** | 82 | 41 → 41 | 48,469 → **49,681** | 11 → 11 | `#421` 无序对去重将精算对数 **297,176 → 257,883（-13.2%）**，耗时缩短 **33.1 s**；`#422` 统计精确闭合 |
| `GET /rule-check/bran/run-all`（全项目 BRAN） | 11.7 s | **8.4 s** | 19 | 7 → **11** | 1,071 → **1,135** | 0 → 0 | `#416` 解锁 13 根风管 BRAN（4 条通风规则首次真实命中），**失败数 107 → 0**（94 根缺失外部库拆入 `brans_missing_db`） |
| `GET /rule-check/rooms/run`（房间规则） | 12.0 s | **11.6 s** | 21 | 0 → 0 | 0 → 0 | 0 → 0 | `#413` 输出完整 `diagnostics` 识别统计，并实测验证 `rule_check.toml` 热加载生效 |
| `GET /rule-check/attrs/run`（属性规则） | 14.5 s | **20.2 s** | 21 | 7 → 7 | 7,115 → **3,011** | 3 → **2** | `#414` + `#418` 消除 **4,104 条**段级重复与贴墙/环墙假阳性（**-57.7%**） |

---

## 2. 分工单实测核验明细

### 2.1 `#421` + `#422`：精确复核无序对去重、闭合计数与次近违规保留
- **无序对去重（`#421`）**：
  - 响应 `precise_status = "full"`，跨规则去重后实际求交无序对 `precise_pairs_total` 由 **297,176 对降至 257,883 对**（减少 **39,293 对 / 13.2%** 重复射线求交），整轮精确复核墙钟耗时由 **200.8 s 降至 167.7 s**。
- **计数严格闭合（`#422`）**：
  - 对全部 73 条可精算规则逐条校验 `kept + dedup_merged + cleared == aabb_findings` 且 `kept == violation_total`：**不一致条数 = 0**。
  - 全量汇总：`aabb_findings (94,237) == kept (49,567) + dedup_merged (2,596) + cleared (42,074)`，彻底消除此前 `94,179 - 41,943 = 52,236 != 48,469` 的 3,767 条对账缺口。
- **互检规则次近违规保留（`#422`）**：
  - 修复 `dedup_pairs` 仅检查最近单候选被吞掉的问题后，真实次近违规得以保留（如 `hyd-001-4` 精算保留 `2,909 → 3,300`、`layout-005` `2,905 → 3,296`、`elec-006` `923 → 1,016`、`elec-004` `334 → 363`）。

### 2.2 `#412`：同 `PIPE` / `HVAC` 属主分支件接头相碰免报
- 在保留次近违规的同时，同一 `PIPE` / `HVAC` 名下经 `BRCO` / `TEE` / `OLET` / `THRE` / `CROS` 接出的分支接触（`≤ 1.0 mm`）按真实表面距免报：`hvac-001` 精确复核剔除数由 `650` 增至 **`714`**，`layout-005` 精确复核剔除数由 `5,220` 增至 **`5,245`**。

### 2.3 `#416` + `#423` + `#422`：风管 BRAN 独立建链、缺失库拆分与 `respect_scope=1`
- **全量 `bran/run-all`（`#416`）**：
  - `brans_total = 1,491`，`brans_checked` 由 `1,384` 升至 **`1,397`**（新增 13 根 HVAC 风管 BRAN 成功建链评测），`brans_missing_db = 94`，**`brans_failed = 0`**（基线为 107）。
  - 4 条通风 BRAN 规则在真实 AMS 风管上首次全部跑通：
    - `hvac-017`（风管连接件一致性）：`checked_pairs = 99`，`violations = 45`
    - `hvac-018`（风管末端封堵或风口）：`checked_pairs = 13`，`violations = 8`
    - `hvac-020`（矩形风管三通倒角）：`checked_pairs = 7`，`violations = 6`
    - `hvac-021`（矩形风管弯头内弧半径）：`checked_pairs = 20`，`violations = 5`
- **按严重度/最差裕量排序（`#422`）**：`hyd-007` 首条违规 `margin_mm = -1050.0`、`hvac-017` 首条 `margin_mm = -356899.0`，确保超 500 条截断时最严重违规定位在最前。
- **遵守仪表管范围（`#423`）**：请求 `/api/v1/rule-check/bran/run-all?rules=inst-024,inst-025,inst-027,hyd-007&respect_scope=1` 时，`inst-024`/`025`/`027` 在非仪表管区域均返回 `checked_pairs = 0, violations = 0`，而同批 `hyd-007` 正常返回 `checked_pairs = 2,912, violations = 228`。

### 2.4 `#415` + `#420`：空间规则与 `bran/run-all` 按 `SITE` / `ZONE` 范围收窄
- **`scope=24381/46775`（`SITE /1CAM-HVACHB`）**：
  - 空间规则：`hvac-001` 违规由全库 `2,505` 收窄为 **`18`**，`layout-001` 由 `14,152` 收窄为 **`19`**，`layout-005` 由 `8,812` 收窄为 **`5`**；
  - `bran/run-all`：`brans_total` 由全库 `1,491` 收窄为 **`1`**（`brans_checked = 1, brans_failed = 0`）。
- **`scope=24383/73927`（`SITE /1RCV-PIPEBJ`）**：
  - 空间规则：`layout-001` 收窄为 **`2,213`**，`layout-005` 收窄为 **`1,220`**；
  - `bran/run-all`：`brans_total` 收窄为 **`236`**（`brans_checked = 236, brans_failed = 0`）。

### 2.5 `#413`：房间规则识别诊断与 `rule_check.toml` 按项目配置
- 默认无配置文件时，`GET /api/v1/rule-check/rooms/run` 返回完整诊断：
  - `rooms_total = 211`，`rooms_with_bounds = 201`，`rooms_with_items = 201`，`equipments_in_rooms = 1,107`，`cabinets_matched = 0`，`batteries_matched = 0`，`transformers_matched = 0`，`electrical_rooms_matched = 0`；
  - `top_equipment_suffixes`：`MT(187)`、`ZZZL(87)`、`CQ(72)`、`BC(49)`、`MP(42)`、`MN(40)`、`PJ(21)`、`SM(18)`、`MC(15)`、`YZ(13)`。
- 现场临时放置 `work/backend/rule_check.toml`（`[rooms]` 映射房间关键字与 `MT`/`CQ`/`BC` 后缀）热加载验证（无需重启进程）：
  - `electrical_rooms_matched = 201`，`cabinets_matched = 259`，`batteries_matched = 49`，检出 `56,448` 条结果；验证后已移除临时配置文件恢复默认态。

### 2.6 `#414` + `#424` + `#418`：属性规则修正前后对比

| 规则 ID | 关联工单 | 基线 `checked_items` | 基线 `violation_total` | 当前 `checked_items` | 当前 `violation_total` | 结论说明 |
|---|---|---:|---:|---:|---:|---|
| `elec-026` | `#414` | 7,737（逐段） | 4,039（截断） | **1,469**（按 BRAN + 孤立件） | **124**（不截断） | 消除 **3,915 条（-96.9%）** 桥架子段重复报错 |
| `hvac-028` | `#418` | 75 | 75（100% 报警） | **75** | **29** | 识别 `PURP=SUPP` / `/MDS/` 结构支吊架后，**46 台已有支架风阀正常通过**，且房间正体积 `PANE` 不误放行 |
| `elec-038` | `#418` | 196 | 162（128 条 0mm + 34 条 20mm） | **255** | **19** | 补入 CNPE `JGOBJBASE` 标准埋件（+59 个）与 `PFIT` 实体套管，改算宿主墙四边面内边距并跳过环形墙（`FUNC=RING`）大包围盒，消除全部 0mm/20mm 假阳性 |
| `inst-020` | `#424` / `#425` | 0 | 0 | 0 | 0 | `EQUI` 并集已接入 `attr_rules`，AMS 因仪控 `SITE` 命名为 `/1PTU-INST23`（非 `INSTHB`）留由 `#425` 跟进 |
