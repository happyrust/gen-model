# 验收清单

## 第一阶段回归用例（plan 10.2）

| 用例 | 场景 | 状态 | 测试位置 |
|---|---|---|---|
| T001 | 确认期间切换服务器 | 通过 | web-vue/tests/stores/operationSafety.test.ts |
| T002 | 确认期间站点被删除 | 通过 | 同上 |
| T003 | 采样过期后打开更多菜单 | 通过 | 同上 |
| T004 | 已打开菜单时采样失败 | 通过 | 同上（组件测试） |
| T005 | 生成模型期间单服务停止 | 通过 | 同上 |
| T006 | 取消生成模型超时 | 通过 | 同上（fake timers） |

补充入口用例：web-vue/tests/stores/operationSafetyEntries.test.ts（12 个，允许与拒绝路径）。

## 构建验证（plan 10.4）

- [x] npm run check：56 个测试文件、1473 个用例通过；lint、typecheck、dom:check 通过
- [x] npm run gate -- --write / --check：dashboard.html 2,565,462 字节（预算 2,580,000），逐字节一致
- [ ] 浏览器走查：未执行
