# AMS 低配 Windows 服务器部署手册

> 沉淀自 2026-11-08 腾讯云实测（Windows Server 2012 R2 / 4 vCPU / 7.9 GB RAM，
> 详见文末「实测记录」），2026-11-25 按主线发布脚本与 `rvm-check` 重新核对。目标：一台没有
> AVEVA E3D、内存只有个位数 GB 的 Windows 服务器上，发布包解压即跑通「服务 + SurrealDB +
> 模型生成 + RVM 校验」。

## 结论先行

- **8 GB 物理内存 / 4 vCPU 实测可跑全链路**，包括 ams7333 这种单根 ~9 GB 的压力库——
  前提是 **pagefile ≥ 16 GB**（commit 上限要到 ~24 GB），且生成侧保持串行。
- 三条硬参数：`rvm-check --jobs 1`、`--min-commit-free-gb 1.5`、DbOption.toml 里的
  内存闸（`model_generation_input_max_dbnums` 等，见 §4）；不要用 `--in-process`。
- 服务器**不需要安装 AVEVA E3D**：基线 RVM 在有 E3D 的机器上导好、和发布包一起带过去（发布包本身不带），
  走 `--baseline-dir` 模式。基线必须和项目数据同一 E3D 版本导出（§5）。
- 发布包（`scripts/New-LocalRelease.ps1`，含 #115 修复）**自带 9 个 VC++ 运行时 DLL**，旧系统
  不再需要手工装 Redist。

## 1. 实测环境基线

| 项 | 实测值 | 说明 |
|---|---|---|
| OS | Windows Server 2012 R2 Datacenter | 最低兼容目标；VC++ 旧版坑见 §7 |
| CPU | AMD EPYC 7K83，4 vCPU | 生成是单进程串行，核数影响小 |
| RAM | 7.9 GB | 物理内存不是硬约束，pagefile 才是 |
| Pagefile | **16 GB 固定** | 由 1 GB 调上来；commit 上限 ~23.9 GB |
| 磁盘 | C: 剩余 ~136 GB | E3D 数据 ~8 GB + 库数据 + 产物 |
| 后端 | aios-database 0.1.44 | `rvm-check` 子命令可用 |
| SurrealDB | 2.1.4，RocksDB 介质 | 包根 `bin\surreal.exe` |

**pagefile 是唯一不能省的配置**。ams7333 单根生成峰值 ~9 GB，超过物理内存，
全靠 pagefile 扛；1 GB pagefile 时 commit 上限 ~9 GB 必撞墙。

调 pagefile（管理员 PowerShell，重启生效；也可以在「系统属性 → 高级 → 性能 → 虚拟内存」里手工改）：

```powershell
Get-CimInstance Win32_ComputerSystem | Set-CimInstance -Property @{ AutomaticManagedPagefile = $false }
$pf = Get-CimInstance Win32_PageFileSetting -Filter "Name='C:\\pagefile.sys'"
if (-not $pf) { $pf = New-CimInstance -ClassName Win32_PageFileSetting -Property @{ Name = 'C:\pagefile.sys' } }
$pf | Set-CimInstance -Property @{ InitialSize = [uint32]16384; MaximumSize = [uint32]16384 }
```

## 2. 前置依赖清单

