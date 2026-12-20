# 模型增量 RVM 实时校核开发计划

**已在隔离的 AMS 8000 样例项目接通真实 Design TTY 和 RocksDB。正式站点的许可证、字典覆盖及负载仍需验收。** 研发和测试人员在部署面板的「增量任务 → RVM 校核」选择库号并开启校核，在同一页查看自动判定、原始差异、隔离重算和历史执行。无需指派或人工审批。设备、项目准备和回退方法见[部署与排查手册](../docs/guides/rvm-increment-verification.md)，[验证清单](todo.md)列出了 14 批真实回放、500 mm 漏移故障、开关耗时对照和后续试点条件。

## 落地顺序与交付

| 阶段 | 已实现的能力 | 代码入口 |
| --- | --- | --- |
| 1. 明确核对边界 | 按项目、MDB、命名空间与库号读取开关，默认关闭。批次开工时固定配置、规则版本与依赖身份。 | [批次接入](../src/runtime_exec/batch_worker.rs)、[策略与历史](../src/increment_verification/store.rs) |
| 2. 固定原批次 | 每个已应用的 DESI 窗口、实际执行且有工作对象的模型补算，随收尾事务登记唯一任务。以实际提交端点为准，断链和单独关闭标记不派发。 | [收尾事务](../crates/aios-increment/src/task_end.rs)、[批次清单](../src/increment_verification/mod.rs) |
| 3. 取证 | 交接同库写锁，异步留存净变更、原模型基线、前后层级、属性记录、几何实例及原网格。只在提交标记和数据水位仍匹配时允许补采。 | [同版取证](../src/increment_verification/capture.rs)、[会话校验](../src/increment_verification/session.rs)、[任务恢复](../src/increment_verification/worker.rs) |
| 4. 取得外部参考 | Windows 端每次执行创建临时私有项目。用 E3D Design TTY 按根导出 RVM，按对象取 Q REF、Q CE、Q TYPE、ATTLIST、UDA 及可用世界朝向，生成 ATT 身份索引。 | [TTY 执行](../src/increment_verification/tty.rs) |
| 5. 分类判定 | 对比同版解析与 TTY、实际持久记录与应写属性、实际模型与 RVM。对明确差异另起子进程重算，保留初判、重算值与归因。 | [属性和落库](../src/increment_verification/compare.rs)、[几何](../src/increment_verification/geometry.rs)、[诊断](../src/increment_verification/diagnose.rs) |
| 6. 交付监控表 | 按时间、库号、会话、原任务和状态筛选。逐轮查看已确认差异和缺证，导出报告、CSV 和回归样本。重验追加历史。 | [服务接口](../crates/aios-server/src/increment_verifications.rs)、[面板代理](../tools/deploy-dash/deploy-agent/src/increment_verifications.rs)、[监控表](../tools/deploy-dash/web-vue/src/views/queue/VerificationView.vue) |

## 验收决策

- **通过**要求有对象、有已核项目且必需证据完整。已确认差异与未覆盖项可同时存在，界面分别计数。只缺证时不得报通过，零净变更另列。
- **同版优先**。窗口从 725 计划到 731、实际提交到 727，首批取 727 的索引和落库数据，余量批独立登记。无法证明同版就记录证据不足。跨库对象保留交接记录，目标库必须单独启用并有自己的批次。
- **保护原增量**。TTY、隔离重算和下载不参与模型事务。取证占用同库锁的时间单独测量。验证任务不写回模型、修复数据、改变房间判决或推进水位。
- **上线顺序**。先在独立 Windows 测试站点验证正确、漏移、删除和错版样本。再在相同负载下测量开关两组的增量耗时和任务可见时延。提交到监控表可见 P95 ≤ 5 秒、增量耗时增幅 ≤ 5% 均为试点目标，未作现场承诺。根据误报、缺证率、许可证吞吐和证据空间决定是否扩大范围。
