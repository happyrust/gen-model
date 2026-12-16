# Python 绑定测试沙箱（testbed）

专门给 `aios_db`（PyO3 绑定）做**隔离测试**的独立环境：不用停 9099/8022 的在跑
服务、不碰 8009 正式库，就能放心测执行层的 mutating 链路（基线 / 增量 / 生成 /
房间）。

## 隔离原理（三条独立，谁也踩不到谁）

| 资源 | 生产 | 沙箱 |
|---|---|---|
| E3D 项目文件 | `D:/AVEVA/Projects/E3D3.1`（9099 服务监控中） | `testbed/projects` 副本（只镜像 `*000` 库文件目录） |
| 单实例锁 | 真实项目根下 `.gen-model.instance.lock` | 项目**副本**根下的锁——`full_init` 拿的是自己的锁 |
| SurrealDB | 8009（`.surreal/ams-8009`） | 8019（`testbed/.surreal/pytest-ams-v4`），可与 8009 同时跑 |
| mesh 产物 | 仓库 assets | `testbed/meshes` |

`projects/`、`.surreal/`、`meshes/`、`out/` 都被 .gitignore 排除。
重建测试库时用 `-Datastore` 指向新的独立 SurrealKV 目录，保留旧数据。

## 使用步骤

用 `AIOS_SURREAL_EXE` 指定官方 SurrealDB 4.0.2。启动脚本和运行全链路的终端
都需设置相同的 `SURREAL_USER`、`SURREAL_PASS`。请仅在本地环境中注入这两项。
`run_full_loop.py` 基于 `DbOption-pytest.toml` 创建临时配置，退出后删除。
`--parse-only` 不需要数据库或登录信息。

```powershell
# ① 灌项目副本（一次性；想刷新/还原也是它，/MIR 镜像语义）
.\python\testbed\Sync-TestbedProjects.ps1

# ② 起沙箱 SurrealDB（独立终端常驻；官方 4.0.2，复用仓库启动脚本的版本检查）
.\python\testbed\Start-TestSurreal.ps1

# ③ 跑全链路冒烟：解析 → 基线(按需CATA) → 单根生成 → 导出OBJ → 房间/收尾
cd python
.venv\Scripts\python.exe testbed\run_full_loop.py
```

首跑会做 7997 的全量基线（分钟级）；之后水位在位，重复跑只走生成与收尾
（`--force-baseline` 可强制重基线，`--parse-only` 只测解析层）。

## 常用变体

```powershell
# 换库/换样本构件
.venv\Scripts\python.exe testbed\run_full_loop.py --dbnum 7998 --name /SOME-EQUI

# 单独验证绑定，使用合成数据和临时 SurrealKV，无需项目副本
.venv\Scripts\python.exe -m pytest -q tests/test_surreal4_binding.py
```

历史验收脚本 `scripts/smoke_m1..m5.py` 指向真实工程和旧库，勿用于沙箱验证。

## ams8000 空间树启动初始化 + 增量回放（spatial_tree_8000.py）

用真实 ams8000 数据测三件事：**增量部署下空间树的启动初始化裁决**（快照新鲜
reused / 缺失 rebuilt / 库侧 epoch 漂移 rebuilt / 字节损坏 rebuilt——每种现场一个新进程，
因为 `full_init` 每进程只能一次；原「携带待重放意图 replayed」随 ADR-072 D5 退役）；
**逐会话窗口的增量回放**（以 issue-019 夹具的 db8000 sesno-24 快照为基线，拿
真实文件逐窗 `apply_file`，sesno 25/26 是已知的两次真实删除，每窗做**值级**
树校验——`spatial.tree_dump()` 与库指针值逐条双向比对，之后再重启断言
reused）；以及**双库对拍**（第二个内存实例 @8073 拿夹具 final-26 直接
baseline@26 建库，与「基线@24 + 增量回放到 26」的产物比 `(refno, aabb哈希)`
集合与树内容——增量 == 全量的空间树版本，`--skip-oracle` 可关）。
驱动创建两个临时内存实例，自动生成凭据，退出时停止实例并清理配置。

```powershell
# 主 crate 变过要先重建 pyd（cd python; $env:VIRTUAL_ENV=...; maturin develop）
.venv\Scripts\python.exe testbed\spatial_tree_8000.py                  # 默认 6 个窗口
.venv\Scripts\python.exe testbed\spatial_tree_8000.py --skip-windows   # 只跑启动矩阵
.venv\Scripts\python.exe testbed\spatial_tree_8000.py --max-windows 4 --gen-roots 2
```

报告在 `testbed/.spatial8000/report.json`，逐阶段日志在 `.spatial8000/logs/`。
驱动会临时把项目副本里的 `ams000/ams8000_0001` 换成基线快照（结束后逐字节
还原，异常退出后下次启动自动补还原）——**跑它期间勿并行跑 run_full_loop.py
或 pytest 房间档**（同一把项目锁 + 同一个库文件）。

## 注意

- 启动脚本默认在 `python/testbed/.surreal/pytest-ams-v4` 使用独立的 SurrealKV。
  禁止将旧 RocksDB 数据目录交给 4.0.2。可传 `-Memory` 启动一次性内存实例。
- `DbOption-pytest.toml` 是配置模板。根配置增删必填项时请同步这里的对应项。
