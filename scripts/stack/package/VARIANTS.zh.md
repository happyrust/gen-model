# 监控部署包的项目类型

从 gen-model 根目录运行。先按 [样例](release-spec.example.json) 填写通用 sources 和部署工具路径。把 _variants_example 改名为 variants，按下表填好预编译的程序与同一份源码的资源、网页。只做一种包时可以只填写对应的组。

| 参数 | rs-server 的 origin 分支 | rs-server 特性 | 模型服务特性 | 输出后缀 |
| --- | --- | --- | --- | --- |
| HH | hh-develop | hh | project_hh | -hh |
| HD | develop | hd | project_hd | -hd |

```powershell
pwsh -NoProfile -File scripts/stack/New-StackRelease.ps1 -Spec ./release-spec.json -Variant HH
pwsh -NoProfile -File scripts/stack/New-StackRelease.ps1 -Spec ./release-spec.json -Variant HD
```

用顶层 `project_variant` 设置默认值，命令行优先。摆包目录分别位于 stage_dir 下的 hh 和 hd 子目录。加 `-NoZip` 可先核对文件和 release.json。没有 variants、没有 project_variant 且不传参数的旧说明文件沿用原流程，不会自动获得分支校验。

## 准备预编译产物

为两个版本分别保留程序，避免第二次构建覆盖第一次的产物。在干净的 rs-server 检出目录中按实际需要设置项目类型。下面的命令检查当前检出是否是指定分支的最新提交，保留当前分支不变。首次配置时确认 origin 指向相应 Gitee 仓库。

```powershell
$kind = 'hh'  # 或 hd
$branch = if ($kind -eq 'hh') { 'hh-develop' } else { 'develop' }
git fetch origin
if ($LASTEXITCODE) { throw '拉取失败' }
$env:RS_SERVER_COMMIT = git rev-parse HEAD
if ($LASTEXITCODE -or $env:RS_SERVER_COMMIT -ne (git rev-parse "origin/$branch") -or (git status --porcelain)) { throw '请使用指定分支的干净检出' }
cargo build --release --locked --bin rs-server --no-default-features --features $kind
if ($LASTEXITCODE) { throw 'rs-server 编译失败' }
npm --prefix web/metadata ci
if ($LASTEXITCODE) { throw '元数据网页依赖安装失败' }
npm --prefix web/metadata run build
if ($LASTEXITCODE) { throw '元数据网页构建失败' }
```

在 gen-model 根目录用同一个 $kind 构建模型服务。将 target/release 下的程序复制到各自的来源目录，再切换类型。

```powershell
cargo build --release --locked -p aios-server --bin aios-database --no-default-features --features "project_$kind,http_api,collab_relay"
```

### HD 增量校核包

本地默认用 HD，对应 rs-server 的 `develop`。在 `variants.hd` 中把 `backend_repo` 指向编译模型后端的干净 gen-model 工作树，摆包时就能把程序中的短提交号唯一解析为完整提交号。模型后端、入口、监控面板和代理须来自同一个提交。要运行增量校核，构建时显式启用 `rvm_verify`：

```powershell
cargo build --release --locked -p aios-server --bin aios-database --features project_hd,http_api,collab_relay,rvm_verify
$rsCommit = git -C $RsRepo rev-parse --verify origin/develop
python -I -B scripts/stack/verify_monitor_delivery.py $Package --rs-commit $rsCommit --variant HD --complete
```

完整校验还检查服务、配置模板、双端网页引擎与资源。它不能替代从 ZIP 启动的模型核验或原厂 RVM 导出。显式发布 HH 才选 `--variant HH`，对应 `origin/hh-develop`；不切换远端默认分支。

## 核对来源

打包脚本支持离线运行。它使用 rs_server_repo 中上次 fetch 得到的 origin 分支引用。在打包前更新该引用可核对远端最新提交。脚本读取 rs-server 程序内的完整提交和版本，检查核化专用 Excel 路由与项目类型是否相符，并检查模型服务的项目标记。未标记的旧程序需按上面的命令重新构建。两种程序的 SHA-256 都必须与摆包后的文件一致。编译标记用于识别误配，不能替代签名或构建证明。

检查 release.json 的 project_variant 和 components 下 rs-server 的 branch、commit、variant、sha256。HH 启动后可用 `GET /api/metadata/meta` 核对 `projectVariant` 为 `hh`。旧版 HD 接口可能没有该字段。Linux 移植见 [Linux 打包说明](../linux/README.md)。
