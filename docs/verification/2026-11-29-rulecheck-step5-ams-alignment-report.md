# 规则校验 Step 5（`#425`–`#428`）：AMS 识别与存储口径对齐实测报告

- **验证日期**：2026-11-29
- **分支**：`cursor/rule-check-step5-ams-alignment-1918`
- **隔离运行栈**：`AvevaMarineSample-rulecheck-v411`（SurrealDB `127.0.0.1:8039` + 后端 `127.0.0.1:8032`，实测产物 `target/v411-step5/`）

---

## 1. 全项目规则激活覆盖变化总览

| 评测族 | 总规则数 | `#411` 基线有检出规则 | Step 4 有检出规则 | Step 5 有检出规则 | 新增真实激活说明 |
|---|---:|---:|---:|---:|---|
| 空间规则 (`GET /rule-check/run`) | 82 | 41 | 41 | **53（+12）** | 解锁 3 条保温规则（`#426`）+ 8 条仪表管规则（`#425`）+ 负实体孔洞（`#428`） |
| BRAN 规则 (`GET /rule-check/bran/run-all`) | 19 | 7 | 11 | **15（+8 较基线）** | Step 4 解锁 4 条风管规则（`#416`）+ Step 5 解锁 6 条有受检对的仪表管规则（`#425`，其中 4 条有检出） |
| 属性规则 (`GET /rule-check/attrs/run`) | 21 | 7 | 7 | **12（+5）** | 解锁 `elec-013`（`#427`）、`hvac-008`/`hvac-022`（`#428`）、`inst-020`/`inst-031`/`inst-032`（`#425`+`#426`） |

---

## 2. 四张工单实测明细

### 2.1 `#427`：`elec-013` S2 型支吊架对齐 Dabacon `GTYP` 与 `POSS` / `POSE`
- **修复内容**：
  - `spatial_query::named_attr_to_string` 支持 `Vec3Type` 与 `F32VecType` 格式化；
  - `elec-013` 同时读取 `GTYPE` / `GTYP` 与 `POSSTART` / `POSS`、`POSEND` / `POSE`，按 `#243` 沿方钢轴向投影计算自由端（`POSS`）到最外侧托臂根部（`BEAM.POSS`）距离，避免将天花板/地面埋件锚固端（`POSE`）误判为超限。
- **AMS 实测**：
  - `checked_items`：**`0 → 95`**（含方钢与托臂完整配对的 S2 支吊架 `STRU`）；
  - `violation_total`：**`1`**（`24383/97097` 实测 `110.0 mm > 100 mm`，其余 94 组均 `≤ 100.0 mm` 正常通过）。

### 2.2 `#428`：`hvac-008` / `hvac-022`（及孔洞集）补充墙板负实体孔洞采集
- **修复内容**：
  - 新增 `load_negative_openings`：扫描墙/板构件名下的 `NBOX` / `NCYL` / `NXTR`，经 `e3d_model::transform::world_matrix` 计算世界包围盒；
  - 过滤建筑级大尺度布尔挖空（如直径 `33 m` 的安全壳环形楼板掏空 `NCYL 24381/38285`），并将超长 CSG 冲孔射线（如 `17496/127774` `HEIG=3.2e14 mm`）裁剪至宿主墙板包围盒内；
  - 兼容读取带冒号前缀的 `:JGOBJBASE` 与 `JGOBJBASE`。
- **AMS 实测**：
  - `hvac-008`：`checked_items` **`0 → 9`**，`violation_total = 0`（9 个空 `VV` 孔洞距地面均 `≥ 2000 mm`）；
  - `hvac-022`：`checked_items` **`0 → 9`**，`violation_total = 9`（如 `24381/10734` 等空 `VV` 转送孔洞周边 51 mm 缺 `MESH` 风口）；
  - 联动收益：`elec-038` 精准捕获预埋件贴近楼板 `NBOX` 孔洞的真实违规（如 `17496/130429` 距 `NBOX 17496/123423` 仅 `12.2 mm`、`17496/130441` 距 `NBOX 17496/123284` 仅 `46.7 mm`），空间规则 `hvac-009`（38 条）、`hvac-010`（865 条）同步覆盖负几何孔洞。

### 2.3 `#426`：管道隔热层接入 E3D `BRAN.ISPE` 保温规范厚度解析
- **修复内容**：
  - 当直读 `INSU` 为空或 0 时，按 `SPEC -> SELE(TYPE=INSU) -> SELE(TEMP) -> SPCO(PBOR) -> CATR(SCOM).PARA[0]` 解析径向保温层厚度 `0.5 * PARA[0]`（`Core3D!pplib/CGETOD` 中 `IPAR[1]` 为直径增量 `2 × 厚度`），并按 `lineage_epoch` 做进程级 `DashMap` 缓存。
- **AMS 实测**：
  - `hyd-001-5`（保温管道净距）：`0 → 2,243`（精确复核剔除 `832`，保留 **`1,388`**）；裸管规则 `hyd-001-4` 对应由 `9,007` 收敛至 `6,526`；
  - `elec-001`（桥架与热力保温管平行净距）：`0 → 212`（精确复核保留 **`172`**）；
  - `elec-002`（桥架与保温管交叉净距）：`0 → 217`（精确复核保留 **`155`**）。

### 2.4 `#425`：仪控与电气 `SITE` / `ZONE` 命名约定可配置并兼容 CNPE 命名
- **修复内容**：
  - 新增 `ScopeNamingConfig`（支持在 `rule_check.toml` 的 `[scope_naming]` 段按项目覆盖并按文件 `mtime` 自动热加载），缺省同时兼容 `*INSTHB`/`*INST*`/`仪控*` SITE、`*ITUB`/`*-ITUB-*`/`*-YK-TUBE` ZONE、`NPIC-EM`/`仪表`/`传感器`/`温度计` 设备 ZONE 与 `*ELECHB`/`*ELEC*` SITE。
- **AMS 实测**：
  - **空间规则（10 条中 8 条检出真实数据）**：`inst-005`(755 / 精算 527)、`inst-006`(4,129)、`inst-007`(3,462 / 精算 1,199)、`inst-008`(479 / 精算 266)、`inst-010`(1,154 / 精算 814)、`inst-011`(342)、`inst-012`(164 / 精算 117)、`inst-021`(479)；`inst-004` 与 `inst-009` 因无跨安全列违反或无保温设备贴近而为 0。
  - **属性规则（3 条全部激活）**：`inst-020`（`checked_items = 473, violations = 471`，内层循环改为 AABB 先行短路并排除 `SBFR *-VOLU` 房间正体积块）、`inst-031`（`checked_items = 94, violations = 1`）、`inst-032`（`checked_items = 26, violations = 26`）。
  - **BRAN 规则（7 条中 6 条产生真实测对）**：`inst-024`(1,700 对 / 862 违规)、`inst-025`(2,184 对 / 2,184 违规)、`inst-026`(9 对 / 9 违规)、`inst-027`(3 对 / 0 违规)、`inst-028`(2 对 / 0 违规)、`inst-030`(1 对 / 1 违规)。
  - **顺带验证 `#421` 超限部分精算机制**：12 条空间规则激活后无序候选对增至 `372,137`（超过 `MAX_PRECISE_PAIRS = 300,000`），引擎按紧迫度优先精算前 `300,000` 对并返回 `precise_status = "partial"`、`precise_pairs_capped = 72,137`，未再发生整批退回 AABB 的断崖回退。
