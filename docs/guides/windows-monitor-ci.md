# 从 GitHub Actions 发布 Windows 监控部署包

在 **Actions → Windows monitor release → Run workflow** 选择要构建的分支或标签。建议使用主线 `dissolve-fast-model-v2`。输入唯一版本号，如 `0.2.6-r3`。留空时按运行号和重试次数生成版本。无需在开发机预先编译或上传安装目录。

| delivery | 验收通过后的操作 |
| --- | --- |
| `draft`（默认） | 在 Releases 创建草稿并上传完整包、工具包、部署向导、校验文件和启动验证记录。维护者打开本次 Actions 摘要中的链接下载。核实授权与现场验收结果后，可从 GitHub 界面发布这份草稿。 |
| `verify` | 只运行构建和解压验收。摘要记录指纹，不创建 Release。 |
| `publish` | 先创建草稿，逐件核对 GitHub 返回的 SHA-256，再发布。受限安装文件以密文分发。 |

推送 `v*` 标签时按标签构建草稿。手动选已有标签时版本号取标签名，按标签核对提交。手动选分支时创建的发布标签为 `monitor-<版本>`。同名 Release 或草稿会中止任务，不覆盖已有资产。上传中断时，先检查未完成的草稿，重新运行请换修订号。原有 Linux `publish` 工作流独立运行。

## 下载并解密

仓库仅发布受保护的安装包和升级包。发布前在仓库变量 MONITOR_AGE_RECIPIENT 中配置收件人的 age 公钥。私钥由交付负责人在授权环境中保管，禁止放入仓库、工作流、日志和教程。

1. 下载 .age 文件和 SHA256SUMS.age.txt，核对密文哈希。
2. 使用标准 age 工具解密。下例通过环境变量指定已授权的身份文件。
3. 按 SHA256SUMS.txt 核对解密后的文件。授权用户可直接解压 ZIP 或 tar.gz。

    age --decrypt -i "$env:MONITOR_IDENTITY" -o Plant-Monitor-0.6.0-HH-win64.zip Plant-Monitor-0.6.0-HH-win64.zip.age

## 使用 ZIP

1. 下载 `Plant-Monitor-<版本>-HH-win64.zip` 和对应的 `.zip.sha256`，在 PowerShell 中用 `Get-FileHash -Algorithm SHA256` 核对完整包。只需解压这一个 ZIP。工具升级包文件名含 `-tools-`，不能用于首次安装。
2. 解压到本机可写的空目录，双击 **开始.cmd**，按[网页部署向导](deployment-wizard.md)选择自己的 E3D 工程、版本和 MDB。运行机需 Windows x64 和浏览器，无需安装 Rust、Node.js、Python、nginx 或数据库。首次生成本地配置时创建随机数据库密码，已有站点保留原配置和数据。
3. 面板与工程服务默认可从本机和网络访问。请保留鉴权，限制访问来源。随包数据库只监听本机。工程数据、平台登录信息和业务库均不随包分发。如需平台推送，在站点配置中单独配置平台令牌。构建时核对 rs-server 使用运行时凭据，清单记录源提交和凭据提供方式。启动脚本将站点令牌交给 rs-server 进程。

## 构建和验收

- 在 Actions Secrets 配置只读 `GH_PAT`，允许访问 happyrust 组织下所需的私有依赖。跨仓提交固定在 scripts/stack/ci/release-inputs.json。工作流使用仓库令牌创建草稿和上传资产，需允许 `contents: write`。不要把凭据写入配置模板或提交记录。
- CI 从当前 gen-model 提交构建 HH 后端、面板和代理。从 Gitee 的 happydpc/rs-server `hh-develop` 构建 HH 服务及元数据网页，从 plant3d-web `main` 构建生产网页，从 plant-ui `master` 获取并验证已提交的 WebGL2 和 WebGPU 资源。依赖版本、服务提交与逐文件哈希见外部 `.release.json`。发布前会再次核对 HH 远端分支。
- `scripts/stack/ci/prepare_monitor.py` 固定历史发布 `v0.1.59-r19` 的文件名和 SHA-256，只提取定制 SurrealDB 2.1.4、nginx、Mosquitto 以及 VC++ 运行库和安装程序。换包时核对来源、指纹、程序自报版本及许可证。禁止复用旧应用、网页、现场配置或日志。
- CI 从锁定的 old-aios-core 复制公共 SurrealQL，用 e3d-io 生成解析元数据，再由本地同一份 `New-StackRelease.ps1` 组装 ZIP。缺组件、WASM 压缩文件不符、版本漂移或凭据检查失败均中止。
- `Test-MonitorZip.ps1` 从最终 ZIP 解压，在隔离目录用仓库的 PortableBlank 空白工程启动代理和四项服务，检查认证、后端连接、HH 标记、网页、反向代理、回环数据库和停机。摘要和 `smoke.json` 只证明此次空白工程启动测试。正式交付仍需按照[现场验收流程](windows-monitor-release.md)用真实项目核对房间、模型、元数据和三维接口并录屏。
- 完整包包含授权范围内的工程结构文件。公开仓库的 Actions 制品对读者可见，因此完整包仅通过 Release 草稿或显式发布提供。请在授权范围内分发。
