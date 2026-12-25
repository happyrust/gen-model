# Windows 监控部署包发布流程

通过 GitHub 发版时，先按[Windows 监控包 CI 操作说明](windows-monitor-ci.md)创建并下载已验证的 Release 草稿，再用同一份 ZIP 完成下方现场验收。

适用于 Windows x64 监控部署包。用户指定版本、分支或交付范围时，按当次要求执行。常规交付以 HH、网页向导、受控外部访问和真实录屏为默认。Linux 发布单独处理。

## 1. 冻结版本和来源

- 从远端同步 gen-model 的 `dissolve-fast-model-v2`。主工作区有并发修改时，在独立工作树合并。保留共享依赖链接，禁止混入其他工作区的提交、配置和编译产物。
- rs-server 使用 `hh-develop`。先取远端提交，再从该提交构建 HH 程序和配套元数据网页。构建时将完整提交号写入进程环境变量 `RS_SERVER_COMMIT`。在清单中记录 branch、commit、project_variant、dirty 和实际版本，HH 对应 hh-develop、远端完整提交号、hh 和 false。禁止以文件名或版本字符串代替提交核对。
- 核对 Plant UI 的已提交网页资源、压缩包与 WASM 一致性。模型后端、Plant UI、监控面板和代理分别记录实际提交与版本。HH 指本流程的 rs-server 来源。另有工程变体要求时，按其规定匹配模型后端，单独核实程序标记。
- 同版本修订使用唯一修订号。测试、构建、暂存、缓存和录屏使用非系统盘，核实 TEMP、TMP、TMPDIR 及实际路径，避免覆盖旧发布或已配置站点。

## 2. 合并与打包

1. 在 `tools/deploy-dash/web-vue` 运行 `node scripts/gate.mjs --write`、`npm run check` 和 `node scripts/gate.mjs --check`。合并时即使 dashboard.html 没有冲突，也要从合并后的源码重新生成并核对。保留现有体积预算。
2. 在仓库上级目录用 stable Rust、独立的 `tools/deploy-dash/Cargo.toml` 和锁定依赖构建 Release 的 deploy-dash 与 deploy-dash-agent。使用默认网页模式，分别运行 `--version` 和 `--self-test`。执行仓库不变量检查和 `scripts/stack/tests/Run-StackTests.ps1`，用 `-Nginx` 传入本次的 nginx 程序。
3. 参考 [发布说明文件示例](../../scripts/stack/package/release-spec.example.json) 在仓库外准备本次 Spec，填入实际组件和来源。使用全新暂存目录运行下列命令。校验脚本使用 Python 3.11 或更高版本。$RsRepo 是 rs-server 仓库，$Package 是最终完整包的 ZIP 路径，其余变量由本机发布环境提供，服务地址和凭据不入库。

```powershell
pwsh -NoProfile -File scripts/stack/New-StackRelease.ps1 -Spec $Spec -Stage $Stage -OutDir $OutDir
if ($LASTEXITCODE) { throw '打包失败' }
$line = git -C $RsRepo ls-remote --exit-code origin refs/heads/hh-develop
if ($LASTEXITCODE -or !$line) { throw '无法核实远端 hh-develop' }
$rsCommit = ($line -split '\s+')[0]
python.exe -B scripts/stack/verify_monitor_delivery.py $Package --rs-commit $rsCommit
if ($LASTEXITCODE) { throw '完整包校验失败' }
```

4. 用 `python.exe -B scripts/stack/tests/test_verify_monitor_delivery.py` 运行校验工具的回归用例。
5. 完整包包含服务、面板、启动器、配置模板、说明和 release.json。工具升级包只含兼容站点需要的代理、面板、网页启动器、运行库、工具清单和升级说明，保留原站点配置及业务数据。分别生成 SHA-256，禁止把站点数据、令牌、日志、私钥和测试工程放入交付包。

## 3. 用交付的 ZIP 验收并录屏

从空目录解压最终 ZIP 开始，记录其 SHA-256。按 [部署向导操作说明](deployment-wizard.md) 实际操作。只要包内文件改变，就重做受影响的验证和演示，记录新指纹。示例工程、端口、库号和统计值以每次实测为准。

| 环节 | 操作和通过条件 |
|---|---|
| 访问 | 面板、模型后端、rs-server、前端默认监听全部网卡。随包数据库仅本机，监控鉴权保留。分别通过回环和实际网卡地址核对网页、状态与资源地址。外网使用鉴权网关或 VPN，限制来源。只有从外部网络实测后才记录公网通过。 |
| 部署 | 双击开始.cmd，网页快速部署仅做准备、配置工程、启动与初始化。检查目录、版本、MDB 和端口影响。四项服务与必备数据就绪后，在监控部署面板继续使用向导。 |
| 房间与模型 | 核对在册总数、选库范围及可预览数。仅生成缺少的模型，打开 Plant UI，确认三维构件可见、可旋转缩放并核对加载数量。 |
| 元数据 | 验证实际进程路径、文件哈希以及 /api/metadata/meta 的 projectVariant 为 hh。核对工程和规则，选定参考号生成非空预览，查看实例详情、JSON、位置、跳过项与警告。 |
| 三维数据接口 | 在 Plant UI 搜索同一参考号，进入「创建 → 普通提资」，选择匹配专业，添加并预览。核对来源参考号、实例编码、对象类、属性与关系。只做预览，未经明确授权不向数据中心提交。 |

## 4. 留档和清理

- 在主仓库忽略的 `releases/<发布名>/` 留存完整包、工具包、发布清单、校验文件、验收记录、图文说明、可跳转的离线教程及压缩包。保留 1080p 完整实录、部署和元数据分段视频、中文旁白与字幕。遮挡内网地址和登录信息，注明等待加速、示例及未验证项。
- 解压教程检查离线播放、章节、图文链接与移动端宽度。核对内外清单、逐文件哈希、视频音轨和字幕。包、录像和证据必须对应同一次交付。临时工作树不可作为最终下载位置。
- 明确暂存文件，合并远端主线并重新验证，正常推送后用 `git ls-remote` 复核提交。若主线有后续提交，验证交付提交仍是其祖先。该流程不触发 `publish`。
- 确认任务已结束，只停止本次站点并核实端口释放。先备份并验证交付物和有价值的忽略文件。仅清理本任务创建、已合并且无未提交改动的工作树。先核对联接目标，仅移除链接本身，保留共享目录、分支引用与主工作区改动。
