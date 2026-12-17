# 房间计算复核与修复

## 操作顺序

手动复核无需开启自动复核。需要在每批生成后自动复核时，在部署面板的「房间 → 计算复核」打开开关并重启后端。也可配置 `room_audit = true`，环境变量 `AIOS_ROOM_AUDIT` 优先。房间计算本身必须已启用。

日常生成在后台重放 V2 计算。复核读取实际网格重新求候选面板，精确相交和布尔计算与生产共用。持久化模式还比较面板、编号、关系、角点、中心距离、比例和排序。此视图只反映已核对象。

完成生成并等待房间模型就绪后，点击「复核整库」。本轮任务使用独立编号，持久化模式从数据库读回几何。执行期间改变房间模型或模型水位可能使报告失效。取消请求在构件或根之间生效，不会中断正在执行的布尔运算。

点击「读取历史报告」后下载完整 JSON。界面的构件列表仍是有上限的预览。历史报告保存在后端运行目录 `output/room-audit/project-<项目名的十六进制编码>/<run_id>/`。摘要在 `summary.json`，逐行证据在 `findings.jsonl`，人工修复回执在 `repair.json`。当前没有自动清理，需按容量管理报告文件。

## 隔离工程整库复核

用匹配版本的数据库在本机回环接口打开 RocksDB 副本，准备工程、配置和网格副本。在副本配置目录通过环境变量提供 `DB_OPTION_FILE` 和 `ROOM_AUDIT_SNAPSHOT_PORT`。其中 `REPO` 指向仓库根目录，`RUN_DIRECTORY` 为本轮摘要所在目录。

```sh
(cd "$REPO" && forge build --locked -p aios-probes --bin room_audit)
AIOS_STORE_MODE=rocksdb AIOS_ROOM_AUDIT=true "$REPO/target/debug/room_audit" --snapshot --dbnum 8000
python3 "$REPO/scripts/room_audit_review.py" "$RUN_DIRECTORY"
```

快照入口跳过建表、发布模型和写边。手动复核会按固定会话只读求值源模型，仍可能在运行目录构建房间缓存。进程正常结束仅代表任务执行完成。脚本检查构件唯一性和摘要计数，输出 `review.json`、`primary_changes.csv` 和 `unverified.jsonl`。差异表保留无法验证的候选项。

## 读报告

- `processed` 和 `roots` 表示处理进度。`scanned_roots` 为已收集根数。根覆盖率扣除读取失败、记录失败及未经豁免的空根。空根、没有水位、输入不全或预算耗尽都会影响可信度。
- `distinct_elements` 为实际读到的去重构件数。`shared_elements` 为跨根共享数。按构件、网格和世界变换去重，最小来源根记账一次，其他根复用结论。`instance_sources` 保留来源、原始数、去重数及包围盒冲突。问题及未验证数量按证据统计。
- `room_union` 给出 V2 成员关系、实体并集的试算比例、独立体积区间及可判定的接触类型。独立索引从冻结的面板网格重建。该路径仍依赖源网格和坐标变换，不能证明源数据绝对正确。
- `shadow_primary` 给出试算主房间和现有主房间。用同一房间的面板并集与跨根构件实体并集求交，除以整个构件的并集体积。比例相同时依次比较角点数、距离、编号和房间标识。`changed_primary` 只统计完成判定的变化，`provisional_changes` 单列证据不足的变化。
- `stored_fields` 给出存储字段差异。`primary_query_mismatch` 比较持久化查询的排序结果与数据库单构件函数。设备汇总、UDA 优先级、读透查询和实际材料表需要另外验收。
- `source_without_instance`、`unaccounted_edge` 表示需核实的源数据或关系。负实体、无独立实例和读透数据可能合法，禁止据此直接删除。
- `completed` 表示任务执行完毕。`failed`、`incomplete` 和 `review_required` 分别表示发现差异、验证不完整和仍需复查。另读 `v2_verdict` 判断已生成构件的 V2 归属计算是否通过。只有当前格式、重放完整且与水位一致的持久化报告才可能得到 `passed`。它不审批 V3，也不证明源目录完整。

手动任务最多使用四个计算线程。独立几何检查先验证闭合与绕序，再用世界坐标网格重建候选。分片包围盒开内部互不重叠时按真实体积加权。连通闭壳通过三角形分离轴和双向绕数检查包含关系。凸裁剪体与单个凹实体相交时，使用两个不同锥顶分解的有向四面体复算。结果不稳定时回到空间细分与绕数判定。每对候选给独立积分 50 毫秒预算，布尔运算另计。预算耗尽、无法判定边界或输入不完整均需复查。仅在能证明开内部分离且边界相交时报告面、边、点接触并保留归属。任意非凸组合仍可能无法判定。

## 人工修复

只对有过期关系、具有可核对水位且根读取没有失败的持久化报告提供单库重算。先核实源几何和房间规则，检查数据库编号和整库影响范围。确认后使用已有按库任务锁重算整库的两张房间关系表，按当前生产判据写入。复核和下载本身不触发写入。

重算成功后自动发起复验。重新读取修复清单可查看复验编号及差异。重算失败或复验未入队时检查回执和任务日志，重新生成复核报告。输入变化或存在未核实证据时不能直接认定旧问题已解决。