| 依赖 | 说明 |
|---|---|
| 发布包 | `scripts/New-LocalRelease.ps1` 产物（zip）：`aios-database.exe`、`web\`、`bin\surreal.exe`、`resource\surreal\`、`schema\e3d210\` 与 `schema\e3d31\`、出厂 `DbOption.toml`、首跑哨兵 `.first-run-pending`、`tools\gen_ams.exe` / `tools\rvm_compare.exe`、`Start-AMS.ps1/.cmd`、`Start-Surreal.ps1`、`Rollback.ps1`。包根与 `tools\` 各带 9 个 VC++ 运行时 DLL（#115）。**包里不带 `workspace\`**，运行目录见 §3 |
| E3D 项目数据 | `E3D2.1\` 目录（含 `AvevaMarineSample`、`AvevaCatalogue` 等项目子目录）。只要数据文件，不装 E3D 本体 |
| 基线 RVM | `baselines\ams<dbnum>_<w0>_<w1>.rvm`，每根一个，与项目数据同一 E3D 版本导出。没有 E3D 的机器只能用 `--baseline-dir` 模式 |
| VC++ 2015-2022 Redist | 新包已随包 DLL（exe 同目录优先于 System32）；旧包/手工部署需装 Redist 或把 DLL 放 exe 同目录，**不要动 System32** |
| SurrealDB | 不用另装：出厂存储是 rocksdb，`Start-AMS.ps1` 发现 `v_ip` 是本机、`v_port` 上没有库时，用包根 `bin\surreal.exe` 起一台（ADR-074 D2：服务本身只连不拉起） |
| 配置脚本 | `scripts/deploy/ams-lowmem/Setup-AmsDeploy.ps1`：把它拷到发布包根，用来改写 `project_path` |

## 3. 部署步骤

以下以 `C:\ams-deploy` 为例：发布包解到 `C:\ams-deploy\backend\`，项目数据解到 `C:\ams-deploy\E3D2.1\`。

```powershell
# 1. 解包（管理员 PowerShell）。发布包是 zip；项目数据若是 .7z 要用 7-Zip，Expand-Archive 只认 zip
Expand-Archive aios-release-<版本>.zip -DestinationPath C:\ams-deploy\backend
7z x E3D2.1.7z -oC:\ams-deploy             # 得到 C:\ams-deploy\E3D2.1\
7z x baselines.7z -oC:\ams-deploy\backend  # 得到 C:\ams-deploy\backend\baselines\

# 2. 改 DbOption.toml 的 project_path（跑一次即可；自动找相邻的 E3D2.1，也可 -ProjectRoot 显式指定）
Copy-Item <仓库>\scripts\deploy\ams-lowmem\Setup-AmsDeploy.ps1 C:\ams-deploy\backend\
cd C:\ams-deploy\backend
.\Setup-AmsDeploy.ps1

# 3. 按 §4 改低配参数，然后起服务（先按需起包内 surreal.exe，再起 aios-database serve）
.\Start-AMS.ps1 -NoBrowser
# 健康检查：端口取 DbOption.toml 的 http_api_addr（下文按实测配置写 9099）
Invoke-RestMethod http://127.0.0.1:9099/api/v1/health    # → status=ok
```

- `Setup-AmsDeploy.ps1` 只改 `project_path` 一行（POSIX 分隔符），别的键和注释原样保留，写回不带 BOM。
- `Start-AMS.ps1` 优先读包根的 `DbOption.toml`；运行目录缺省是包根，也可以 `-Workspace <目录>` 或环境变量
  `AMS_WORKSPACE` 指到别处（资产、`.surreal\ams` 库数据、日志落在那里）。它会把包里同版的
  `resource\surreal` 拷进运行目录（缺了服务会 `os error 3` 退出），并补上 `RUST_MIN_STACK=134217728`。
- 包里的 `.first-run-pending` 哨兵只让首页跳到配置向导，不影响服务启动；`project_path` 已经改好时，
  在向导里核对一遍点「完成」即可（哨兵随之删掉）。向导的接口只认回环来源，要在服务器本机浏览器里开。
- 要做成开机自启，用计划任务以前台方式跑 `aios-database.exe serve`（任务生命周期 = 服务生命周期，
  失败自动重启），环境变量照 `Start-AMS.ps1` 设；不要用 `& exe *>> 日志` 重定向（Windows PowerShell 5.1 在
  `$ErrorActionPreference='Stop'` 下会把第一行 stderr 当成错误中断包装脚本），用 `Start-Process -RedirectStandardOutput/-RedirectStandardError`。

## 4. 低配机器的 DbOption.toml 要点

相对出厂 `DbOption.toml`，实测时改了下面几项（其余保持出厂）：

| 键 | 出厂值 | 低配取值 | 说明 |
|---|---|---|---|
| `gen_model_batch_size` | 4 | 4 | 生成批大小；16 并发曾撞 rocksdb 写冲突，不要调大 |
| `model_generation_input_max_dbnums` | 0（不限） | **4** | GenerationInput 缓存最多留几个库（每库 ~0.7–0.95 GB）；环境变量 `AIOS_MODEL_GENERATION_INPUT_MAX_DBNUMS` 压过本键 |
| `model_root_inflight_max` | 2 | 2–4 | 同时在飞的根数上限；实测 4 能跑，内存更紧时用 2 |
| `manual_db_nums` / `watch_dbnums` | `[7997, 7998, 7999, 8000]` | `[1112]` | serve 启动时只做这几个库的基线生成，冒烟用最小的库 |
| `http_api_addr` | `"0.0.0.0:8022"` | `"127.0.0.1:9099"` | 公网机器只绑回环，要外网先看 §6 |
| `server_release_ip` | `"127.0.0.1:9099"` | `"127.0.0.1:9099"` | 与 `http_api_addr` 保持一致 |

## 5. RVM 校验（无 E3D 基线模式）

服务器上没有 `des.exe`，`--stage export` 不可用；用随包基线直接「生成 + 比对」：

```powershell
cd C:\ams-deploy\backend
$env:DB_OPTION_FILE = 'C:\ams-deploy\backend\DbOption.toml'
.\aios-database.exe rvm-check `
    --dbnum 1112,8000,7999,7326,7327,7333 `
    --baseline-dir C:\ams-deploy\backend\baselines `
    --out output\rvm-check `
    --jobs 1 --min-commit-free-gb 1.5 --force
