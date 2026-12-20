# 工程净空只读查询

## 保温

在中心线和直管对查询上增加可选参数 `include_insulation=true`。缺省沿用原口径。直段的 `insulation` 给出 `kind`、`thickness_mm` 和 `source`。分别以 bare、attribute、catalogue 和 unknown 表示已知裸管、属性厚度、目录换算、依据不足。unknown 的厚度为空。

直管对在每一对管段上分别计算有效半径，再比较有符号间隔。缺少保温依据时不按零厚度计算。手填 `source_insulation_mm`、`target_insulation_mm` 与自动模式互斥，范围为 0 至 1000 mm。仅对真实直段计算。端部胶囊近似给出下界。

保温规格按 TYPE、TEMP、PBOR 唯一选行，径向厚度取 INSU 目录直径增量的一半。缺少 GTYP 时仅接受 SCOM 名称中明确标出的 INSU 厚度与参数相互印证的情况。不得跨温度档借用厚度。查询 `nearest-clearance` 时可在 BRAN 表面模式下传入 `source_insulation_mm`，返回直管至结构包围盒的试算值。已有保温实体可直接选择实体执行 `surface-clearance`，禁止再次扣减厚度。

## 操作与检修范围

`POST /api/v1/spatial/envelope-clearance` 只读取已生成的模型、空间索引与真实网格。使用请求体传递姿态数组，不创建模型、校审批注或任务。

| 字段 | 含义 |
| --- | --- |
| poses | 1 至 128 个姿态，每项包含 shape、center_mm、axis、up 和 size_mm |
| shape | box 或 cylinder |
| center_mm | 设计坐标三元组，单位 mm |
| axis、up | 纵向及上方向，两者不能共线。横向从上方向与纵向的叉积取得 |
| size_mm | 长、宽、高，均为正数且不超过 100000。圆柱按轴长、直径、直径传入 |
| source_refno、exclude_refnos | 来源及额外排除的随动件，最多 128 个额外编号 |
| search_mm | 检查体外围搜索余量，范围 0 至 10000 mm |

每个命中提供目标编号、类型、姿态序号、距离、相交状态、目标会话。非相交结果提供最近点对。相交时不伪造最近点。按构件保留最小值。覆盖范围限已入树的几何，单次读取最多 1000 项索引候选、256 个构件及 2048 行叶子。缺网格、版本不符和截断时检查 `skipped`、`truncated` 和 `complete`。旋转采样只能代表提交的姿态，不能证明其间绝无碰撞。

## V2 查询与覆盖

- `GET /api/v1/spatial/clearance-capabilities` 声明服务版本、保温、移位试算和单次预算。空间包络的 `coverage=tree-tubes-projection` 表明候选查找同时使用全局树、直管索引和当前投影。索引未就绪、会话不一致、查询截断和缺网格将阻止完整覆盖。仅在原始姿态范围内解释命中。
- `POST /api/v1/spatial/clearance-preview` 接受 `source_refnos`、`target_refnos`、`delta_mm` 三元组和可选的 `insulation_mm` 两侧径向厚度。两侧各 1 至 64 个不重复对象，合计最多 512 个叶子，单轴位移绝对值不超过 1000000 mm。返回 `before`、`after` 及限制叶子、会话、测点、实体间距和扣减余量。相交时不签发最近点。使用独立临时网格，不更改场景、数据库和网格缓存。
- 测量与规则共享保温属性和目录选型。缺少可信厚度时 `insulation_unknown` 阻止规则签发完整通过，即使有其他已检出的违规也保留缺项。增量邻域采用最大允许厚度保守扩张。
- 个人收藏通过 `GET/POST /api/review/clearance-favorites` 读写，范围按项目、MDB、命名空间及认证用户隔离。提交旧修订返回 409。调试身份关闭跨设备同步。
- 持久化服务对关联正式精算批次的未关闭校审任务检查模型水位。完整的单窗口变更走增量校验，清单缺失、截断及范围不匹配时重算原范围。重算结果记录在校审任务的 `clearance_recheck_run` 和 `clearance_recheck_state`，状态包括 pending、persistent、pending_confirmation 和 uncheckable。后台不会执行审批或自动关闭项目问题。

### AMS 只读复核

将 `DB_OPTION_FILE` 设置为本机 AMS 的配置文件绝对路径，将 `PLANT_ASSET_ROOT` 指向已有网格的资产根目录。仅在本机已运行的 AMS 持久化测试库中使用。设置 `CLEARANCE_AMS_DB_PORT` 和 `CLEARANCE_AMS_SNAPSHOT`，后者为模型服务已发布的空间树快照绝对路径。可用 `CLEARANCE_AMS_OUTPUT` 指定本地 JSON 输出位置。

使用 `forge test -p aios-server --lib ams_clearance_live_v2 -- --ignored --nocapture --test-threads=1`。测试子进程在临时工作目录读取空间树副本，按真实模型查询包络和虚拟平移。测试不启动生成、校审提交和自动复核服务。项目版本变化时请先核对样本和独立复算结果。