## API

后端前缀为 `/api/v1/rooms/audit`，部署代理前缀为 `/v1/rooms/audit`。

| 方法 | 相对路径 | 作用 |
|---|---|---|
| GET | 根路径 | 读取摘要和当前任务 |
| POST | `/run` | 提交含 `dbnum` 的 JSON，重复提交返回正在执行的同库任务，队列满返回 429 |
| GET | `/runs`、`/runs/{id}` | 读取历史和单轮摘要 |
| GET | `/runs/{id}/findings?offset=0&limit=100` | 分页读取证据，单页最多 500 条 |
| POST | `/runs/{id}/cancel` | 请求取消 |
| GET | `/runs/{id}/repair-plan` | 获取可修复构件与回执 |
| POST | `/runs/{id}/repair` | 提交 `dbnum` 与字符串 `confirm_run`，后者须与路径编号一致 |
| GET | `/runs/{id}/diff` | 获取同版本复验差异 |

生产 V2 仍是唯一写入判据。切换前需要完成不确定样本复查、HD/HH 上游函数和存储版本协同升级，再用隔离工程完成主房间差异审批、资源基准和回滚演练。

## V2.2 升级与回退

生产判据标识为 `room-predicate-exact-mesh-v2.2`。独立复核版本为 `winding-union-column-v6`。更新判据会改变房间代次，升级前请保留匹配的数据库、工程、配置和网格快照。首次运行在副本完成。停用旧写者后再启用新版本，避免同库并发写入。

1. 对照库号、模型会话、应用会话和状态修订号。启动完整对齐覆盖当前与历史含房库、工程声明库、已登记非元数据库和实际存在模型行的库。
2. 在第一批整库关系提交前撤回库级房间完成凭据，留下未完成代次。按库检查失败根和未覆盖根，只有所有目标覆盖且没有失败后才确认本代。检查健康信息中的 `owed_dbnums` 和 `owed_outside_scope`。
3. 在同一份输入上重新执行手动复核。旧边受保护时先检查面板与实存边。不得直接删除旧边。普通重算不重生成源工程。先清表的重新初始化仅供专门的重建流程。
4. 回退时停止新写者，恢复配套快照，或以旧判据执行覆盖所有目标库的完整重算并复核。中断过的库必须核对数据库中的代次和未完成记录。仅切回旧二进制不能证明已恢复。

若旧显示网格在共面清理或单精度转换后丢面，单独重算关系无法恢复构件几何。先在副本按当前生成器重建受影响的根，等待模型写入完成，确认面板预热和几何后再重算房间关系。生成器指纹同时参与面板二次缓存查找。若需回退，几何也应随关系恢复到对应快照。

## 报告格式 3

手动整库任务按设计会话重放分区，逐根对照来源和实例数。`source_replay` 为分区总账，`root_replay` 对应每个持久化根的 `root_inventory`。无实体的根须逐节点找到非实体、线框、宿主消费或无可见几何依据，含断链的空根保留待核。源会话不可用、重放失败或数量不符时报告 `source_unverified`。

`source_explained` 保留无独立实例的生成依据。`outside_verified` 仅在有存储核对、无缺失面板、候选结论完整且两种算法均无归属时记录。`catalogue_gap` 单列目录断链，`shared_room_number` 记录同号房间。使用 `primary_changes.csv` 与 `input_gaps.csv` 分开复查。旧报告只供查阅，不能签发 V2.2 结论。

复杂闭壳由两个投影方向独立积分，重叠分片按容斥求并，无法互证时退回裁剪与保守细分。每对候选仍使用 50 ms 预算。

`manifest` 绑定运行编号、库号、水位与各版本。`root_inventory`、`instance_sources` 和 `candidate_rooms` 支持逐根、逐构件和逐候选核对。`findings_rows`、`findings_sha256` 校验原始 JSONL 的行数和字节。摘要不能替代数字签名，部署面板下载的 JSON 也不能替代原始 JSONL。

`observed_failures` 包括输入不全时观察到的失败。`issues` 计确定差异。`confidence` 独立于差异计数。查看 `reason_counts` 区分时间、深度、单元数量及队列预算。局部切面和直棱柱积分只有在几何前提成立时才采用，无法证明时回到保守区间计算。

脚本校验成功后还会输出 `input_gaps.csv`，按明细行列出缺口、影响与复查动作。旧报告可读，缺少版本和来源清单的历史记录不能用于自动销账。损坏或输入不全的报告不得发起写入。人工复验须匹配范围、版本及水位，不能按缺失条目直接宣告问题解决。

## 回归命令

```sh
forge test --locked -p aios-database --lib -- room:: model::db_adapter::tests:: model::initial_persist:: query_service::tests::room store_ops::embedded_surql::tests:: runtime_exec::dbnum_initialize::
forge test --locked -p aios-server --lib room_membership_api::
python3 -B -m unittest discover -s scripts -p test_room_audit_review.py
```

重放外部排序样本时，将 `AIOS_ROOM_RANK_FIXTURE` 指向包含构件、归属边与数据库首房号的 JSON 数组，并为库测试指定 `AIOS_ROOM_RANK_OUTPUT`。服务端测试使用上一步输出作为输入，再以反序检查。缺少夹具时普通测试不产生外部报告。