```

| 参数 | 低配机器上的取值 | 原因 |
|---|---|---|
| `--jobs` | **1（必须）** | ams7333 单根 ~9 GB，任何并行都会顶穿 commit 限额 |
| `--min-commit-free-gb` | 1.5（缺省即此） | 余量低于阈值杀掉该根生成子进程，记 `commit-guard`，不连坐其他根 |
| `--in-process` | **不要用** | 生成在服务进程里跑，没有内存隔离，一个根爆内存全家遭殃 |
| `--baseline-dir` | 指向 `baselines\` | 无 E3D 时唯一可行模式；文件名 `<tag>_<w0>_<w1>.rvm` |

**基线版本**：`baselines\` 必须是同一份项目数据、同一 E3D 版本导出的。拿 E3D 3.1 时代导出的基线比
E3D 2.1 项目数据，会出现少量构件的 `only_baseline` / `only_generated` / `off` / `kind_differ`，看着像模型
缺陷（#116 就是这样）。换项目数据或 E3D 版本后，要在有 E3D 的机器上用 `--stage export` 重导一批基线。

产物：`<out>/summary.txt`（人读）+ `summary.json`（机器读）+ 每根
`<tag>/<w0>_<w1>/run.json`、`compare.json`。退出码 0 = 全部 `pass`/`empty`。
用法细节见 `docs/guides/rvm-check-batch.md`。

## 6. 网络与安全基线

实测中踩过的坑，按此收口：

- **安全组来源收窄**：3389（RDP）与 5985（WinRM）规则来源写 `/32` 客户端 IP，
  不要 `0.0.0.0/0`；排查完立即改回。
- **临时通道用完即关**：云厂商的远程命令通道（腾讯云 TAT 等）和自建的临时 HTTP 上传服务，传完包、
  跑完命令就停服务并从安全组删掉对应规则。大文件优先压缩后走 WinRM/SMB。
- **服务只绑回环**：`127.0.0.1:9099`。要从外网看页面，先确认安全组放行，再改
  `http_api_addr` / `server_release_ip` 为 `0.0.0.0:9099` 并重启。
- **WinRM**：`Enable-PSRemoting -Force`；本机 `WSMan\TrustedHosts` 需管理员，
  脚本化调用可用 Python `pywinrm` 绕过。
- **长命令走脚本文件**：WinRM 直接传长 PowerShell 命令会撞 `filename or extension
  is too long`，把脚本写到远端再执行。
- 服务器地址、账号、口令不写进仓库文档，记在部署记录里。

## 7. 故障排查（全部实测出现过）

| 现象 | 根因 | 解法 |
|---|---|---|
| exe 直接退，退出码 `-1073741515`（0xC0000135） | 缺 `vcruntime140_1.dll` 等 VC++ 运行时 | 把 9 个 DLL 放 exe 同目录（新包已随包）；看事件查看器确认缺哪个 |
| 生成子进程 `-1073741819`（0xC0000005），事件日志 `MSVCP140.dll` | 系统 `C:\Windows\System32\MSVCP140.dll` 版本过旧（实测 14.0.24215.1 ≈2021 版） | 同上：exe 同目录放新版 DLL，搜索顺序先于 System32，**不用改系统目录** |
| `commit-guard` / 内存分配失败 | pagefile 太小，commit 上限不够 9 GB 峰值 | pagefile 调到 ≥16 GB（§1） |
| serve 起来就退，日志 `os error 3` | 运行目录缺 `resource\surreal\*.surql` | 用 `Start-AMS.ps1` 起（它会拷）；手工起时把包里的 `resource\surreal` 拷到运行目录 |
| 少数根 `fail`，差异是几十个构件的 only_* / off | 基线与项目数据不是同一 E3D 版本导出 | 按 §5 重导基线（#116） |
| rvm-check 某根 `gen-failed` 但无崩溃 | E3D 项目码写错（应为短码如 `AMS` 而非目录名） | `--e3d-project` 用 1–8 位字母数字短码 |

## 8. 验证清单（部署完成判定）

按序执行，全部通过才算部署正常：

1. **预检**：记录 RAM / commit 限额 / pagefile / 磁盘。
   ```powershell
   Get-CimInstance Win32_ComputerSystem | Select-Object TotalPhysicalMemory, AutomaticManagedPagefile
   Get-CimInstance Win32_PageFileUsage | Select-Object Name, AllocatedBaseSize
   (Get-Counter '\Memory\Commit Limit','\Memory\Committed Bytes').CounterSamples | Select-Object Path, CookedValue
   Get-PSDrive C | Select-Object Free
   ```
   commit 限额 < 11 GB 时先别带 ams7333。
2. **版本**：`.\aios-database.exe version`、`.\bin\surreal.exe version` 都能跑（能跑说明 VC++ 运行时没问题）。
3. **服务**：`Start-AMS.ps1` 后 `GET /api/v1/health` 返回 `status=ok`，进程稳定存活。
4. **生成冒烟**：`manual_db_nums` 里的库完成基线生成，服务日志（`logs\`）里看到 `ingest_and_generate`。
5. **RVM 全量**：§5 的 `rvm-check` 跑完，`summary.txt` 全 `pass`/`empty`、退出码 0
   （`fail` / `kind_differ` 先查基线版本，见 §5；`commit-guard` 是内存配置问题，回 §1/§5）。
6. **内存峰值记录**：从 `summary.json` 取各根 `gen.peak_private_mb`，连同 commit 峰值写进部署记录：
   ```powershell
   (Get-Content output\rvm-check\summary.json -Raw | ConvertFrom-Json).roots |
       Select-Object tag, ref, status, @{ n = 'gen_peak_mb'; e = { $_.gen.peak_private_mb } }
   ```

## 9. 实测记录（2026-11-08，腾讯云 Win2012R2）

- **部署**：后端包（~124 MB）+ E3D2.1 数据（~0.78 GB）传输、SHA-256 校验、解压、
  配置改写、服务启动全部一次通过；期间修掉 §7 的两个 VC++ 问题。
- **服务**：`/api/v1/health` ok，空闲私有内存 ~407 MB；空闲 commit 0.9/23.9 GB。
- **RVM 全量**（14 根，`--jobs 1 --min-commit-free-gb 1.5`，生成耗时 284 s）：第一轮
  10 pass / 1 empty / 3 fail。3 个 fail 查明是**基线版本错配**（随包基线是 E3D 3.1 时代导出的），
  不是模型缺陷；用 `e3d_version = "e3d210"` 重导基线后复验 **13 pass / 1 empty**，off / only_* /
  kind_differ 全 0（#116）。
- **内存峰值**（子进程 private）：ams7333 **8951 / 8908 MB**（两次）、ams7326/7327
  ~1.4–1.6 GB、ams7999 ~1.2 GB、ams1112 ~0.5 GB、ams8000 ~0.2 GB。
  ams7333 超物理内存靠 16 GB pagefile 完成，未触发 commit-guard。

## 参考

- 发布脚本：`scripts/New-LocalRelease.ps1`
- 配置脚本：`scripts/deploy/ams-lowmem/Setup-AmsDeploy.ps1`（检查：`scripts/deploy/ams-lowmem/tests/Run-Tests.ps1`）
- RVM 批量用法：`docs/guides/rvm-check-batch.md`
- 相关 issue：#115（VC++ 随包）、#116（基线版本）、本手册对应 #117
