# 增量队列、恢复与交接收尾

本次集成保留主线的阶段、队列和恢复模型，并补充跨库确认和水位收尾。工程对照见[单库试点](../../verification/2026-12-22-model-increment-pilot.md)和[Windows 隔离 AMS 回放](../../verification/2026-12-27-model-increment-consistency.md)。

在仓库根目录运行以下命令。需要 Node、Java、TLC 和 statechart。每次在独立临时目录执行，避免覆盖之前的验证记录。

```sh
forge test --locked -p aios-increment -- --include-ignored --nocapture
charts=$(mktemp -d)
spec=docs/formal/increment-control-plane
tool="$HOME/.agents/skills/statechart/scripts/statechart"
cp "$spec"/*.tla "$spec"/*.cfg "$spec"/*.mjs "$charts/"
(
  set -e
  cd "$charts"
  "$tool" IncrementControlPlane.tla --config IncrementControlPlane.cfg --view view.mjs --out phase
  "$tool" ModelRequestQueue.tla --config ModelRequestQueue.cfg --view queue-view.mjs --out queue
  "$tool" IncrementRecovery.tla --config IncrementRecovery.cfg --view recovery-view.mjs --out recovery
  "$tool" IncrementSettlement.tla --config IncrementSettlement.cfg --view settlement-view.mjs --out settlement
)
```

| 模型 | 可达状态 | 验证结果和视图范围 |
|---|---:|---|
| 阶段门 | 94 | TLC 生成 277 个状态，待查队列为空 |
| 模型请求队列 | 90 | TLC 生成 703 个状态，待查队列为空 |
| 中断恢复 | 532 | TLC 生成 2,312 个状态，待查队列为空 |
| 提交和交接确认 | 1,318 | TLC 生成 6,872 个状态，待查队列为空 |

上述数字来自 TLC 2.19 的直接检查。后两项超过 500 个不同状态的绘图上限；下方收尾图为协议摘要，不是完整状态图。

阶段门用 Meta 与 Design 两阶段代表数据依赖，最多两轮。队列模型覆盖纯数据、整库和增量请求。恢复模型核对先提交数据、拒绝过期结束和过期确认、就绪条件及请求保留。收尾模型限定三代交接。模型没有模拟真实文件、几何、数据库 I/O、网络和异步退避，也没有证明任务最终必然完成。

Rust 有界检查使用实际队列，覆盖 375 种合并顺序、54 种预算拆窗顺序和 18 种让出后继路径。阶段门主检查在深度 6 内探索 2,418 个状态。

## 反例对照

在临时副本删除交接代号比较后，`NoStaleAcknowledgement` 和 `NoGenerationReuse` 均在第 5 步失败。先登记交接、接手、提交，然后新一代到达，旧确认误清新一代。让收尾无条件盖水位后，`OnlyCompleteCanStamp` 在第 3 步失败。登记和接手后，不具备条件的任务仍能盖章。正式模型不做这两处修改。

## 阶段门

通过的检查包括 TypeOK, PhaseBarrierRespected, ModelMergeKeepsDataEpoch, ModelReadyExcludesInFlight, BlockerKeepsEarliestPhase, RetireKeepsPhaseInSync, WholeModelPreserved, EpochGatePreserved, NoDeadlock。

```mermaid
---
title: "aios-increment 增量控制面阶段屏障与模型门禁状态流转"
---
stateDiagram-v2
  state "Legend" as legend {
    lg0: Discovery
    lg1: Data
    lg2: Blocked
    lg3: Model
    lg4: Ready
  }
  class lg0 blue
  class lg1 teal
  class lg2 pink
  class lg3 purple
  class lg4 tan
  s0: 启动前空闲
  s1: 扫描发现中
  s2: 数据面就绪
  s3: Meta阶段执行中
  s4: Design阶段阻断
  s5: 模型与后处理已就绪
  s6: 数据窗已结清且前置阶段未完成
  s7: 全量模型重建中
  s8: Design阶段执行中
  s9: 设计库窗口附带整库重算
  s10: 数据已追平且待整库重算
  [*] --> s0
  s0 --> s1: 开启新一轮扫描
  s1 --> s2: 装载空清单直接就绪
  s1 --> s3: 装载Meta+Design清单并入队
  s2 --> s1: 开启新一轮扫描
  s2 --> s4: 标记Design整阶段失败阻断
  s2 --> s5: 标记模型阶段就绪
  s2 --> s7: 启动全量模型重建
  s3 --> s6: 收口已覆盖的Design窗口
  s3 --> s8: Meta阶段完成
  s3 --> s1: 开启新一轮扫描
  s4 --> s1: 开启新一轮扫描
  s5 --> s1: 开启新一轮扫描
  s5 --> s7: 启动全量模型重建
  s6 --> s1: 开启新一轮扫描
  s6 --> s2: Meta阶段完成
  s7 --> s2: 结束全量模型重建
  s7 --> s1: 开启新一轮扫描
  s8 --> s2: 派发并完成Design批次 or 收口已覆盖的Design窗口
  s8 --> s1: 开启新一轮扫描
  s8 --> s9: 合并整库请求并保留原轮次
  s8 --> s4: 标记Design整阶段失败阻断
  s3 --> s9: Meta阶段完成
  s3 --> s4: Meta阶段完成
  s1 --> s8: 新轮次接管旧排队批次
  s3 --> s10: Meta阶段完成
  s2 --> s6: 标记Design整阶段失败阻断
  s9 --> s2: 派发并完成Design批次
  s9 --> s1: 开启新一轮扫描
  s9 --> s10: 仅结清数据窗
  s9 --> s4: 标记Design整阶段失败阻断
  s4 --> s6: 收口已覆盖的Design窗口
  s1 --> s7: 装载空清单直接就绪 or 装载Meta+Design清单并入队
  s1 --> s9: 新轮次接管旧排队批次
  s2 --> s8: 新轮次接管旧排队批次
  s10 --> s2: 独立模型任务完成
  s10 --> s1: 开启新一轮扫描
  s10 --> s4: 标记Design整阶段失败阻断
  s10 --> s7: 启动全量模型重建
  s1 --> s10: 装载空清单直接就绪
  s7 --> s4: 标记Design整阶段失败阻断 or Meta阶段完成
  s2 --> s9: 新轮次接管旧排队批次
  s2 --> s10: 仅结清数据窗
  s5 --> s8: 新轮次接管旧排队批次
  s7 --> s3: 结束全量模型重建
  s7 --> s6: 收口已覆盖的Design窗口 or 标记Design整阶段失败阻断
  s7 --> s10: 结束全量模型重建
  s6 --> s7: Meta阶段完成
  s5 --> s9: 新轮次接管旧排队批次
  s7 --> s8: 结束全量模型重建
  s7 --> s9: 结束全量模型重建
  class s0 blue
  class s1 blue
  class s2 purple
  class s3 teal
  class s4 pink
  class s5 tan
  class s6 pink
  class s7 purple
  class s8 teal
  class s9 teal
  class s10 purple
```

