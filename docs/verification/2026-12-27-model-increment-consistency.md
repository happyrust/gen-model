# 模型增量一致性：开发与验收记录

**结论：隔离 AMS 设计库 8000 的 10 项串行回放全部通过。** 这是模型增量和持久层恢复的验收，不是现场写入授权、双站联调、部署或性能验收。基线 `8b7967ba1`，运行时代码 `0ba884131`，回放套件 `a77facfde`。未改依赖、持久表结构和现场鉴权策略。

## 审核发现与实现

| 风险 | 改动及不变量 | 入口 |
|---|---|---|
| 数据任务成功被当作几何已完成，同数异根或重复回执漏检 | 冻结 `(dbnum, root_refno)` 集合。核对计划、实际执行、逐根结果、刷盘 ACK 和最终水位。未规划不等于空窗；指定根交付不替整库背书。 | [工作单](../../src/runtime_exec/batch_types.rs) · [回执](../../src/runtime_exec/batch_worker/runner.rs) |
| 冷库空清单被当作房间覆盖完整 | 文件与持久清单需同时可读。空清单还要排除投影与持久实例、管段；未知时不认定对齐。提交确认、同代且无新欠账才消费已计算的停放快照。 | [覆盖判定](../../src/room/recompute.rs) · [收尾](../../src/runtime_exec/batch_worker.rs) |
| 重挂误删成员，或重启后旧身份残留 | 按目标 OWNER 链区分删除、重挂和未知。重挂强制承接根整根重算，ACK 后只退役旧根专属线框、点集和投影身份；断链或环保留缺口。冷启动也检查持久独立根。 | [窗口规划](../../src/model/window_root_plan.rs) · [安全退役](../../src/runtime_exec/projection_removal.rs) |
| 常驻投影被逐出后丢失生成时使用的目录版本 | 生成、刚体前移、局部发布及重放携带实际目录证据；按目录取最旧会话。缺失目标与无目录依赖不同。初始化直写也核对本根目标。 | [证据](../../src/model/types.rs) · [初始化](../../src/runtime_exec/dbnum_initialize.rs) |
| 旧确认误清下一代交接 | 普通窗口与 ModelOnly 共用接手和确认判据。未决、暂扣、遗漏 ACK、未确认提交或有余量不清账。失败根必须逐一核实退役。按所消费的代号条件清空内容，保留代号。 | [任务](../../src/runtime_exec/batch_worker.rs) · [交接存储](../../src/model/cross_db_handoff.rs) |

## 真实回放及证据边界

用同一构建的正常服务、会话夹具和隔离外部 RocksDB。工程是物理副本，回放前后比对原始文件与副本的 SHA-256：6 个 AMS 输入和 843 个 ZDJ/SCB 依赖均一致。测试用例见 [local_parity.rs](../../tests/increment_replay/local_parity.rs)。

| 场景 | 验收结果 |
|---|---|
| 逐次保存 725→728 | 三窗生成根数为 0、1、0。`24384/24776` 上移 500 mm，邻根不变。对比增量、停服务和数据库后冷启、同一目标独立空库全量。 |
| 跨房移动与旋转 | 732–735 跨房并返回，736–737 旋转；核对成员、邻根、变换、包围盒与全量。 |
| 冷库旧身份 | 用真实 AMS 成员 `24384/22403`，停服后在测试库预置旧线框与点集。承接根 `24384/22402` 完成后旧行清零，模型和房间与注入前全量一致，冷启不复现。未修改源工程 OWNER。 |
| 连续删除 24→25→26 | 检查被删成员的持久几何和房间边不存在，重启后未复现，三张房间表与全量一致。 |
| 首次只入数据 | 数据到 725，模型未推进且 `geometry_completed=false`；重新开启后无需新保存即可补算，冷启和全量一致。 |
| 故障恢复 | 数据失败停在 725/725，模型失败停在 727/726（数据/模型）。恢复后分别与 727 和 728 独立全量对比。 |
| 合并保存 | 设置单会话预算，实际提交连续单窗 726–728。核对无重叠、无缺口、终态及冷启和全量一致。本轮没有实测拆窗，拆窗由有界检查覆盖。 |
| 跨库待办 | 停服预置来自 7997、7998 的目标库第 18、19 代待办。两次 ModelOnly 回执不同，内容清空且保留代号，冷启后模型不变。不是两站实际传输。 |
| 类型限制与投影逐出 | 暂扣 390 根，解除后比较上限 1、10,000、0；分别逐出 952、0、0 根。七个目录版本及持久模型内容一致，并与独立全量对照。 |
| 房间欠账 | 727 时几何已交付、房间仍待补，隐藏旧归属；无需新保存，重启恢复后等于独立全量。 |

