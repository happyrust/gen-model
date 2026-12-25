# gen-model 领域词汇与不变量

## 1. RefNo 路由与增量生成根

- **RefNo 库归属**：唯一合法解算入口为 `aios_e3d_record::refno_route::refno_dbnum()`（`word0` 按位解码）；禁止别处重写位公式或回退全局反查表。_Avoid_: 把 `word0` 当 `dbnum`、逐库试查。
- **最小交付单元（MDU）与生成根**：默认 `BRAN / HANG / SUPPO / EQUI`，由项目配置决定；`WORL/WORLD/SITE/ZONE/FTUB` 恒拒绝成为生成根。交付删除记录（`datacenter_delete`）仅记录已发布交付单元自身的首次删除/改名事件（`INSERT IGNORE`）。
- **名称口径与接替**：自动命名（`/Copy-of-` 等）视为无名构件；旧有名单元让出名称后由同库新单元接替，旧删除记录标为「已被接替」。

## 2. 三维校审持久化闸

- **唯一判据**：`StoreMode::is_durable()`。`mem` 档且未设置临时逃生门 `PLANT_REVIEW_ALLOW_EPHEMERAL_STORE=1` 时，`/api/review`、`/api/users`、`/api/auth`、`/files/review_attachments` 四个前缀整域返回 `503 code=review.persistence.refused`；绝不在生产/默认配置写入逃生门。

## 3. 分组二级层级（`GPWL / GPSET / GPITEM / SCOSEL`）

- **层级职责**：次级逻辑分组不改变目标元素主 `OWNER` 与几何，不拥有三维模型。
- **`SCOSEL` 与 `group_scosel` 开关**：`SCOSEL` filter 表达式为纯后缀栈机（`402` 字符串相等区分大小写且不裁剪尾空格）；`group_scosel` 开关默认 `false`，关闭时不求值规则、不产出 `rule: true` 行及 `scosel_*` / `group_empty` 坏槽。
- **解析视图（`resolved`）三键与去重口径**：
  - `view` 字段固定为 `"resolved"`。
  - 合并顺序：**存储显式成员（`GPITEM`）在前，规则成员在后**，按 `refno` 保序去重（同 `refno` 保留显式行，不重复输出）。
  - 显式 `GPITEM` 行：`{ via: <gpitem_refno>, secondary: true, rule: false }`；规则成员行：`{ via: null, secondary: true, rule: true }`。**JSON 序列化时规则行的 `"via": null` 键必须显式出现，不得省略。**
- **坏槽清单（`unresolved[]`）**：
  - `unresolved` 为空时，JSON 序列化**必须省略 `"unresolved"` 键**；非空时才保留。
  - 失效显式 `GPITEM` 槽：`via` 填 `<gpitem_refno>`；规则族异常（`scosel_eval_failed` / `scosel_unsupported` / `scosel_no_match`）及启用规则后的最终空组（`group_empty`），`via` 均填**分组自身 `group_refno`**。

## 4. 异地协同（`aios-relay`）

- **协同组（Collab Group）与成员站点（Member Site）**：成员名 `location` 在组内**不区分大小写唯一**；每个 `dbnum` 在全组 `owned_dbs` 中只能归属至多一个成员，任何重复归属必须在预检报错且错误码为 `dbnums_overlap`；无自有库的成员合法（只收不发）。_Avoid_: 按机器或物理位置判 `location` 重复、忽略大小写差异。
- **自有库（Owned Database）与外库副本（Foreign Copy）**：
  - 收到来自本站自身（`location` 不区分大小写相同）的清单时，不生成任何拉取动作。
  - 对端清单中属于本站 `owned_dbs` 的库，绝不生成拉取或覆盖动作，而是记入 `skipped_owned`。
- **对账清单（Manifest）拉取规则**：
  - 常规增量仅当外库远端会话号 `target_sesno` 严格大于本地水位（或本地缺失）时生成拉取动作；`remote_sesno <= local_sesno` 归为 `up_to_date`。
  - X-05 副本修复单独处理。水位相同且两侧哈希可用、字节不同才重新下载，包括仅头部计数不同的情况，不计为新设计会话。哈希相同或未知不修复。现存文件不按旧清单回退。外库文件缺失时允许从有效清单补回并重新对账。本站回声和自有库保护优先。
  - 同会话修复保留备份，随后升版若同名备份已存在，追加时间戳避免覆盖。验收按内容核对新旧备份。
  - 外库本地缺失时直接落盘，`backup_suffix = None`；本地已有旧会话 `s` 时，先备份原文件再上位，`backup_suffix = Some(".bak.s<s>")`。
  - 落盘后的外库副本缺省设为**只读（`read_only = true`）**，防止本地误改他人自有库。

## 5. 模型增量收尾

- 数据应用成功与模型追平独立判定。模型关闭、类型暂扣、交接未完成时保留模型缺口。指定根成功只能证明指定范围，真实空窗仍须通过连续性检查。
- 整库要求随剩余窗口保留，整根重算优先于局部发布与刚体前移。冷回读缺少原始生成目标时回退整根生成。
- 目录观察与完成落款见 ADR-079。跨库交接按精确代号确认，清空内容后保留代号，防止旧确认清除下一批。