## 模型请求队列

通过的检查包括 TypeOK, ModelRequestPreserved, ModelGate, DataCanRun, ModelCanResume, NoDeadlock。

```mermaid
---
title: "同库模型请求的合并与派发"
---
stateDiagram-v2
  s0: 空闲
  s1: 模型待执行
  s2: 数据与模型待执行
  s3: 数据待执行
  s4: 待重初始化
  s5: 模型暂停
  s6: 重初始化及模型待执行
  s7: 模型执行中
  s8: 数据提交中
  [*] --> s0
  s0 --> s1: 收到模型请求
  s0 --> s2: 收到混合请求
  s0 --> s3: 收到数据窗
  s0 --> s4: 重初始化保留模型请求
  s1 --> s2: 收到数据窗 or 收到混合请求
  s1 --> s5: 暂停建模
  s1 --> s6: 重初始化保留模型请求
  s1 --> s7: 派发
  s2 --> s1: 数据已覆盖#65292;保留模型工作
  s2 --> s6: 重初始化保留模型请求
  s2 --> s7: 派发
  s0 --> s5: 收到模型请求
  s3 --> s0: 数据已覆盖
  s3 --> s2: 收到模型请求
  s3 --> s4: 重初始化保留模型请求
  s3 --> s8: 派发 or 仅派发数据
  s4 --> s6: 收到模型请求
  s4 --> s8: 派发 or 仅派发数据
  s5 --> s1: 恢复建模
  s5 --> s2: 收到数据窗 or 收到混合请求
  s5 --> s6: 重初始化保留模型请求
  s2 --> s5: 数据已覆盖#65292;保留模型工作
  s2 --> s8: 仅派发数据
  s6 --> s7: 派发
  s7 --> s0: 完成当前任务
  s7 --> s2: 冻结窗让出#65292;后继保留数据与模型 or 完成当前任务
  s8 --> s0: 完成当前任务
  s8 --> s3: 冻结窗让出#65292;后继保留数据与模型
  s7 --> s1: 完成当前任务
  s6 --> s8: 仅派发数据
  s7 --> s3: 完成当前任务
  s7 --> s4: 完成当前任务
  s8 --> s5: 完成当前任务
  s8 --> s2: 冻结窗让出#65292;后继保留数据与模型
  s8 --> s1: 完成当前任务
  s7 --> s6: 冻结窗让出#65292;后继保留数据与模型 or 完成当前任务
  s8 --> s4: 完成当前任务 or 冻结窗让出#65292;后继保留数据与模型
  s7 --> s5: 完成当前任务
  s8 --> s6: 完成当前任务 or 冻结窗让出#65292;后继保留数据与模型
```

## 恢复

通过的检查包括 DataFirst, NoFalseReady, NoDeadlock, NoStaleCompletion, NoStaleSettlement, PreserveRequest。

## 提交与交接确认

检查通过：TypeOK、OnlyCompleteCanStamp、NoStaleAcknowledgement、NoGenerationReuse、NoFalseGeometry、NoFalseRoomAlignment、NoPrematureClear。TLC 未发现死锁。`rootsMatch` 是根身份一致的抽象条件，`roomReady` 表示允许确认房间；根集合、刷盘回执和房间覆盖的具体判定由 Rust 回归检查。

```mermaid
---
title: "模型完成判定与跨库确认"
---
stateDiagram-v2
  state "交接待处理" as Pending
  state "冻结本代工作单" as Taken
  state "保留欠账" as Owed
  state "指定范围已交付，整库仍有缺口" as Explicit
  state "已提交，仍须核对交接代号" as Settled
  state "清空内容，保留代号" as Acked
  [*] --> Pending: 登记交接
  Pending --> Taken: 读取目标根
  Taken --> Owed: 未决、未执行、失败或身份不符
  Taken --> Explicit: 指定根完成，整库水位被拒
  Taken --> Settled: 根齐、刷盘完成且水位已确认
  Taken --> Settled: 全部失败根已退役且其余根已确认
  Owed --> Pending: 重试或重启
  Explicit --> Pending: 等待整库补齐
  Settled --> Pending: 代号已变化
  Settled --> Acked: 仅确认所消费的一代
  Acked --> Pending: 新一代到达
```