**728 对照：** 三份快照均有 953 个生成根、2,814 条根记录、819 个网格内容键。逐根核对记录和网格文件内容寻址，不只比数量。四张持久表的实例、管段、点集和线框分别为 2,562、121、2,673、516 行；房间关系 4,348 行，面板关系和锚点各 226 行。通用快照还检查目标写入标记为 `finished`、无房间债务和未决交接。记录按身份对齐；不比较物理写入时刻，等价旋转、几何和房间数值用[既有比较器](../../tests/increment_replay/assertions.rs)判定。

## 回归与复验

- 主库 3,189 通过、17 忽略；服务端 320 通过、16 忽略；登记 11 通过。控制面 195 项、Rust 有界 11 项、压力 4 项均通过。Python 清单 14 项、矩阵校验 7 项均通过。
- 回放框架默认 50 通过、46 忽略；另选其中 10 项串行实跑，全部通过，非整个矩阵通过。四个 [TLC 模型](../formal/increment-control-plane/verification.md)均无错误。
- 最初缺少依赖工程，补齐物理副本后重跑。合并保存的断言改为核实实际提交区间和后继链，不按请求预算推断拆窗。原刷盘顺序守卫保留并已通过。

Windows 复验需先遵守仓库安全规则：独立非系统盘工作树、同级依赖和单独的非系统盘临时目录，核实环境、物理路径、剩余空间与 `.increment-shadow`。设置 `AIOS_REPLAY_PROJECT_ROOT` 至工程副本，`AIOS_REPLAY_SERVER_EXE`、`AIOS_REPLAY_FIXTURE_EXE`、`AIOS_REPLAY_SURREAL_EXE`、`AIOS_REPLAY_PYTHON` 指向已核实的程序。保持默认特性；不要使用正式工程或复用运行中数据库。以下为环境就绪后的核心命令：

```text
cargo test --locked --offline -j 2 -p aios-database --lib -- --test-threads=2
cargo test --locked --offline -j 2 -p aios-server --lib -- --test-threads=2
cargo test --locked --offline -j 2 -p aios-increment --lib --test formal_control_plane_bmc --test stress_control_plane -- --include-ignored --test-threads=2
cargo test --locked --offline -j 2 -p aios-database --test increment_cases_registry -- --test-threads=2
cargo build --locked --offline -j 2 -p aios-server --bin aios-database -p aios-probes --bin db_session_fixture
cargo test --locked --offline -j 2 -p aios-database --test increment_replay -- --test-threads=2
cargo test --locked --offline -j 2 -p aios-database --test increment_replay -- local_parity:: --ignored --test-threads=1 --nocapture
python -B scripts/test_model_repair_inventory.py
python -B -m unittest discover -s scripts/increment_matrix -p test_verify.py
```

**未验收：** 6 项需要真实 SITE 写入授权的场景未执行。需在具备授权的隔离环境，通过[正式预检入口](../../scripts/replay/increment_acceptance.py)另行复验。以上结果不证明真实双站协同、现场重挂写入或上线状态。
