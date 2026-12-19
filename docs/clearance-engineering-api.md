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
