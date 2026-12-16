<#
.SYNOPSIS
    一键产出 AMS 本地运行包（程序 + Web；不带 workspace\）。

.DESCRIPTION
    全链路（Q6=本机脚本 / Q7=全链路）：
        构建 backend + web(wasm)  →  组包（程序 + Web）  →  组装 CHANGELOG
        →  冒烟门（起服务、health + 首页含 rs-plant.js）  →  zip + sha256 清单

    包内布局（只有这一档 runtime）：
        <包根>\
          aios-database.exe            后端（gen-model）
          web\                         plant-ui Web 静态资源（wasm/字体/贴图；不含冗余 meshes）
          bin\surreal.exe              官方 SurrealDB 4.0.2，使用独立的 SurrealKV 数据目录
          resource\surreal\*.surql     连接后初始化数据库函数所需的同版脚本
          schema\e3d210|e3d31\         e3d_version 选择的 attlib / *vir.dat（未配置默认 e3d210）
          DbOption.toml                不带本机路径的出厂配置
          .first-run-pending           首跑哨兵，向导「完成」时删除
          tools\gen_ams.exe            RVM 比对页：生成我们的 RVM
          tools\rvm_compare.exe        RVM 比对页：和 E3D 导出的 RVM 对拍
          scripts\e3d\                 run_ams_c_entrymacro.bat、launch_detached.ps1（des.exe -tty）
          Start-AMS.ps1 / .cmd         通过 -Workspace / AMS_WORKSPACE 指向外部运行环境
          Start-Surreal.ps1            通过包内 scripts\Start-Surreal8009.ps1 在前台起本地库
          Rollback.ps1
          CHANGELOG.md                 后端 + 前端两节（Q4=A）
          release.json                 程序文件 sha256 清单 + 资源摘要 + 冒烟结果

    workspace\ 一律不进包（2026-09-15 起，-IncludeWorkspace / -ExcludeMeshes 两个开关已删）。
    那套东西是**打包机现场**的运行目录：config\、search-index\、accel_tree_*.snapshot 与
    assets\ 全都带着本机项目的痕迹（快照按项目名命名、assets 里混着这台机器跑出来的
    meshes / temp / archives），发出去既撑大 zip 又让现场以为那是自己的数据。运行期资源
    由目标环境自己提供：Start-AMS.ps1 -Workspace <路径> 或 AMS_WORKSPACE 指过去，不指就用
    包根（assets 缺失时后端自己在包根下建）。

    版本纪律（Q8）：版本号以两仓 Cargo.toml 为准；每次正常构建另生成唯一 build_id，
    默认 ZIP 名同时携带版本号与 build_id。输出 zip 已存在则拒绝执行（-Force 覆盖）；
    CHANGELOG 找不到当版条目时只警告、不中止。releases 目录不自动清理旧构建，
    让后续二进制 patch 始终有精确的源包可取。

    本机持久库使用官方 SurrealDB 4.0.2，数据在工作区 .surreal\aios-surreal4。
    介质顺序为 -StoreMode、AIOS_STORE_MODE、DbOption.toml 的 store_mode、surrealkv。
    仅显式 -SmokeStoreMode mem 构建的包支持进程内存库。旧 RocksDB 数据目录保持不动。
    包内不携带初始化账号和密码。首次起本地新库时使用目标机运行配置或生成随机凭据。

    冒烟门（Q9，三腿）：A 腿出厂配置起服务考「设置模式 + 向导页」；B 腿本机配置全启动考
    health + 首页 + medium；C 腿走出厂默认那条路：本机配置把 v_port 指到 18010、不预先起库，
    包内 Start-AMS.ps1 不给 -StoreMode、以一个空的外部目录当 -Workspace 起服务——它得自己用包内
    surreal.exe 在 18010 起库，考 medium=surrealkv + durable=true + 数据目录真落盘 + 服务没拉子进程 +
    /config.json 的 db 段指向这台库——验的是「解压后直接启动就落到 SurrealKV 并连上包内库」。端口被占或起不来则跳过/失败并在
    release.json / 产物名旁标「未冒烟」，不静默放行（-StrictSmoke 改为任一腿失败即中止、不出包）。

    资源不进包的部分（见 ADR-068）：SurrealDB 数据目录与源模型不打入 zip。

.PARAMETER SkipBuild
    复用现成程序产物（本次 0.1.19 发布走这条：Q1=A 用已随发布验证的包内那份 exe/web），
    从 -SourcePackage 取 aios-database.exe 与 web\（自动剔除冗余的 web\assets\meshes）。

.PARAMETER ReuseWebFromZip
    正常重建后端，但从一份既有、三腿冒烟全过的 zip 复用 web\。
    适合后端单独发版，避免把 plant-ui 工作树中的未提交改动夹进同一版本号。

.PARAMETER BuildId
    本次后端二进制的唯一构建号。正常构建默认生成与 build.rs 缺省同形的
    <Cargo版本>+g<提交12位>.<构建Unix秒>[.dirty]，写入 EXE ProductVersion、
    version --json 与 release.json；默认 ZIP 文件名也带这个构建号，禁止同一 Cargo
    版本的后续包覆盖前一份 patch 基线。-SkipBuild 时必须沿用源 EXE 自报的构建号。
    部署面板（网页「对比本地包」、代理的路径对比与单服务升级）只认这个形状，
    别的形状在面板上是「未识别版本号」「未知版本」。

.PARAMETER SkipSmoke
    跳过冒烟门，产物标「未冒烟（-SkipSmoke）」。

.PARAMETER Workspace
    打包机上的现场运行目录。**它的内容一个字节都不进包**，只被三处读：B / C 两腿冒烟拿它的
    DbOption.toml 当「本机真配置」、B 腿把 PLANT_ASSET_ROOT 指向它的 assets\、Rollback.ps1
    的默认回退目标。缺它只影响冒烟，不影响产物。

.PARAMETER SurrealExe
    官方 SurrealDB 4.0.2 的路径。未传时按仓库与 Workspace 路径自动寻找。

.PARAMETER SmokeStoreMode
    B 腿默认使用 surrealkv，在隔离目录与端口启动包内数据库。
    显式 mem 时以 kv_mem 特性编译后端。复用后端仅接受清单及哈希可验证此特性的包。

.PARAMETER BackendTargetDir
    可选的独立 Cargo target 目录；机器上已有 release exe 正在运行、Windows 锁住默认输出时使用。

.PARAMETER Force
    覆盖已存在的同名输出 zip / 暂存目录。

.EXAMPLE
    # 复用包内 exe/web，以独立 SurrealKV 目录冒烟
    ./scripts/New-LocalRelease.ps1 -SkipBuild

    # 只重建后端，复用上一版已验证 Web
    ./scripts/New-LocalRelease.ps1 -ReuseWebFromZip releases\ams-local-0.1.21-full.zip -StrictSmoke
#>
[CmdletBinding()]
param(
    [string]$BackendVersion,
    [string]$BuildId,
    [string]$WebVersion,
    [string]$RepoRoot,
    [string]$PlantUiRoot,
    [string]$Workspace = 'D:\work\plant-code\old\test-worklspace\bin',
    [string]$SourcePackage,
    [string]$SurrealExe,
    [string]$BackendTargetDir,
    [string]$OutDir,
    [string]$Name,
    [switch]$SkipBuild,
    [switch]$IncludePc,
    [string]$ReuseWebFromZip,
    [switch]$SkipSmoke,
    [ValidateSet('mem', 'surrealkv')][string]$SmokeStoreMode = 'surrealkv',
    [int]$SmokeTimeoutSeconds = 90,
    [ValidateRange(1, 65535)][int]$SmokeHttpPort = 9099,
    [switch]$StrictSmoke,
    [ValidateSet('Optimal', 'Fastest', 'NoCompression')][string]$CompressionLevel = 'Optimal',
    [switch]$Force
)

function Get-Sha256Compat([string]$LiteralPath) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $stream = [System.IO.File]::OpenRead($LiteralPath)
        try { return ([System.BitConverter]::ToString($sha.ComputeHash($stream)) -replace '-', '').ToLowerInvariant() }
        finally { $stream.Dispose() }
    } finally { $sha.Dispose() }
}

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression | Out-Null
Add-Type -AssemblyName System.IO.Compression.FileSystem | Out-Null

function Write-Step([string]$msg) { Write-Host "==> $msg" -ForegroundColor Cyan }
function Write-Warn2([string]$msg) { Write-Host "[!] $msg" -ForegroundColor Yellow }

function Copy-WebFromReleaseZip([string]$ZipPath, [string]$Destination) {
    if (-not (Test-Path -LiteralPath $ZipPath -PathType Leaf)) {
        throw "复用 Web 的发布包不存在：$ZipPath"
    }
    New-Item -ItemType Directory -Force $Destination | Out-Null
    $resolvedZip = (Resolve-Path -LiteralPath $ZipPath).Path
    $archive = [System.IO.Compression.ZipFile]::OpenRead($resolvedZip)
    $copied = 0
    try {
        foreach ($entry in $archive.Entries) {
            if (-not $entry.FullName.StartsWith('web/', [StringComparison]::OrdinalIgnoreCase)) { continue }
            if (-not $entry.Name) { continue }
            if ($entry.FullName -match '^web/assets/meshes/') { continue }
            $relative = $entry.FullName.Substring(4).Replace('/', [IO.Path]::DirectorySeparatorChar)
            $target = Join-Path $Destination $relative
            New-Item -ItemType Directory -Force (Split-Path -Parent $target) | Out-Null
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $target, $true)
            $copied++
        }
    }
    finally {
        $archive.Dispose()
    }
    if ($copied -eq 0) { throw "$ZipPath 中没有可复用的 web/ 文件" }
    return $copied
}

function Get-CargoVersion([string]$cargoToml) {
    if (-not (Test-Path -LiteralPath $cargoToml)) { throw "找不到 Cargo.toml：$cargoToml" }
    $m = [regex]::Match((Get-Content -LiteralPath $cargoToml -Raw), '(?m)^\s*version\s*=\s*"([^"]+)"')
    if (-not $m.Success) { throw "$cargoToml 里没读到 version" }
    return $m.Groups[1].Value
}

function ConvertTo-FileToken([string]$value) {
    $token = ($value -replace '[^A-Za-z0-9._-]', '_').Trim('_')
    if ($token.Length -gt 64) { $token = $token.Substring(0, 64) }
    if (-not $token) { throw "构建号无法转换成文件名：$value" }
    return $token
}

function Get-AiosBuildInfo([string]$exe) {
    $savedPreference = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $json = @(& $exe version --json 2>&1)
        $jsonExit = $LASTEXITCODE
    }
    finally {
        $ErrorActionPreference = $savedPreference
    }
    if ($jsonExit -eq 0) {
        try {
            $parsed = ($json -join "`n") | ConvertFrom-Json
            if ($parsed.product -eq 'aios-database' -and $parsed.version -and $parsed.build_id) {
                return $parsed
            }
        }
        catch {}
    }
    $plain = @(& $exe --version 2>&1)
    if ($LASTEXITCODE -ne 0) { throw "无法读取后端版本：$exe" }
    $match = [regex]::Match(($plain -join ' '), '(?i)\baios-database\s+([^\s]+)')
    if (-not $match.Success) { throw "后端 --version 输出无法识别：$($plain -join ' ')" }
    return [pscustomobject]@{
        product = 'aios-database'
        version = $match.Groups[1].Value
        build_id = $match.Groups[1].Value
        git_commit = $null
    }
}

function Get-LocalBackendFeatures([string]$Mode, [switch]$Reuse, [string]$Source) {
    $hasMemory = $Mode -eq 'mem'
    if ($Reuse) {
        $manifestPath = Join-Path $Source 'release.json'
        $hasMemory = $false
        if (Test-Path -LiteralPath $manifestPath -PathType Leaf) {
            $manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
            $hasMemory = $manifest.backend_features -contains 'kv_mem' -and
                $manifest.backend_sha256 -eq (Get-Sha256Compat (Join-Path $Source 'aios-database.exe'))
        }
        if ($Mode -eq 'mem' -and -not $hasMemory) {
            throw '复用后端缺少可核验的 kv_mem 特性。请移除 -SkipBuild 后以 -SmokeStoreMode mem 重建。'
        }
    }
    if ($hasMemory) { return 'http_api,kv_mem' }
    return 'http_api'
}

function Get-LocalSurrealVersion([string]$Exe) {
    $text = (& $Exe version) -join ' '
    if ($LASTEXITCODE -ne 0) { throw '数据库版本检查失败。' }
    Assert-Surreal4Version (($text.Trim() -split '\s+')[0])
    return $text.Trim()
}

function Write-LocalSurrealScripts([string]$stage, [string]$scriptDir) {
    $scripts = Join-Path $stage 'scripts'
    New-Item -ItemType Directory -Force $scripts | Out-Null
    $utf8 = [Text.UTF8Encoding]::new($true)
    # Windows PowerShell 5.1 需要 BOM 才能可靠读取中文错误信息。
    foreach ($name in 'Surreal4.ps1', 'Start-Surreal8009.ps1') {
        [IO.File]::WriteAllText((Join-Path $scripts $name), [IO.File]::ReadAllText((Join-Path $scriptDir $name)), $utf8)
    }
    $localSurreal = @'
. (Join-Path $PSScriptRoot 'Surreal4.ps1')
$LocalSurrealDefault = 'surrealkv://.surreal/aios-surreal4'

function Resolve-LocalSurrealStore([string]$Datastore, [string]$BaseDir) {
    $uri = Resolve-Surreal4Datastore $Datastore $BaseDir
    if ($uri -match '/\.surreal/ams(?:/|$)') { throw '旧版本保留目录不能用来启动 4.0.2。' }
    return $uri
}

function Resolve-LocalStoreMode([string]$Mode, [string]$Root) {
    switch ($Mode.Trim().ToLowerInvariant().Replace('_', '-')) {
        { $_ -in '', 'surrealkv', 'surreal-kv' } { return 'surrealkv' }
        { $_ -in 'rocksdb', 'external', 'spawned-rocksdb' } { return 'rocksdb' }
        { $_ -in 'mem', 'memory', 'kv-mem', 'embedded-mem', 'spawned-mem' } {
            $manifest = Get-Content -LiteralPath (Join-Path $Root 'release.json') -Raw -Encoding UTF8 | ConvertFrom-Json
            if ($manifest.backend_features -notcontains 'kv_mem' -or
                $manifest.backend_sha256 -ne (Get-FileHash -LiteralPath (Join-Path $Root 'aios-database.exe')).Hash) {
                throw '此包的后端未经核验支持 kv_mem。请使用 surrealkv 或以 -SmokeStoreMode mem 重建。'
            }
            return 'mem'
        }
        default { throw '无法识别 store_mode，请设置 surrealkv 或 mem。' }
    }
}

# 仅处理 DbOption.toml 顶层的单行字符串和整数，保留各节内同名字段。
function Get-LocalDbKey([string]$Text, [string]$Key) {
    $head = ($Text -split '(?m)^[ \t]*\[', 2)[0]
    $raw = [regex]::Match($head, '(?m)^[ \t]*' + [regex]::Escape($Key) + '[ \t]*=[ \t]*(.+)$').Groups[1].Value.Trim()
    if ($raw.StartsWith('"""') -or $raw.StartsWith("'''")) { throw "数据库配置项 $Key 不支持多行字符串。" }
    if (-not $raw) { return '' }
    if ($raw -match '^("(?:\\.|[^"\\])*")\s*(?:#.*)?$') {
        try { return (ConvertFrom-Json -InputObject $Matches[1] -ErrorAction Stop) }
        catch { throw "无法读取数据库配置项 $Key，请检查字符串转义。" }
    }
    if ($raw -match "^'([^']*)'\s*(?:#.*)?$" -or $raw -match '^([0-9]+)\s*(?:#.*)?$') { return $Matches[1] }
    throw "数据库配置项 $Key 必须是单行字符串或整数。"
}

function Set-LocalDbKeys([string]$Text, [hashtable]$Values) {
    $head = ($Text -split '(?m)^[ \t]*\[', 2)[0]
    $tail = $Text.Substring($head.Length)
    foreach ($key in $Values.Keys) {
        $pattern = '(?m)^[ \t]*' + [regex]::Escape($key) + '[ \t]*=.*(?:\n|$)'
        if ($head -match $pattern) { $null = Get-LocalDbKey $head $key }
        $head = [regex]::Replace($head, $pattern, '')
        $head = $head.TrimEnd() + "`r`n$key = " + (ConvertTo-Json -InputObject $Values[$key] -Compress) + "`r`n"
    }
    return $head + $tail
}

function Get-LocalDbCredentials([string]$ConfigPath, [string]$Store) {
    $text = [IO.File]::ReadAllText($ConfigPath)
    $user = Get-LocalDbKey $text 'v_user'
    $pass = Get-LocalDbKey $text 'v_password'
    $manifest = Join-Path $Store.Substring('surrealkv://'.Length) 'manifest'
    if (-not $user -and -not $pass) {
        $user = $env:SURREAL_USER
        $pass = $env:SURREAL_PASS
        if (-not $user -and -not $pass -and -not (Test-Path -LiteralPath $manifest)) {
            $user = 'u' + [Guid]::NewGuid().ToString('N')
            $bytes = New-Object byte[] 32
            $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
            try { $rng.GetBytes($bytes); $pass = [Convert]::ToBase64String($bytes) }
            finally { $rng.Dispose() }
        }
        Assert-Surreal4Credentials $user $pass
        # 只改解压后的运行配置，让后端和本地数据库使用同一对凭据。
        $text = Set-LocalDbKeys $text @{ v_user = $user; v_password = $pass }
        [IO.File]::WriteAllText($ConfigPath, $text, [Text.UTF8Encoding]::new($false))
    }
    Assert-Surreal4Credentials $user $pass
    return @{ User = $user; Password = $pass }
}

function Test-LocalDbListener([ValidateRange(1,65535)][int]$Port) {
    return [bool]([Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners() |
        Where-Object { $_.Port -eq $Port } | Select-Object -First 1)
}

function Assert-LocalSurrealReady([string]$DbHost, [ValidateRange(1,65535)][int]$Port) {
    $url = [UriBuilder]::new('http', $DbHost, $Port).Uri.GetLeftPart([UriPartial]::Authority)
    $reply = Invoke-WebRequest -Uri "$url/version" -UseBasicParsing -TimeoutSec 3 -MaximumRedirection 0
    if ($reply.StatusCode -ne 200) { throw '无法确认数据库版本。' }
    Assert-Surreal4Version $reply.Content
    $reply = Invoke-WebRequest -Uri "$url/health" -UseBasicParsing -TimeoutSec 3 -MaximumRedirection 0
    if ($reply.StatusCode -ne 200) { throw 'SurrealDB 尚未就绪。' }
}

function Test-LocalStoreHealth($Health, [string]$Mode) {
    $db = $Health.sul_db
    return $db.connected -is [bool] -and $db.connected -and $db.medium -eq $Mode -and
        $db.durable -is [bool] -and $db.durable -eq ($Mode -ne 'mem')
}

function New-LocalSurrealStartInfo([string]$Root, [string]$ConfigPath, [string]$Datastore,
        [string]$DbHost, [ValidateRange(1,65535)][int]$Port, [string]$LogRoot) {
    $store = Resolve-LocalSurrealStore $Datastore $Root
    $ipv6Flag = if ($DbHost -eq [Net.IPAddress]::IPv6Loopback.ToString()) { '-IPv6' } else { '' }
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    New-Item -ItemType Directory -Force $LogRoot | Out-Null
    # 后台用独立 PowerShell 执行与前台相同的入口，凭据由子进程直接读取运行配置。
    # cmd 只负责日志重定向，不让持久服务占住调用者的输出管道。
    $launcher = Join-Path $Root 'Start-Surreal.ps1'
    $stdout = Join-Path $LogRoot "$stamp.surreal.stdout.log"
    $stderr = Join-Path $LogRoot "$stamp.surreal.stderr.log"
    $line = '/d /s /c ""%LOCAL_PS%" -NoProfile -ExecutionPolicy Bypass -File "%LOCAL_SCRIPT%" -Port {0} -Datastore "%LOCAL_STORE%" {1} -ConfigPath "%LOCAL_CONFIG%" 1>"%LOCAL_OUT%" 2>"%LOCAL_ERR%""' -f $Port, $ipv6Flag
    $info = [Diagnostics.ProcessStartInfo]::new($env:ComSpec, $line)
    $info.WorkingDirectory = $Root
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.EnvironmentVariables['LOCAL_PS'] = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $info.EnvironmentVariables['LOCAL_SCRIPT'] = $launcher
    $info.EnvironmentVariables['LOCAL_STORE'] = $store
    $info.EnvironmentVariables['LOCAL_CONFIG'] = $ConfigPath
    $info.EnvironmentVariables['LOCAL_OUT'] = $stdout
    $info.EnvironmentVariables['LOCAL_ERR'] = $stderr
    # 初始账号只用于建库，重启时即使父进程仍设了这两个变量也不能继承。
    $null = Get-LocalDbCredentials $ConfigPath $store
    $info.EnvironmentVariables.Remove('AMS_WORKSPACE')
    $info.EnvironmentVariables.Remove('SURREAL_USER')
    $info.EnvironmentVariables.Remove('SURREAL_PASS')
    return $info
}

function Get-LocalSurrealChild([int]$LauncherParentId, [string]$Exe) {
    # cmd → powershell → surreal.exe。检查父子关系，拒绝认领同路径的其他实例。
    $launcher = Get-CimInstance Win32_Process -Filter "ParentProcessId=$LauncherParentId AND Name='powershell.exe'" |
        Select-Object -First 1
    if ($launcher) {
        Get-CimInstance Win32_Process -Filter "ParentProcessId=$($launcher.ProcessId) AND Name='surreal.exe'" |
            Where-Object {
                # 同一个脚本先执行 surreal.exe version，不能把它的 PID 当成服务进程。
                $_.ExecutablePath -eq $Exe -and $_.CommandLine -match '\s"?start"?\s.*\s"?--bind"?\s'
            } | Select-Object -First 1
    }
}

function Start-LocalSurreal([string]$Root, [string]$ConfigPath, [string]$Datastore,
        [string]$DbHost, [ValidateRange(1,65535)][int]$Port, [string]$LogRoot) {
    if (Test-LocalDbListener $Port) { throw "端口 $Port 已占用，不启动本地库。" }
    $exe = Join-Path $Root 'bin\surreal.exe'
    $info = New-LocalSurrealStartInfo $Root $ConfigPath $Datastore $DbHost $Port $LogRoot
    $stderr = $info.EnvironmentVariables['LOCAL_ERR']
    $shell = [Diagnostics.Process]::Start($info)
    $deadline = (Get-Date).AddSeconds(30)
    do {
        if ($shell.HasExited) { throw "本地 SurrealDB 启动失败，请检查 $stderr" }
        $db = Get-LocalSurrealChild $shell.Id $exe
        if ($db) {
            try { Assert-LocalSurrealReady $DbHost $Port; return $db }
            catch { $reason = $_.Exception.Message }
        }
        Start-Sleep -Milliseconds 300
    } while ((Get-Date) -lt $deadline)
    $child = Get-LocalSurrealChild $shell.Id $exe
    if ($child -and $child.ProcessId -eq $db.ProcessId -and $child.CreationDate -eq $db.CreationDate) {
        Stop-Process -Id $child.ProcessId -Force -ErrorAction SilentlyContinue
    }
    throw "SurrealDB 30 秒内未通过版本与就绪检查。$reason 请检查 $stderr"
}
'@
    [IO.File]::WriteAllText((Join-Path $scripts 'LocalSurreal.ps1'), $localSurreal, $utf8)
    $startSurreal = @'
# 前台启动使用运行目录的 DbOption.toml。初始凭据只通过运行配置或环境变量提供。
param(
    [ValidateRange(1,65535)][int]$Port,
    [string]$Workspace = $env:AMS_WORKSPACE,
    [string]$Datastore,
    [string]$ConfigPath = (Join-Path $PSScriptRoot 'DbOption.toml'),
    [switch]$IPv6
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'scripts\LocalSurreal.ps1')
if (-not $Workspace) { $Workspace = $PSScriptRoot }
if (-not $Datastore) { $Datastore = $LocalSurrealDefault }
if (-not $Port) { $Port = [int](Get-LocalDbKey ([IO.File]::ReadAllText($ConfigPath)) 'v_port') }
if ($Port -le 0 -or $Port -gt 65535) { throw '请指定有效的数据库端口。' }
$store = Resolve-LocalSurrealStore $Datastore (Resolve-Path -LiteralPath $Workspace).Path
$bindIp = if ($IPv6) { '[{0}]' -f [Net.IPAddress]::IPv6Loopback } else { [Net.IPAddress]::Loopback.ToString() }
$credentials = Get-LocalDbCredentials $ConfigPath $store
# 直接调用脚本，凭据只留在 PowerShell 进程内。启动器会核验二进制并在已有 manifest 时撤销凭据。
& (Join-Path $PSScriptRoot 'scripts\Start-Surreal8009.ps1') -SurrealExe (Join-Path $PSScriptRoot 'bin\surreal.exe') `
    -Bind ('{0}:{1}' -f $BindIp, $Port) -Datastore $store @credentials
'@
    [IO.File]::WriteAllText((Join-Path $stage 'Start-Surreal.ps1'), $startSurreal, $utf8)
}

# ── 0. 解析路径与版本 ────────────────────────────────────────────────────────
$scriptDir = if ($PSScriptRoot) { $PSScriptRoot } else { Split-Path -Parent $MyInvocation.MyCommand.Path }
. (Join-Path $scriptDir 'Surreal4.ps1')
if (-not $RepoRoot) { $RepoRoot = Split-Path -Parent $scriptDir }
if (-not $PlantUiRoot) { $PlantUiRoot = Join-Path (Split-Path -Parent $RepoRoot) 'plant-ui' }
if (-not $OutDir) { $OutDir = Join-Path $RepoRoot 'releases' }
if (-not $SurrealExe) {
    $surrealCandidates = @(
        (Join-Path $RepoRoot 'bin\surreal.exe'),
        (Join-Path (Split-Path -Parent $RepoRoot) 'gen-model\bin\surreal.exe'),
        (Join-Path $Workspace 'bin\surreal.exe')
    )
    $SurrealExe = $surrealCandidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
}
if (-not $SurrealExe -or -not (Test-Path -LiteralPath $SurrealExe -PathType Leaf)) {
    throw '找不到官方 SurrealDB 4.0.2。请用 -SurrealExe 指定程序。'
}
$SurrealExe = (Resolve-Path -LiteralPath $SurrealExe).Path
$surrealVersion = Get-LocalSurrealVersion $SurrealExe
if (-not $BackendVersion) { $BackendVersion = Get-CargoVersion (Join-Path $RepoRoot 'Cargo.toml') }
if (-not $WebVersion) { $WebVersion = Get-CargoVersion (Join-Path $PlantUiRoot 'Cargo.toml') }
if (-not $SourcePackage) { $SourcePackage = Join-Path $OutDir "ams-local-$BackendVersion" }
$backendGitCommit = (& git -C $RepoRoot rev-parse HEAD 2>$null)
if ($LASTEXITCODE -ne 0 -or -not $backendGitCommit) { $backendGitCommit = 'unknown' }
else { $backendGitCommit = $backendGitCommit.Trim() }
$e3dIoRoot = Join-Path (Split-Path -Parent $RepoRoot) 'vendor\e3d-io'
$e3dIoGitCommit = (& git -C $e3dIoRoot rev-parse HEAD 2>$null)
if ($LASTEXITCODE -ne 0 -or -not $e3dIoGitCommit) { $e3dIoGitCommit = 'unknown' }
else { $e3dIoGitCommit = $e3dIoGitCommit.Trim() }
if ($SkipBuild -and $ReuseWebFromZip) {
    throw "-SkipBuild 与 -ReuseWebFromZip 互斥：前者复用 exe+web，后者只复用 web"
}

$webSource = 'built-from-plant-ui'
$webSourceSha256 = $null
if ($ReuseWebFromZip) {
    $ReuseWebFromZip = (Resolve-Path -LiteralPath $ReuseWebFromZip -ErrorAction Stop).Path
    if ($ReuseWebFromZip -notmatch '(?i)\.zip$') {
        throw "-ReuseWebFromZip 必须指向 .zip：$ReuseWebFromZip"
    }
    $priorManifestPath = [regex]::Replace($ReuseWebFromZip, '(?i)\.zip$', '.release.json')
    if (-not (Test-Path -LiteralPath $priorManifestPath -PathType Leaf)) {
        throw "复用 Web 前必须有同名发布清单：$priorManifestPath"
    }
    $priorManifest = Get-Content -LiteralPath $priorManifestPath -Raw | ConvertFrom-Json
    if ($priorManifest.plant_ui_version -ne $WebVersion) {
        throw "复用包 plant-ui=$($priorManifest.plant_ui_version)，当前声明=$WebVersion；拒绝错标版本"
    }
    $priorSmoke = $priorManifest.smoke
    if ($priorSmoke.status -ne 'passed' -or
        $priorSmoke.setup_leg.status -ne 'passed' -or
        ($priorSmoke.surrealkv_leg.status -ne 'passed' -and $priorSmoke.rocks_leg.status -ne 'passed')) {
        throw "复用包三腿冒烟未全部通过，不能作为 Web 来源：$priorManifestPath"
    }
    $webSourceSha256 = Get-Sha256Compat $ReuseWebFromZip
    if ($priorManifest.zip.sha256 -and $priorManifest.zip.sha256 -ne $webSourceSha256) {
        throw "复用包 SHA-256 与发布清单不一致：$ReuseWebFromZip"
    }
    $webSource = "reused-from:$([IO.Path]::GetFileName($ReuseWebFromZip))"
}

$buildEpoch = $null
if ($SkipBuild) {
    $sourceExeForIdentity = Join-Path $SourcePackage 'aios-database.exe'
    if (-not (Test-Path -LiteralPath $sourceExeForIdentity -PathType Leaf)) {
        throw "缺可读取构建号的源 EXE：$sourceExeForIdentity"
    }
    $sourceBuildInfo = Get-AiosBuildInfo $sourceExeForIdentity
    if ($BuildId -and [string]$sourceBuildInfo.build_id -ne [string]$BuildId) {
        throw "-SkipBuild 不能改写构建号：指定 $BuildId，源 EXE 自报 $($sourceBuildInfo.build_id)"
    }
    $BuildId = [string]$sourceBuildInfo.build_id
}
else {
    $buildEpoch = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    if (-not $BuildId) {
        $gitCommit = ((& git -C $RepoRoot rev-parse --short=12 HEAD 2>$null) -join '').Trim()
        if ($LASTEXITCODE -ne 0 -or -not $gitCommit) {
            throw "无法读取 git 提交，不能生成可追溯的发布构建号"
        }
        $gitStatus = @(& git -C $RepoRoot status --porcelain --untracked-files=no 2>$null)
        if ($LASTEXITCODE -ne 0) {
            throw "无法读取 git 工作树状态，不能判断发布构建是否 dirty"
        }
        $dirtySuffix = if ($gitStatus.Count -gt 0) { '.dirty' } else { '' }
        $BuildId = "$BackendVersion+g$gitCommit.$buildEpoch$dirtySuffix"
    }
}
$BuildId = $BuildId.Trim()
if (-not $BuildId.StartsWith("$BackendVersion+", [StringComparison]::Ordinal)) {
    if ($SkipBuild -and $BuildId -eq $BackendVersion) {
        Write-Warn2 "源 EXE 是旧式版本身份（只有 $BackendVersion，没有独立 build_id）；允许复用，但不满足新版 patch 基线约定"
    }
    else {
        throw "构建号必须以 Cargo 版本加 '+' 开头：期望 $BackendVersion+...，实际 $BuildId"
    }
}
if ($BuildId -notmatch '^\d+\.\d+\.\d+\+g[0-9a-f]+(\.[0-9]+)*(\.dirty)?$') {
    Write-Warn2 "构建号 $BuildId 不是 <版本>+g<提交>.<Unix秒>[.dirty] 形状：部署面板认不出这个后端（对比本地包显示「未识别版本号」，路径对比显示「未知版本」）"
}

# 只剩这一档：workspace\ 不再进包，runtime-workspace / full 两档随两个开关一起退役。
$packageTier = 'runtime'
$backendFeatures = Get-LocalBackendFeatures $SmokeStoreMode -Reuse:$SkipBuild -Source $SourcePackage
if (-not $Name) {
    $Name = "ams-local-$(ConvertTo-FileToken $BuildId)-$packageTier"
}

$stage = Join-Path $OutDir $Name
$zip = Join-Path $OutDir "$Name.zip"

Write-Step "版本：backend $BackendVersion / build $BuildId / plant-ui $WebVersion"
Write-Step "Web 来源：$webSource"
Write-Step "输出：$zip"

# ── 1. 版本纪律：拒绝覆盖（Q8） ──────────────────────────────────────────────
if ((Test-Path -LiteralPath $zip) -and -not $Force) {
    throw "输出已存在：$zip`n同一构建已发布则拒绝执行；确要覆盖加 -Force。releases 旧构建不自动清理，供 patch 使用。"
}
if (Test-Path -LiteralPath $stage) {
    if (-not $Force) { throw "暂存目录已存在：$stage（-Force 清掉重来）" }
    Remove-Item -LiteralPath $stage -Recurse -Force
}
New-Item -ItemType Directory -Force $stage | Out-Null
# $Workspace 只供冒烟与 Rollback 默认值使用；缺席不影响出包，到冒烟那一步再说。
if (-not (Test-Path -LiteralPath $Workspace)) {
    Write-Warn2 "打包机现场目录不存在：$Workspace（不影响产物；B / C 两腿冒烟会因此跳过）"
}

# ── 2. 程序产物：构建 或 复用（Q1=A 复用包内已验证那份） ─────────────────────
if ($IncludePc) {
    Push-Location $PlantUiRoot
    try {
        Write-Step "构建 Windows PC 客户端"
        cargo build --release --locked -p rs-plant --bin rs-plant
        if ($LASTEXITCODE) { throw "PC 构建失败" }
        $pcTarget = (cargo metadata --no-deps --format-version 1 | ConvertFrom-Json).target_directory
        if ($LASTEXITCODE) { throw "无法读取 PC 构建目录" }
        $pcExe = Join-Path $pcTarget 'release\rs-plant.exe'
    } finally { Pop-Location }
}
$webStage = Join-Path $stage 'web'
$backendPdb = $null
if ($SkipBuild) {
    Write-Step "复用现成程序产物：$SourcePackage"
    $srcExe = Join-Path $SourcePackage 'aios-database.exe'
    $srcWeb = Join-Path $SourcePackage 'web'
    if (-not (Test-Path -LiteralPath $srcExe)) { throw "缺 exe：$srcExe" }
    if (-not (Test-Path -LiteralPath $srcWeb)) { throw "缺 web：$srcWeb" }
    Copy-Item -LiteralPath $srcExe -Destination (Join-Path $stage 'aios-database.exe')
    # 复制 web，但剔除冗余的 web\assets\meshes（后端从 PLANT_ASSET_ROOT=workspace\assets 供 mesh）
    $skipped = 0
    Get-ChildItem -LiteralPath $srcWeb -Recurse -File | ForEach-Object {
        if ($_.FullName -match '\\assets\\meshes\\') { $script:skipped++; return }
        $rel = $_.FullName.Substring($srcWeb.Length + 1)
        $dest = Join-Path $webStage $rel
        New-Item -ItemType Directory -Force (Split-Path -Parent $dest) | Out-Null
        Copy-Item -LiteralPath $_.FullName -Destination $dest
    }
    if ($skipped -gt 0) { Write-Step "web 剔除冗余 meshes $skipped 个（后端从 workspace\assets 供数）" }
}
else {
    if ($ReuseWebFromZip) {
        Write-Step "复用已验证 Web：$ReuseWebFromZip"
        $copiedWeb = Copy-WebFromReleaseZip $ReuseWebFromZip $webStage
        Write-Step "Web 复用完成：$copiedWeb 个文件"
    }
    else {
        Write-Step "构建 web(wasm)：$PlantUiRoot"
        Push-Location $PlantUiRoot
        try {
            & (Join-Path $PlantUiRoot 'scripts\build-wasm.ps1')
            if ($LASTEXITCODE) { throw "build-wasm 失败（exit $LASTEXITCODE）" }
        }
        finally { Pop-Location }
    }
    Write-Step "构建 backend：$RepoRoot"
    Push-Location $RepoRoot
    $previousTargetDir = $env:CARGO_TARGET_DIR
    $previousBuildId = $env:AIOS_BUILD_ID
    $previousBuildEpoch = $env:AIOS_BUILD_EPOCH
    $previousRustFlags = $env:RUSTFLAGS
    $previousReleaseDebug = $env:CARGO_PROFILE_RELEASE_DEBUG
    try {
        if ($BackendTargetDir) { $env:CARGO_TARGET_DIR = $BackendTargetDir }
        $env:AIOS_BUILD_ID = $BuildId
        $env:AIOS_BUILD_EPOCH = [string]$buildEpoch
        # 发布包留 PDB（GitHub #78）：仓库与用户级 cargo 配置都给 MSVC 链接加了 /DEBUG:NONE、debuginfo=0，崩溃偏移解不到
        # 符号。RUSTFLAGS 一给就整体顶掉配置里的 rustflags，这里只把 -Z threads=8 带回来；行表级调试信息够把偏移解到函数与行号。
        $env:RUSTFLAGS = '-Z threads=8'
        $env:CARGO_PROFILE_RELEASE_DEBUG = 'line-tables-only'
        cargo build --release -p aios-server --features $backendFeatures --bin aios-database
        if ($LASTEXITCODE) { throw "cargo build 失败（exit $LASTEXITCODE）" }
    }
    finally {
        if ($null -eq $previousTargetDir) { Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue }
        else { $env:CARGO_TARGET_DIR = $previousTargetDir }
        if ($null -eq $previousBuildId) { Remove-Item Env:AIOS_BUILD_ID -ErrorAction SilentlyContinue }
        else { $env:AIOS_BUILD_ID = $previousBuildId }
        if ($null -eq $previousBuildEpoch) { Remove-Item Env:AIOS_BUILD_EPOCH -ErrorAction SilentlyContinue }
        else { $env:AIOS_BUILD_EPOCH = $previousBuildEpoch }
        if ($null -eq $previousRustFlags) { Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue }
        else { $env:RUSTFLAGS = $previousRustFlags }
        if ($null -eq $previousReleaseDebug) { Remove-Item Env:CARGO_PROFILE_RELEASE_DEBUG -ErrorAction SilentlyContinue }
        else { $env:CARGO_PROFILE_RELEASE_DEBUG = $previousReleaseDebug }
        Pop-Location
    }
    $builtExe = if ($BackendTargetDir) {
        Join-Path $BackendTargetDir 'release\aios-database.exe'
    } else {
        Join-Path $RepoRoot 'target\release\aios-database.exe'
    }
    if (-not $BackendTargetDir -and -not (Test-Path -LiteralPath $builtExe)) {
        $builtExe = 'D:\Rust\target\release\aios-database.exe'
    }
    if (-not (Test-Path -LiteralPath $builtExe)) { throw "构建后找不到 aios-database.exe" }
    Copy-Item -LiteralPath $builtExe -Destination (Join-Path $stage 'aios-database.exe')
    # PDB 不进包，按构建号归档在 releases\pdb\<build_id>\（GitHub #78），崩溃转储与偏移照它解符号；release.json 记它的 sha256。
    $builtPdb = Join-Path (Split-Path -Parent $builtExe) 'aios_database.pdb'
    if (Test-Path -LiteralPath $builtPdb) {
        $pdbArchive = Join-Path (Join-Path $OutDir 'pdb') $BuildId
        New-Item -ItemType Directory -Force $pdbArchive | Out-Null
        Copy-Item -LiteralPath $builtPdb -Destination $pdbArchive -Force
        $backendPdb = [ordered]@{ path = (Join-Path $pdbArchive 'aios_database.pdb'); sha256 = Get-Sha256Compat $builtPdb }
        Write-Step "PDB 归档：$pdbArchive"
    }
    else {
        Write-Warn2 "没有找到 $builtPdb：这一包的崩溃偏移解不到符号"
    }
    if (-not $ReuseWebFromZip) {
        $pub = Join-Path $PlantUiRoot 'web\public'
        Get-ChildItem -LiteralPath $pub -Recurse -File | ForEach-Object {
            if ($_.FullName -match '\\assets\\meshes\\') { return }
            $rel = $_.FullName.Substring($pub.Length + 1)
            $dest = Join-Path $webStage $rel
            New-Item -ItemType Directory -Force (Split-Path -Parent $dest) | Out-Null
            Copy-Item -LiteralPath $_.FullName -Destination $dest
        }
    }
}
if (-not (Test-Path -LiteralPath (Join-Path $webStage 'pkg\rs-plant_bg.wasm'))) {
    throw "web 组装后缺 pkg\rs-plant_bg.wasm，无法继续"
}
$backendBuildInfo = Get-AiosBuildInfo (Join-Path $stage 'aios-database.exe')
if ([string]$backendBuildInfo.version -ne [string]$BackendVersion) {
    throw "后端版本与发布名不一致：期望 $BackendVersion，EXE 自报 $($backendBuildInfo.version)"
}
if ([string]$backendBuildInfo.build_id -ne [string]$BuildId) {
    throw "后端构建号与发布名不一致：期望 $BuildId，EXE 自报 $($backendBuildInfo.build_id)"
}
Write-Step "后端构建身份：$($backendBuildInfo.build_id)"
# 旧内嵌向导页 gen-model/web 已淘汰，由 deploy-dash 与 setup API 承担。
# 浏览器包必须以当前页面 origin 为服务地址，不能把打包机的 127.0.0.1:9099/8022
# 烘进发给别人的 ZIP。即使 -SkipBuild 复用旧 Web，也用前端仓当前入口覆盖。
$browserIndex = Join-Path $PlantUiRoot 'web\public\index.html'
if (Test-Path -LiteralPath $browserIndex) {
    Copy-Item -LiteralPath $browserIndex -Destination (Join-Path $webStage 'index.html') -Force
}
else {
    throw "缺浏览器入口：$browserIndex"
}
# 包里不放 web\config.json：服务读盘优先，一份静态文件会盖掉它按现场 DbOption.toml 现算的那份
# （db 段取 v_ip:v_port / surreal_ns / project_name；model / data 两个地址是哨兵值，由 index.html 映射到 origin）。
# plant-ui 的房间归属 / 房间详情直连这个 db 段，静态模板里的 127.0.0.1:8000 / plant 会让它们连错库。
$browserConfigPath = Join-Path $webStage 'config.json'
if (Test-Path -LiteralPath $browserConfigPath) {
    Remove-Item -LiteralPath $browserConfigPath -Force
    Write-Step "剔除 web\config.json（由服务按 DbOption.toml 动态提供）"
}

# SurrealQL 权威脚本已统一收口至 vendor\old-aios-core\resource\surreal；
# 仍随包放入 resource\surreal 以兼容旧版外部进程，优先取 aios-core 权威目录。
$coreSurrealDir = Join-Path (Split-Path -Parent $RepoRoot) 'vendor\old-aios-core\resource\surreal'
$repoSurrealDir = if (Test-Path -LiteralPath $coreSurrealDir -PathType Container) {
    $coreSurrealDir
} else {
    Join-Path $RepoRoot 'resource\surreal'
}
if (-not (Test-Path -LiteralPath $repoSurrealDir -PathType Container)) {
    throw "缺后端 SurrealQL 资源目录：$repoSurrealDir"
}
$surqlSources = @(Get-ChildItem -LiteralPath $repoSurrealDir -Filter '*.surql' -File | Sort-Object Name)
if ($surqlSources.Count -eq 0) {
    throw "后端 SurrealQL 资源目录为空：$repoSurrealDir"
}
$stageSurrealDir = Join-Path $stage 'resource\surreal'
New-Item -ItemType Directory -Force $stageSurrealDir | Out-Null
foreach ($source in $surqlSources) {
    $destination = Join-Path $stageSurrealDir $source.Name
    Copy-Item -LiteralPath $source.FullName -Destination $destination -Force
    if ((Get-Sha256Compat $source.FullName) -ne
        (Get-Sha256Compat $destination)) {
        throw "SurrealQL 资源复制后校验失败：$($source.Name)"
    }
}
Write-Step "包根 SurrealQL 资源已就绪：$($surqlSources.Count) 个文件"

# 版本由 DbOption.e3d_version 显式选择，未配置时默认 e3d210；二进制证据只写诊断日志。
# 真正解析仍必须拿到对应版本的 attlib.dat / *vir.dat。
# 开发态可回落到 e3d-io 源码目录，部署机没有源码，所以两个 schema pack 都必须进包根。
$e3dSchemaSource = Join-Path (Split-Path -Parent $RepoRoot) 'vendor\e3d-io\schema'
if (-not (Test-Path -LiteralPath $e3dSchemaSource -PathType Container)) {
    throw "缺 e3d-io schema 目录：$e3dSchemaSource"
}
$stageSchema = Join-Path $stage 'schema'
$schemaSources = New-Object System.Collections.ArrayList
foreach ($release in 'e3d210', 'e3d31') {
    $sourceRelease = Join-Path $e3dSchemaSource $release
    $destRelease = Join-Path $stageSchema $release
    $manifestSource = Join-Path $sourceRelease 'manifest.json'
    if (-not (Test-Path -LiteralPath $manifestSource -PathType Leaf)) {
        throw "缺 E3D schema manifest：$manifestSource"
    }
    New-Item -ItemType Directory -Force $destRelease | Out-Null
    Copy-Item -LiteralPath $manifestSource -Destination (Join-Path $destRelease 'manifest.json') -Force
    [void]$schemaSources.Add((Get-Item -LiteralPath $manifestSource))

    foreach ($folder in 'binaries', 'catalog') {
        $sourceFolder = Join-Path $sourceRelease $folder
        if (-not (Test-Path -LiteralPath $sourceFolder -PathType Container)) { continue }
        Get-ChildItem -LiteralPath $sourceFolder -Recurse -File | ForEach-Object {
            $rel = $_.FullName.Substring($sourceRelease.Length + 1)
            $destination = Join-Path $destRelease $rel
            New-Item -ItemType Directory -Force (Split-Path -Parent $destination) | Out-Null
            Copy-Item -LiteralPath $_.FullName -Destination $destination -Force
            if ((Get-Sha256Compat $_.FullName) -ne
                (Get-Sha256Compat $destination)) {
                throw "E3D schema 复制后校验失败：$release\$rel"
            }
            [void]$schemaSources.Add($_)
        }
    }
    # Global Project 的 MDB 在 *sys、DB 声明在 *glb；运行时会按文件头 dbnum
    # 惰性跨库打开，所以 glbvir（以及其它项目元数据库模板）不是可选诊断资源。
    foreach ($required in 'attlib.dat', 'desvir.dat', 'catvir.dat', 'dicvir.dat',
        'sysvir.dat', 'comvir.dat', 'misvir.dat', 'glbvir.dat') {
        if (-not (Test-Path -LiteralPath (Join-Path $destRelease "binaries\$required") -PathType Leaf)) {
            throw "$release 缺部署必需 schema 文件：$required"
        }
    }
}
Write-Step "E3D schema packs 已就绪：$($schemaSources.Count) 个文件"

# ── 3. 出厂配置 + 首跑哨兵 + surreal 二进制（都进包根） ──────────────────────
$factoryConfig = Join-Path $scriptDir 'templates\DbOption.factory.toml'
if (-not (Test-Path -LiteralPath $factoryConfig)) { throw "缺出厂配置模板：$factoryConfig" }
Write-Step "包根：出厂 DbOption.toml + 首跑哨兵 + bin\surreal.exe（workspace\ 不进包）"
# 保留设置模式与首跑哨兵。出厂包不得继承模板或打包机的凭据。
Write-LocalSurrealScripts $stage $scriptDir
. (Join-Path $stage 'scripts\LocalSurreal.ps1')
$factoryText = [IO.File]::ReadAllText($factoryConfig)
$factoryText = Set-LocalDbKeys $factoryText @{ v_user = ''; v_password = '' }
[IO.File]::WriteAllText((Join-Path $stage 'DbOption.toml'), $factoryText, [Text.UTF8Encoding]::new($false))
Set-Content -LiteralPath (Join-Path $stage '.first-run-pending') -Value ("shipped by New-LocalRelease " + (Get-Date -Format 'o')) -Encoding ascii
$surrealBinDir = Join-Path $stage 'bin'
New-Item -ItemType Directory -Force $surrealBinDir | Out-Null
$packagedSurrealExe = Join-Path $surrealBinDir 'surreal.exe'
Copy-Item -LiteralPath $SurrealExe -Destination $packagedSurrealExe -Force
if ((Get-Sha256Compat $SurrealExe) -ne
    (Get-Sha256Compat $packagedSurrealExe)) {
    throw "surreal.exe 复制后校验失败：$packagedSurrealExe"
}
Write-Step "SurrealDB 二进制已就绪：$packagedSurrealExe / $surrealVersion"

# RVM 比对页要的两只工具和 E3D 启动脚本。SkipBuild 从源包 tools\ 拷，拷不到只警告；
# 正常构建则编 e3d-model 的 gen_ams / rvm_compare（它不在 gen-model 的 workspace 里）。
$toolStage = Join-Path $stage 'tools'
New-Item -ItemType Directory -Force $toolStage | Out-Null
$e3dScriptStage = Join-Path $stage 'scripts\e3d'
New-Item -ItemType Directory -Force $e3dScriptStage | Out-Null
foreach ($scriptName in 'run_ams_c_entrymacro.bat', 'launch_detached.ps1') {
    $scriptSource = Join-Path $RepoRoot "scripts\e3d\$scriptName"
    if (-not (Test-Path -LiteralPath $scriptSource -PathType Leaf)) {
        throw "缺 E3D 启动脚本：$scriptSource"
    }
    Copy-Item -LiteralPath $scriptSource -Destination (Join-Path $e3dScriptStage $scriptName) -Force
}
function Copy-RvmTool([string]$FileName, [string]$BuiltPath) {
    $dest = Join-Path $toolStage $FileName
    if (-not (Test-Path -LiteralPath $BuiltPath -PathType Leaf)) { return $false }
    Copy-Item -LiteralPath $BuiltPath -Destination $dest -Force
    return $true
}
if ($SkipBuild) {
    foreach ($fileName in 'gen_ams.exe', 'rvm_compare.exe') {
        $fromPackage = Join-Path $SourcePackage "tools\$fileName"
        if (Copy-RvmTool $fileName $fromPackage) {
            Write-Step "沿用源包工具：$fromPackage"
        } else {
            Write-Warn2 "源包没有 tools\$fileName，这次离线包的 RVM 比对页找不到它"
        }
    }
} else {
    $e3dModelManifest = Join-Path (Split-Path -Parent $RepoRoot) 'vendor\e3d-model\Cargo.toml'
    if (-not (Test-Path -LiteralPath $e3dModelManifest -PathType Leaf)) {
        throw "找不到 e3d-model：$e3dModelManifest"
    }
    Write-Step "构建 gen_ams / rvm_compare（$e3dModelManifest）"
    Push-Location (Split-Path -Parent $e3dModelManifest)
    try {
        if ($BackendTargetDir) { $env:CARGO_TARGET_DIR = $BackendTargetDir }
        cargo build --release --bin gen_ams --bin rvm_compare --manifest-path $e3dModelManifest
        if ($LASTEXITCODE) { throw "gen_ams / rvm_compare 构建失败（exit $LASTEXITCODE）" }
    } finally {
        Pop-Location
    }
    $toolTarget = if ($BackendTargetDir) { $BackendTargetDir } elseif ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path (Split-Path -Parent $e3dModelManifest) 'target' }
    foreach ($fileName in 'gen_ams.exe', 'rvm_compare.exe') {
        $built = Join-Path $toolTarget "release\$fileName"
        $fallback = Join-Path 'D:\Rust\target\release' $fileName
        if (-not (Copy-RvmTool $fileName $built) -and -not (Copy-RvmTool $fileName $fallback)) {
            throw "构建后找不到 $built"
        }
    }
    Write-Step "RVM 比对工具已放进 tools\"
}

# VC++ 2015-2022 运行时随包（GitHub #115）：目标机可能没装新版 Redist——Win2012R2 自带的
# MSVCP140 14.0.24215 会在模型生成阶段 0xC0000005（实测 fault offset 0x18c34）。exe 同目录
# 优先于 System32 加载，副本放包根（aios-database.exe）；tools\ 目录若已存在也各补一份
# （gen_ams / rvm_compare 同为 MSVC Rust 二进制）。只在 x64 打包机上拷：别的架构 System32
# 里是别的架构 DLL，放进去反而让 x64 exe 起不来。
$vcRuntimeDlls = @(
    'concrt140.dll', 'msvcp140.dll', 'msvcp140_1.dll', 'msvcp140_2.dll',
    'msvcp140_atomic_wait.dll', 'msvcp140_codecvt_ids.dll',
    'vcruntime140.dll', 'vcruntime140_1.dll', 'vcruntime140_threads.dll'
)
if ($env:PROCESSOR_ARCHITECTURE -eq 'AMD64') {
    $system32 = Join-Path $env:SystemRoot 'System32'
    $vcRuntimeDirs = @($stage)
    $vcToolsDir = Join-Path $stage 'tools'
    if (Test-Path -LiteralPath $vcToolsDir -PathType Container) { $vcRuntimeDirs += $vcToolsDir }
    $vcCopied = 0
    foreach ($dll in $vcRuntimeDlls) {
        $src = Join-Path $system32 $dll
        if (-not (Test-Path -LiteralPath $src -PathType Leaf)) {
            Write-Warn2 "System32 缺 $dll，这份不进包（目标机需自备对应 Redist）"
            continue
        }
        foreach ($dir in $vcRuntimeDirs) {
            $dst = Join-Path $dir $dll
            Copy-Item -LiteralPath $src -Destination $dst -Force
            if ((Get-Sha256Compat $src) -ne (Get-Sha256Compat $dst)) {
                throw "VC++ 运行时复制后校验失败：$dll -> $dir"
            }
        }
        $vcCopied++
    }
    Write-Step "VC++ 运行时已随包：$vcCopied 个 DLL × $($vcRuntimeDirs.Count) 处"
}
else {
    Write-Warn2 "打包机架构 $env:PROCESSOR_ARCHITECTURE 不是 x64，跳过 VC++ 运行时打包（目标机需自备 Redist）"
}

# ── 4. 生成包内脚本与文档 ────────────────────────────────────────────────────
Write-Step "生成 Start-AMS / Rollback / Start-Surreal / README / CHANGELOG"

function Write-LocalAmsScript([string]$stage) {
$startAms = @'
param(
    [string]$Workspace = $env:AMS_WORKSPACE,
    [ValidateSet('mem', 'surrealkv', 'rocksdb')][string]$StoreMode,
    [switch]$NoBrowser,
    # 打开 Windows 崩溃转储（WER LocalDumps，写 HKLM，要管理员）：Rust 与 C++ 的 abort 都走 __fastfail，进程内钩子
    # 接不住，只有它能留下现场（GitHub #78）。转储落在 logs\dumps，配合 releases\pdb\<build_id> 解符号。
    [switch]$EnableCrashDumps,
    [int]$TimeoutSeconds = 600
)
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
. (Join-Path $root 'scripts\LocalSurreal.ps1')
$exe = Join-Path $root 'aios-database.exe'
$logRoot = Join-Path $root 'logs'
New-Item -ItemType Directory -Force $logRoot | Out-Null
if ($EnableCrashDumps) {
    $dumpDir = Join-Path $logRoot 'dumps'
    $werKey = 'HKLM:\SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps\aios-database.exe'
    try {
        New-Item -ItemType Directory -Force $dumpDir | Out-Null
        New-Item -Path $werKey -Force | Out-Null
        New-ItemProperty -Path $werKey -Name DumpFolder -PropertyType ExpandString -Value $dumpDir -Force | Out-Null
        New-ItemProperty -Path $werKey -Name DumpCount -PropertyType DWord -Value 3 -Force | Out-Null
        New-ItemProperty -Path $werKey -Name DumpType -PropertyType DWord -Value 2 -Force | Out-Null
        Write-Output "CRASH_DUMPS=$dumpDir"
    }
    catch {
        Write-Warning "写 $werKey 要管理员权限，崩溃转储没开：以管理员身份重跑 Start-AMS.ps1 -EnableCrashDumps，或手动建这个键并设 DumpFolder / DumpCount=3 / DumpType=2"
    }
}
if (-not $Workspace) {
    $bundledWorkspace = Join-Path $root 'workspace'
    $Workspace = if (Test-Path -LiteralPath $bundledWorkspace) { $bundledWorkspace } else { $root }
}
if (-not (Test-Path -LiteralPath $exe)) { throw "Missing backend: $exe" }
if (-not (Test-Path -LiteralPath (Join-Path $root 'web/pkg/rs-plant_bg.wasm'))) { throw 'Web package missing' }
$rootConfig = Join-Path $root 'DbOption.toml'
$configPath = if (Test-Path -LiteralPath $rootConfig) { $rootConfig } else { Join-Path $Workspace 'DbOption.toml' }
if (-not (Test-Path -LiteralPath $configPath)) { throw "Missing workspace config: $Workspace" }
$configText = Get-Content -LiteralPath $configPath -Raw -Encoding UTF8
$fileMode = Get-LocalDbKey $configText 'store_mode'
$mode = if ($StoreMode) { $StoreMode } elseif ($env:AIOS_STORE_MODE) { $env:AIOS_STORE_MODE } else { $fileMode }
$env:AIOS_STORE_MODE = Resolve-LocalStoreMode $mode $root
$addr = [regex]::Match($configText, '(?m)^\s*http_api_addr\s*=\s*["'']?([^"''#\r\n]+)').Groups[1].Value.Trim()
if (-not $addr) {
    $addr = [regex]::Match($configText, '(?m)^\s*server_release_ip\s*=\s*["'']?([^"''#\r\n]+)').Groups[1].Value.Trim()
}
if (-not $addr) { $addr = '127.0.0.1:9099' }
$portMatch = [regex]::Match($addr, ':(\d+)$')
if (-not $portMatch.Success) { throw "Invalid http_api_addr/server_release_ip: $addr" }
$httpPort = [int]$portMatch.Groups[1].Value
$localAddr = if ($addr.StartsWith('0.0.0.0:')) { '127.0.0.1:' + $addr.Substring(8) } else { $addr }
$publicAddr = [regex]::Match($configText, '(?m)^\s*http_public_addr\s*=\s*["'']?([^"''#\r\n]+)').Groups[1].Value.Trim()
if (-not $publicAddr) { $publicAddr = $localAddr }
$configRoot = Split-Path -Parent $configPath
$firstRunPending = Test-Path -LiteralPath (Join-Path $configRoot '.first-run-pending')
$probeUrl = "http://$localAddr/"
# 配置向导的 API 只认回环来源；首跑必须打开本机地址。配置完成后才使用对外展示地址。
$browserUrl = if ($firstRunPending) { $probeUrl } else { "http://$publicAddr/" }
# 启动脚本自己等服务就绪后打开页面；关掉后端的包布局自动打开，避免同次启动弹两次。
$env:AIOS_OPEN_BROWSER = '0'
$existing = Get-CimInstance Win32_Process -Filter "Name='aios-database.exe'" | Where-Object { $_.ExecutablePath -eq $exe }
if ($existing) {
    $process = Get-Process -Id $existing.ProcessId
} else {
    # 用 BCL 查监听端口，兼容 Windows PowerShell 5.1 与 PowerShell 7；后者在部分机器上
    # 无法加载 Windows-only 的 NetTCPIP 模块，不能让解压即跑因此失效。
    $listener = [System.Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners() |
        Where-Object { $_.Port -eq $httpPort } |
        Select-Object -First 1
    if ($listener) { throw "Port $httpPort is already in use. Stop the prior release first." }
    # aios_core 连库时按进程工作目录读 resource\surreal\*.surql，目录缺失就 os error 3 退出；服务的工作目录是
    # $Workspace，所以外部工作区里放的必须是本包同版的那份（旧脚本也会被加载，整目录换掉）。
    # 工作区就是包根、或是带 .git 的源码检出时不动。
    $workspaceFull = (Resolve-Path -LiteralPath $Workspace).Path.TrimEnd('\')
    if ($workspaceFull -ine $root.TrimEnd('\') -and -not (Test-Path -LiteralPath (Join-Path $Workspace '.git'))) {
        $workspaceSurql = Join-Path $Workspace 'resource\surreal'
        if (Test-Path -LiteralPath $workspaceSurql) { Remove-Item -LiteralPath $workspaceSurql -Recurse -Force }
        New-Item -ItemType Directory -Force (Join-Path $Workspace 'resource') | Out-Null
        Copy-Item -LiteralPath (Join-Path $root 'resource\surreal') -Destination $workspaceSurql -Recurse
    }
    if ($env:AIOS_STORE_MODE -ne 'mem') {
        $dbHost = Get-LocalDbKey $configText 'v_ip'
        $dbPort = [int](Get-LocalDbKey $configText 'v_port')
        # 空地址和端口 0 由后端引导到设置模式。
        if ($dbHost -and $dbPort -gt 0) {
            $local = $dbHost -in @([Net.IPAddress]::Loopback.ToString(), 'localhost', '::1')
            if ($local -and $env:AIOS_STORE_MODE -eq 'surrealkv' -and -not (Test-LocalDbListener $dbPort)) {
                $store = Resolve-LocalSurrealStore $LocalSurrealDefault $workspaceFull
                $db = Start-LocalSurreal $root $configPath $store $dbHost $dbPort $logRoot
                @{ pid = $db.ProcessId; port = $dbPort; datastore = $store; executable = $db.ExecutablePath } |
                    ConvertTo-Json | Set-Content -LiteralPath (Join-Path $root 'surreal.json') -Encoding UTF8
                Write-Output "SURREAL started PID=$($db.ProcessId) port=$dbPort data=$store"
            } else {
                # 旧 rocksdb 仅允许显式连接已在运行的服务，绝不代它创建库。
                Assert-LocalSurrealReady $dbHost $dbPort
            }
        }
    }
    $env:DB_OPTION_FILE = $configPath
    # 几何池、Tokio 与全局 Rayon 池已在 Rust 内显式设 64 MiB 栈，此处仅给普通第三方线程留 16 MiB 兜底。
    if ([string]::IsNullOrEmpty($env:RUST_MIN_STACK)) { $env:RUST_MIN_STACK = '16777216' }
    $offlineRoot = Split-Path -Parent $root
    if (Test-Path -LiteralPath (Join-Path $offlineRoot 'Sync-OfflineConfig.ps1')) { $env:AIOS_OFFLINE_ROOT = $offlineRoot }
    $env:PLANT_UI_WEB_ROOT = Join-Path $root 'web'
    $env:PLANT_ASSET_ROOT = Join-Path $Workspace 'assets'
    $env:AIOS_E3D_SCHEMA_ROOT = Join-Path $root 'schema'
    # 房间归属与空间计算现已恒开：AIOS_ROOM_MEMBERSHIP / AIOS_SKIP_STARTUP_ROOM_BUILD /
    # AIOS_SPATIAL_COMPUTE 均已退役，部署包启动前清掉这些遗留环境变量，避免残留触发退役告警。
    Remove-Item Env:AIOS_ROOM_MEMBERSHIP -ErrorAction SilentlyContinue
    Remove-Item Env:AIOS_SKIP_STARTUP_ROOM_BUILD -ErrorAction SilentlyContinue
    Remove-Item Env:AIOS_SPATIAL_COMPUTE -ErrorAction SilentlyContinue
    Write-Output ("STORE_MODE=" + $env:AIOS_STORE_MODE)
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $stdoutLog = Join-Path $logRoot "$stamp.stdout.log"
    $stderrLog = Join-Path $logRoot "$stamp.stderr.log"
    # 不走 -RedirectStandard*：那条路子让服务连调用方的 stdout 句柄一起继承，调用方（脚本 / CI /
    # 代理）只要接了管道，那一头就永远等不到 EOF——服务是长命的。改由 cmd 把两路输出接到同样的
    # 日志文件上，这一侧只剩 ShellExecuteEx，一个句柄都不带过去。双击 .cmd 那条路本来就不受影响。
    $redirected = '/c ""{0}" serve 1>"{1}" 2>"{2}""' -f $exe, $stdoutLog, $stderrLog
    $shell = Start-Process -FilePath $env:ComSpec -ArgumentList $redirected -WorkingDirectory $Workspace -WindowStyle Hidden -PassThru
    # cmd 只是那层重定向，真正要盯的是服务自己：按可执行路径认回来（同上面认既有实例那一招）。
    $spawnDeadline = (Get-Date).AddSeconds(30)
    do {
        Start-Sleep -Milliseconds 200
        $spawned = Get-CimInstance Win32_Process -Filter "Name='aios-database.exe'" |
            Where-Object { $_.ExecutablePath -eq $exe } | Select-Object -First 1
    } while (-not $spawned -and -not $shell.HasExited -and (Get-Date) -lt $spawnDeadline)
    if (-not $spawned) { throw "Backend did not start; see $logRoot" }
    $process = Get-Process -Id $spawned.ProcessId
    @{ pid=$process.Id; start_time=$process.StartTime.ToString('o'); executable=$exe } | ConvertTo-Json | Set-Content (Join-Path $root 'process.json')
}
$deadline = (Get-Date).AddSeconds($TimeoutSeconds)
do {
    $process.Refresh()
    if ($process.HasExited) { throw "Backend exited: $($process.ExitCode); see $logRoot" }
    try {
        $health = Invoke-WebRequest -Uri ($probeUrl + 'api/v1/health') -UseBasicParsing -TimeoutSec 3
        $page = Invoke-WebRequest -Uri $probeUrl -UseBasicParsing -TimeoutSec 3
        # 首跑（哨兵在场）首页 302 到 /setup.html（含 ams-setup-wizard）；配置完成后是 plant-ui。
        $state = $health.Content | ConvertFrom-Json
        $ready = $state.mode -eq 'setup' -or (Test-LocalStoreHealth $state $env:AIOS_STORE_MODE)
        if ($ready -and $health.StatusCode -eq 200 -and ($page.Content.Contains('rs-plant.js') -or $page.Content.Contains('ams-setup-wizard'))) {
            Write-Output "READY PID=$($process.Id) URL=$browserUrl (probe $probeUrl)"
            if (-not $NoBrowser) { Start-Process $browserUrl }
            exit 0
        }
    } catch {}
    Start-Sleep -Seconds 2
} while ((Get-Date) -lt $deadline)
throw "Startup still pending; process left running. Inspect $logRoot"
'@
[System.IO.File]::WriteAllText((Join-Path $stage 'Start-AMS.ps1'), $startAms, (New-Object System.Text.UTF8Encoding -ArgumentList $true))

$startCmd = "@echo off`r`npowershell.exe -NoProfile -ExecutionPolicy Bypass -File `"%~dp0Start-AMS.ps1`"`r`nif errorlevel 1 pause`r`n"
Set-Content -LiteralPath (Join-Path $stage 'Start-AMS.cmd') -Value $startCmd -Encoding ascii

}
Write-LocalAmsScript $stage

$rollback = @'
param([string]$Workspace = 'D:\work\plant-code\old\test-worklspace\bin')
$ErrorActionPreference = 'Stop'
$newExe = Join-Path $PSScriptRoot 'aios-database.exe'
$oldExe = Join-Path $Workspace 'aios-database.exe'
if (-not (Test-Path -LiteralPath $oldExe)) { throw 'Prior installation missing' }
$running = Get-CimInstance Win32_Process -Filter "Name='aios-database.exe'"
foreach ($item in $running | Where-Object { $_.ExecutablePath -eq $newExe }) {
    Stop-Process -Id $item.ProcessId
}
if (-not ($running | Where-Object { $_.ExecutablePath -eq $oldExe })) {
    Remove-Item Env:DB_OPTION_FILE -ErrorAction SilentlyContinue
    Remove-Item Env:PLANT_UI_WEB_ROOT -ErrorAction SilentlyContinue
    Remove-Item Env:PLANT_ASSET_ROOT -ErrorAction SilentlyContinue
    Start-Process -FilePath $oldExe -ArgumentList 'serve' -WorkingDirectory $Workspace -WindowStyle Hidden
}
Write-Output 'Prior installation restored; files and database were not replaced.'
'@
[System.IO.File]::WriteAllText((Join-Path $stage 'Rollback.ps1'), $rollback, (New-Object System.Text.UTF8Encoding -ArgumentList $true))

# README
# 只剩 runtime 这一档（workspace 档随 -IncludeWorkspace / -ExcludeMeshes 于 2026-09-15 退役）。
# 下面这几段以前是按档分叉的，而那两个开关删掉后变量再没被赋过值，分叉恒走 runtime 那一侧；
# 留着只会让人以为还有第二档可走，索性摊平。
$meshRuntimeNote = '- **本包不含 workspace 与 meshes。** 三维网格从外部 workspace 读取，或由目标环境连接 E3D 项目后生成。'
$startupInstruction = '本包默认使用 `surrealkv`。`Start-AMS.ps1` 在本地端口空闲时启动包内数据库，数据保存在工作区的 `.surreal\aios-surreal4`。远端或已运行的数据库必须通过 4.0.2 版本和就绪检查。介质优先级为 `-StoreMode`、`AIOS_STORE_MODE`、`DbOption.toml` 中的 `store_mode`、默认值。'
$rootSurrealLayoutLine = '- `bin\surreal.exe` 为官方 SurrealDB 4.0.2。使用 `Start-Surreal.ps1 -Workspace <工作区>` 可前台启动，也可指定 `-Port` 和 `-Datastore surrealkv://<新目录>`。'
$workspaceLayoutLines = '- 默认不含 ``workspace\``；索引、快照与 assets 由外部 workspace 提供'
$configLayoutLine = '- ``DbOption.toml`` —— 默认运行包唯一一份、不含本机路径的出厂配置'
$firstRunNote = '根目录附带一份不含本机路径的出厂 ``DbOption.toml`` 与首跑哨兵；第一次启动会进入配置向导。'
$storeRuntimeNote = '- 通过 `-Workspace` 或 `AMS_WORKSPACE` 指定工作区，缺省使用包根。请为 4.0.2 设置单独的数据目录，保留旧库、旧配置和原有二进制以便回退。'
$memoryNote = if ($backendFeatures -match 'kv_mem') {
    '本包支持 `-StoreMode mem`，重启即清空，无法使用直连数据库的房间功能。'
} else {
    '本包未启用 `kv_mem`，请选择持久存储。需内存库时，使用 `-SmokeStoreMode mem` 重建。'
}
$readme = @"
# AMS 本地发布包（-$packageTier）：gen-model $BackendVersion + plant-ui $WebVersion（Web）

后端构建 ID：``$($backendBuildInfo.build_id)``。排障与生成二进制 patch 时以此 ID + SHA-256 双重定位。

$startupInstruction
重复运行会复用本包已启动的进程；9099 被别的版本占用会明确报错，不打开错版本网页。
``http_api_addr`` 优先决定监听（推荐 ``0.0.0.0:9099``）；旧配置缺少它时兼容
``server_release_ip``，两者都空时默认 ``127.0.0.1:9099``。``http_public_addr`` 只决定
日志、自动打开和分享链接。首跑向导始终通过回环地址打开，配置 API 不对局域网放行。

## 首跑：配置向导
$firstRunNote
进入配置向导后（浏览器首页跳到 ``/setup.html``）：
①选 E3D 项目目录与项目 → ②选 SurrealKV 持久存储 → ③定监听端口
→ ④选「只导数据 / 一步到位」并保存重启 → ⑤勾库初始化。向导页只许在**本机**打开
（局域网访问应用没问题，但改配置的接口只收 127.0.0.1 的请求）。
不想用向导：直接改 ``DbOption.toml`` 后重启，并删掉 ``.first-run-pending``。
出厂配置显式使用 ``e3d_version="e3d31"``；若项目来自 E3D 2.10，请在初始化前改成
``e3d_version="e3d210"``。服务不会按目录名或数据库会话字段猜版本。

## 包内布局（一体化，解压即跑）
- ``aios-database.exe`` —— 后端服务（gen-model $BackendVersion）
- ``msvcp140*.dll`` / ``vcruntime140*.dll`` / ``concrt140.dll`` —— VC++ 2015-2022 运行时；目标机没装 Redist（如 Win2012R2 自带旧版会 0xC0000005）也能跑，``tools\`` 下另有一份给 gen_ams / rvm_compare
- ``web\`` —— plant-ui $WebVersion 的 Web 静态资源（wasm + 字体 + 贴图）
- ``resource\surreal\`` —— 与后端同版的数据库函数脚本；直接启动时不可缺（``Start-AMS.ps1 -Workspace`` 指向外部目录时，起服务前会把它整目录放进那个工作区）
- ``schema\e3d210|e3d31\`` —— ``e3d_version`` 选用的 attlib / *vir.dat；未配置时默认 e3d210
$rootSurrealLayoutLine
$configLayoutLine
$workspaceLayoutLines
- ``CHANGELOG.md`` —— 本版更新说明（后端 + 前端两节）
- ``release.json`` —— 程序文件 sha256 清单 + 资源摘要 + 冒烟结果

## 运行依赖（不在包内 —— 见 ADR-068）
$storeRuntimeNote
  $meshRuntimeNote
- 本地首次建库会从运行配置或 ``SURREAL_USER`` 和 ``SURREAL_PASS`` 读取凭据。均未提供时在目标机生成随机凭据并写入包根的 ``DbOption.toml``。妥善保护此文件。连接已有库时先在运行配置中填写原有凭据。
- 已有 ``manifest`` 时不再注入初始化账号。停止本地库前核对 ``surreal.json`` 中记录的进程号和程序路径。
- $memoryNote

## 回退
``Rollback.ps1`` 停本包服务并拉起 ``-Workspace`` 里原有的 ``aios-database.exe``（默认 ``test-worklspace\bin``）。
原安装文件与配置保留；不回退数据库数据。

启动日志在本包 ``logs\``。
"@
Set-Content -LiteralPath (Join-Path $stage 'README.md') -Value $readme -Encoding UTF8

# CHANGELOG（Q4=A：后端手工提炼稿 + 前端 CHANGELOG 当版段）
$backendNotes = Join-Path $RepoRoot "docs\release-notes\$BackendVersion.md"
if (Test-Path -LiteralPath $backendNotes) { $backendSection = (Get-Content -LiteralPath $backendNotes -Raw).TrimEnd() }
else { Write-Warn2 "缺后端提炼稿 $backendNotes —— CHANGELOG 后端节留占位"; $backendSection = "_（缺 docs\release-notes\$BackendVersion.md，本节未提炼）_" }

$plantChangelog = Join-Path $PlantUiRoot 'CHANGELOG.md'
$plantSection = "_（缺 plant-ui CHANGELOG 的 $WebVersion / 未发布 段，本节未提炼）_"
if (Test-Path -LiteralPath $plantChangelog) {
    $txt = Get-Content -LiteralPath $plantChangelog -Raw
    $pat = '(?ms)^##\s+(?:' + [regex]::Escape($WebVersion) + '|未发布)\b.*?(?=^##\s|\z)'
    $mm = [regex]::Match($txt, $pat)
    if ($mm.Success) {
        $body = $mm.Value
        # 把首个 "## 未发布 / ## <ver>" 标题行去掉（外层已经给了本节标题）
        $body = [regex]::Replace($body, '(?m)\A##\s+.*?(\r?\n)', '')
        $plantSection = $body.Trim()
    }
    else { Write-Warn2 "plant-ui CHANGELOG 没匹配到 $WebVersion / 未发布 段" }
}
else { Write-Warn2 "缺 plant-ui CHANGELOG：$plantChangelog" }

$changelog = @"
# AMS 本地发布包 更新说明

> 面向使用者 / 运维：每条说的是界面或运行上会不一样的地方。实现层细节见各仓 ``docs/``。
> 版本口径：后端 gen-model **$BackendVersion** / 前端 plant-ui **$WebVersion**。

## 后端 gen-model $BackendVersion

$backendSection

## 前端 plant-ui $WebVersion（Web）

$plantSection
"@
Set-Content -LiteralPath (Join-Path $stage 'CHANGELOG.md') -Value $changelog -Encoding UTF8

# ── 5. 冒烟门（Q9） ──────────────────────────────────────────────────────────
$url = "http://127.0.0.1:$SmokeHttpPort/"
$smoke = [ordered]@{ status = 'unknown'; reason = ''; url = $url; store_mode = $SmokeStoreMode }

function Set-SmokeHttpPort([string]$ConfigText, [int]$Port) {
    if ($ConfigText -match '(?m)^\s*http_api_addr\s*=') {
        return [regex]::Replace(
            $ConfigText,
            '(?m)^\s*http_api_addr\s*=.*$',
            "http_api_addr = `"127.0.0.1:$Port`""
        )
    }
    return $ConfigText + "`r`nhttp_api_addr = `"127.0.0.1:$Port`"`r`n"
}

# B、C 两腿只使用临时账号和独立端口。顶层键缺失时也必须覆盖，防止误连现场库。
function New-SmokeDbConfig([string]$Text, [int]$Port) {
    return Set-LocalDbKeys $Text @{
        v_ip = [Net.IPAddress]::Loopback.ToString()
        v_port = $Port
        v_user = 'u' + [Guid]::NewGuid().ToString('N')
        v_password = [Guid]::NewGuid().ToString('N')
    }
}

function Stop-SmokeSurreal($Db, [string]$Root) {
    if (-not $Db) { return }
    $exe = Join-Path $Root 'bin\surreal.exe'
    $process = Get-CimInstance Win32_Process -Filter "ProcessId=$($Db.ProcessId)" -ErrorAction SilentlyContinue
    if ($process -and $process.ExecutablePath -eq $exe -and $process.CreationDate -eq $Db.CreationDate) {
        Stop-Process -Id $process.ProcessId -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 500
    }
}

# B 腿考 SurrealKV 时给服务连的那台库绑的端口（避开真 8009 / 8010 与 C 腿的 18010）。
$smokeStorePort = 18011

function Invoke-Smoke {
    $exe = Join-Path $stage 'aios-database.exe'
    $listener = Get-NetTCPConnection -LocalPort $SmokeHttpPort -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($listener) {
        return [ordered]@{ status = 'skipped'; reason = "$SmokeHttpPort 被 PID $($listener.OwningProcess) 占用"; url = $smoke.url; store_mode = $SmokeStoreMode }
    }
    # 这一腿考的是「本机真配置 + 包内程序」；没有打包机现场那份配置就没得考，
    # 按「跳过」记账（脚本开头那句警告说的就是这一下），不要在读文件时炸掉整个出包。
    $machineConfig = Join-Path $Workspace 'DbOption.toml'
    if (-not (Test-Path -LiteralPath $machineConfig -PathType Leaf)) {
        return [ordered]@{ status = 'skipped'; reason = "打包机现场配置不在：$machineConfig"; url = $smoke.url; store_mode = $SmokeStoreMode }
    }
    # 冒烟工作区：只复制根配置与存储启动资源（workspace 不进包）。assets 用环境变量指回源。
    # exe 以临时目录为 cwd，跑出的日志/锁落在临时目录、不污染待打包的暂存目录。
    $smokeWs = Join-Path $env:TEMP ('ams-smoke-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force $smokeWs | Out-Null
    Copy-Item -LiteralPath (Join-Path $stage 'resource') -Destination (Join-Path $smokeWs 'resource') -Recurse
    Copy-Item -LiteralPath (Join-Path $stage 'bin') -Destination (Join-Path $smokeWs 'bin') -Recurse
    Copy-Item -LiteralPath (Join-Path $stage 'scripts') -Destination (Join-Path $smokeWs 'scripts') -Recurse
    Copy-Item -LiteralPath (Join-Path $stage 'Start-Surreal.ps1') -Destination $smokeWs
    # 全启动腿考的是「真配置 + 包内程序」：包里现在装的是出厂模板（设置模式形态），
    # 这一腿换回本机 workspace 的配置、摘掉首跑哨兵；出厂形态由 Invoke-SetupSmoke 那一腿考。
    $smokeConfigPath = Join-Path $smokeWs 'DbOption.toml'
    $smokeConfig = Get-Content -LiteralPath $machineConfig -Raw -Encoding UTF8
    # 介质不写进冒烟配置：由下面 $env:AIOS_STORE_MODE 显式递给服务（ADR-083 修订后 store_mode 是
    # 生效层——本机配置里那一行是向导持久化的档，留着它的话冒烟腿照样被 env 压过去，只是多一句
    # 「两边不是同一档」点名；顺手拿掉让冒烟介质只有一个来源，免得误读）。
    $smokeConfig = [regex]::Replace($smokeConfig, '(?m)^\s*store_mode\s*=.*\r?\n?', '')
    $smokeSurrealProc = $null
    $proc = $null
    try {
        $smokeConfig = New-SmokeDbConfig $smokeConfig $smokeStorePort
        $smokeConfig = Set-SmokeHttpPort $smokeConfig $SmokeHttpPort
        [System.IO.File]::WriteAllText($smokeConfigPath, $smokeConfig, [System.Text.UTF8Encoding]::new($false))
        Remove-Item -LiteralPath (Join-Path $smokeWs '.first-run-pending') -Force -ErrorAction SilentlyContinue
        $logDir = Join-Path $stage 'smoke-logs'
        New-Item -ItemType Directory -Force $logDir | Out-Null
        $env:DB_OPTION_FILE = Join-Path $smokeWs 'DbOption.toml'
        $env:PLANT_UI_WEB_ROOT = Join-Path $stage 'web'
        $env:PLANT_ASSET_ROOT = Join-Path $Workspace 'assets'
        $env:AIOS_E3D_SCHEMA_ROOT = $stageSchema
        $env:AIOS_STORE_MODE = $SmokeStoreMode
        $env:AIOS_STARTUP_AUTORUN = '0'
        $env:RUST_MIN_STACK = '134217728'
        if ($SmokeStoreMode -eq 'surrealkv') {
            $smokeSurrealProc = Start-LocalSurreal $smokeWs $smokeConfigPath $LocalSurrealDefault ([Net.IPAddress]::Loopback.ToString()) $smokeStorePort $logDir
        }
        $proc = Start-Process -FilePath $exe -ArgumentList 'serve' -WorkingDirectory $smokeWs -WindowStyle Hidden -PassThru `
            -RedirectStandardOutput (Join-Path $logDir 'smoke.stdout.log') -RedirectStandardError (Join-Path $logDir 'smoke.stderr.log')
        $result = [ordered]@{ status = 'failed'; reason = 'readiness timeout'; url = $smoke.url; store_mode = $SmokeStoreMode }
        $deadline = (Get-Date).AddSeconds($SmokeTimeoutSeconds)
        do {
            $proc.Refresh()
            if ($proc.HasExited) { $result.status = 'failed'; $result.reason = "backend exited $($proc.ExitCode)"; break }
            try {
                $h = Invoke-WebRequest -Uri ($smoke.url + 'api/v1/health') -UseBasicParsing -TimeoutSec 3
                $p = Invoke-WebRequest -Uri $smoke.url -UseBasicParsing -TimeoutSec 3
                $health = $h.Content | ConvertFrom-Json
                # 服务在任何档位都不许拉起 surreal 子进程——两档之后这是硬约束，不再按档放宽。
                $childStore = Get-CimInstance Win32_Process -Filter "ParentProcessId=$($proc.Id)" -ErrorAction SilentlyContinue |
                    Where-Object { $_.Name -eq 'surreal.exe' } | Select-Object -First 1
                if ($h.StatusCode -eq 200 -and $p.Content.Contains('rs-plant.js') -and
                    (Test-LocalStoreHealth $health $SmokeStoreMode) -and -not $childStore) {
                    $result.status = 'passed'
                    $result.reason = "health 200 + 首页含 rs-plant.js + medium=$SmokeStoreMode + durable=$($health.sul_db.durable) + 服务没拉 surreal 子进程"
                    break
                }
            }
            catch {}
            Start-Sleep -Seconds 2
        } while ((Get-Date) -lt $deadline)
    }
    catch {
        return [ordered]@{ status = 'failed'; reason = "冒烟启动失败：$($_.Exception.Message)"; url = $smoke.url; store_mode = $SmokeStoreMode }
    }
    finally {
        if ($proc -and -not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue; Start-Sleep -Seconds 1 }
        if ($smokeSurrealProc) { Stop-SmokeSurreal $smokeSurrealProc $smokeWs }
        Remove-Item -LiteralPath $smokeWs -Recurse -Force -ErrorAction SilentlyContinue
    }
    return $result
}

# 冒烟第二腿（计划 2026-09-09 向导 §7）：出厂配置起服务，考「设置模式」面——
# /api/v1/health 报 mode=setup、/api/v1/setup/state 200。这一腿不连库、不扫描，几秒就完。
function Invoke-SetupSmoke {
    $exe = Join-Path $stage 'aios-database.exe'
    $listener = Get-NetTCPConnection -LocalPort $SmokeHttpPort -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($listener) {
        return [ordered]@{ status = 'skipped'; reason = "$SmokeHttpPort 被 PID $($listener.OwningProcess) 占用" }
    }
    $setupWs = Join-Path $env:TEMP ("ams-setup-smoke-" + (Get-Date -Format 'yyyyMMddHHmmss'))
    New-Item -ItemType Directory -Force $setupWs | Out-Null
    $setupConfig = Join-Path $stage 'DbOption.toml'
    $setupConfigText = Set-SmokeHttpPort (Get-Content -LiteralPath $setupConfig -Raw) $SmokeHttpPort
    [System.IO.File]::WriteAllText(
        (Join-Path $setupWs 'DbOption.toml'),
        $setupConfigText,
        [System.Text.UTF8Encoding]::new($false)
    )
    Set-Content -LiteralPath (Join-Path $setupWs '.first-run-pending') -Value 'setup-smoke' -Encoding ascii
    $logDir = Join-Path $stage 'smoke-logs'
    New-Item -ItemType Directory -Force $logDir | Out-Null
    $env:DB_OPTION_FILE = Join-Path $setupWs 'DbOption.toml'
    $env:PLANT_UI_WEB_ROOT = Join-Path $stage 'web'
    $env:AIOS_E3D_SCHEMA_ROOT = $stageSchema
    # 出厂 project_path 为空时直接进入设置模式，C 腿负责实际起库。
    Remove-Item Env:AIOS_STORE_MODE -ErrorAction SilentlyContinue
    Remove-Item Env:AIOS_STARTUP_AUTORUN -ErrorAction SilentlyContinue
    $proc = Start-Process -FilePath $exe -ArgumentList 'serve' -WorkingDirectory $setupWs -WindowStyle Hidden -PassThru `
        -RedirectStandardOutput (Join-Path $logDir 'setup-smoke.stdout.log') -RedirectStandardError (Join-Path $logDir 'setup-smoke.stderr.log')
    $result = [ordered]@{ status = 'failed'; reason = 'readiness timeout' }
    $deadline = (Get-Date).AddSeconds(30)
    try {
        do {
            $proc.Refresh()
            if ($proc.HasExited) { $result.reason = "backend exited $($proc.ExitCode)"; break }
            try {
                $h = Invoke-WebRequest -Uri "http://127.0.0.1:$SmokeHttpPort/api/v1/health" -UseBasicParsing -TimeoutSec 3
                $s = Invoke-WebRequest -Uri "http://127.0.0.1:$SmokeHttpPort/api/v1/setup/state" -UseBasicParsing -TimeoutSec 3
                if ($h.StatusCode -eq 200 -and $h.Content.Contains('"mode":"setup"') -and $s.StatusCode -eq 200 -and $s.Content.Contains('"mode":"setup"')) {
                    $result.status = 'passed'; $result.reason = 'health + /api/v1/setup/state 均报 mode=setup'; break
                }
                if ($h.StatusCode -eq 200 -and -not $h.Content.Contains('"mode":"setup"')) {
                    $result.reason = '起来了但不在设置模式（出厂配置该判「配置无效」）'; break
                }
            }
            catch {}
            Start-Sleep -Seconds 1
        } while ((Get-Date) -lt $deadline)
    }
    finally {
        if ($proc -and -not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 500 }
        Remove-Item -LiteralPath $setupWs -Recurse -Force -ErrorAction SilentlyContinue
    }
    return $result
}

# C 腿通过包内 Start-AMS 和空工作区验证默认持久库、后端状态和浏览器连接配置。
$kvSmokeStorePort = 18010
function Invoke-SurrealKvSmoke {
    foreach ($port in $SmokeHttpPort, $kvSmokeStorePort) {
        $listener = Get-NetTCPConnection -LocalPort $port -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($listener) { return [ordered]@{ status = 'skipped'; reason = "$port 被 PID $($listener.OwningProcess) 占用" } }
    }
    $machineConfig = Join-Path $Workspace 'DbOption.toml'
    if (-not (Test-Path -LiteralPath $machineConfig -PathType Leaf)) {
        return [ordered]@{ status = 'skipped'; reason = "打包机现场配置不在：$machineConfig" }
    }
    # 整份包拷到临时目录当「解压出来的包」，再给一个空的外部目录当工作区：Start-AMS 写的 logs\ /
    # process.json / surreal.json 落在那份拷贝里，不进暂存包。本机真配置把端口指到 18010、摘掉首跑哨兵
    # 与 store_mode——介质要由 Start-AMS 的出厂回填决定（ADR-083 分层里的最后一层）。
    $stamp = [Guid]::NewGuid().ToString('N')
    $kvPkg = Join-Path $env:TEMP "ams-surrealkv-smoke-pkg-$stamp"
    $kvWs = Join-Path $env:TEMP "ams-surrealkv-smoke-ws-$stamp"
    Copy-Item -LiteralPath $stage -Destination $kvPkg -Recurse
    Remove-Item -LiteralPath (Join-Path $kvPkg 'smoke-logs') -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath (Join-Path $kvPkg '.first-run-pending') -Force -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force $kvWs | Out-Null
    $kvData = (Resolve-Surreal4Datastore $LocalSurrealDefault $kvWs).Substring('surrealkv://'.Length)
    $cfg = Get-Content -LiteralPath $machineConfig -Raw -Encoding UTF8
    $cfg = [regex]::Replace($cfg, '(?m)^\s*store_mode\s*=.*\r?\n?', '')
    $cfg = New-SmokeDbConfig $cfg $kvSmokeStorePort
    $cfg = Set-SmokeHttpPort $cfg $SmokeHttpPort
    [IO.File]::WriteAllText((Join-Path $kvPkg 'DbOption.toml'), $cfg, [Text.UTF8Encoding]::new($false))
    $logDir = Join-Path $stage 'smoke-logs'
    New-Item -ItemType Directory -Force $logDir | Out-Null
    Remove-Item Env:AIOS_STARTUP_AUTORUN -ErrorAction SilentlyContinue
    $exe = Join-Path $kvPkg 'aios-database.exe'
    $result = [ordered]@{ status = 'failed'; reason = 'readiness timeout' }
    try {
        # 用 Start-AMS.cmd 同款的 powershell.exe 另起进程跑：Start-AMS 往自己的环境变量里写 DB_OPTION_FILE /
        # AIOS_STORE_MODE 等，不许漏进打包脚本。反过来也一样：B 腿在本会话里 pin 过 AIOS_STORE_MODE，
        # 子进程会继承它、压掉出厂回填，先摘掉。
        Remove-Item Env:AIOS_STORE_MODE -ErrorAction SilentlyContinue
        $startOutput = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $kvPkg 'Start-AMS.ps1') `
            -Workspace $kvWs -NoBrowser -TimeoutSeconds $SmokeTimeoutSeconds 2>&1
        $startExit = $LASTEXITCODE
        $startText = $startOutput | Out-String
        $startText | Set-Content -LiteralPath (Join-Path $logDir 'surrealkv-smoke.start-ams.log') -Encoding utf8
        if ($startExit -ne 0) {
            $result.reason = "Start-AMS -Workspace <外部目录>（不给 -StoreMode）没起来（exit $startExit）"
            return $result
        }
        if ($startText -notmatch 'STORE_MODE=surrealkv') {
            $result.reason = 'Start-AMS 没按出厂默认回填 surrealkv（看 surrealkv-smoke.start-ams.log 的 STORE_MODE= 那行）'
            return $result
        }
        if ($startText -notmatch 'SURREAL started') {
            $result.reason = "$kvSmokeStorePort 上没库，Start-AMS 却没起包内 surreal（看 surrealkv-smoke.start-ams.log）"
            return $result
        }
        $deadline = (Get-Date).AddSeconds($SmokeTimeoutSeconds)
        do {
            try {
                $h = Invoke-WebRequest -Uri "http://127.0.0.1:$SmokeHttpPort/api/v1/health" -UseBasicParsing -TimeoutSec 3
                if ($h.StatusCode -eq 200 -and (Test-LocalStoreHealth ($h.Content | ConvertFrom-Json) 'surrealkv')) {
                    $service = Get-CimInstance Win32_Process -Filter "Name='aios-database.exe'" |
                        Where-Object { $_.ExecutablePath -eq $exe } | Select-Object -First 1
                    if (-not $service) { $result.reason = '未找到临时包自己的后端进程'; break }
                    $childStore = if ($service) {
                        Get-CimInstance Win32_Process -Filter "ParentProcessId=$($service.ProcessId)" -ErrorAction SilentlyContinue |
                            Where-Object { $_.Name -eq 'surreal.exe' } | Select-Object -First 1
                    }
                    if ($childStore) { $result.reason = '服务自己拉起了 surreal 子进程——两档之后不许'; break }
                    $null = Resolve-Surreal4Datastore $LocalSurrealDefault $kvWs
                    $kvFiles = @(Get-ChildItem -LiteralPath (Join-Path $kvData 'manifest') -Recurse -File -ErrorAction Stop).Count
                    if ($kvFiles -eq 0) { $result.reason = 'SurrealKV 没有生成 manifest 文件'; break }
                    # plant-ui 的房间归属 / 房间详情直连 /config.json 的 db 段，它必须指向这台库。
                    $browserDb = (Invoke-RestMethod -Uri "http://127.0.0.1:$SmokeHttpPort/config.json" -TimeoutSec 3).db
                    if ("$($browserDb.port)" -ne "$kvSmokeStorePort" -or $browserDb.host -ne [Net.IPAddress]::Loopback.ToString()) {
                        $result.reason = "/config.json 的 db 指向 $($browserDb.host):$($browserDb.port)，不是这台库 127.0.0.1:$kvSmokeStorePort"
                        break
                    }
                    $result.status = 'passed'
                    $result.reason = "Start-AMS 不给 -StoreMode、以空外部目录起服务：回填 surrealkv + 自己用包内 surreal 在 $kvSmokeStorePort 起库并连上（medium=surrealkv + durable=true）+ 数据目录落了 $kvFiles 个文件 + /config.json 的 db 指向这台库"
                    break
                }
            }
            catch {}
            Start-Sleep -Seconds 1
        } while ((Get-Date) -lt $deadline)
    }
    finally {
        Get-CimInstance Win32_Process -Filter "Name='aios-database.exe'" | Where-Object { $_.ExecutablePath -eq $exe } |
            ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
        Start-Sleep -Milliseconds 500
        # 仅清理临时包启动的库。绝不按端口结束其他进程。
        $dbExe = Join-Path $kvPkg 'bin\surreal.exe'
        Get-CimInstance Win32_Process -Filter "Name='surreal.exe'" | Where-Object { $_.ExecutablePath -eq $dbExe } |
            ForEach-Object { Stop-SmokeSurreal $_ $kvPkg }
        Get-ChildItem -LiteralPath (Join-Path $kvPkg 'logs') -File -ErrorAction SilentlyContinue | ForEach-Object {
            $kind = if ($_.Name -like '*.stderr.log') { 'stderr' } else { 'stdout' }
            $who = if ($_.Name -like '*.surreal.*') { 'surrealkv-smoke.surreal' } else { 'surrealkv-smoke' }
            Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $logDir "$who.$kind.log") -Force
        }
        Remove-Item -LiteralPath $kvPkg, $kvWs -Recurse -Force -ErrorAction SilentlyContinue
    }
    return $result
}

$setupSmoke = [ordered]@{ status = 'unknown'; reason = '' }
$kvSmoke = [ordered]@{ status = 'unknown'; reason = '' }
$smokeSkipReason = '-SkipSmoke'
if ($SkipSmoke) {
    $smoke = [ordered]@{ status = 'skipped'; reason = $smokeSkipReason; url = $smoke.url; store_mode = $SmokeStoreMode }
    $setupSmoke = [ordered]@{ status = 'skipped'; reason = $smokeSkipReason }
    $kvSmoke = [ordered]@{ status = 'skipped'; reason = $smokeSkipReason }
    Write-Warn2 "冒烟门已跳过（$smokeSkipReason）——产物标『未冒烟』"
}
else {
    Write-Step "冒烟门 A：出厂配置起服务 → 设置模式 + 向导页（超时 30s）"
    $setupSmoke = Invoke-SetupSmoke
    switch ($setupSmoke.status) {
        'passed' { Write-Host "  [OK] 设置模式腿通过：$($setupSmoke.reason)" -ForegroundColor Green }
        'skipped' { Write-Warn2 "设置模式腿跳过：$($setupSmoke.reason)" }
        default { Write-Warn2 "设置模式腿未过：$($setupSmoke.reason)（看 $stage\smoke-logs\setup-smoke.*.log）" }
    }
    Write-Step "冒烟门 B：本机配置全启动（AIOS_STORE_MODE=$SmokeStoreMode，超时 ${SmokeTimeoutSeconds}s）"
    $smoke = Invoke-Smoke
    switch ($smoke.status) {
        'passed' { Write-Host "  [OK] 冒烟通过：$($smoke.reason)" -ForegroundColor Green }
        'skipped' { Write-Warn2 "冒烟跳过：$($smoke.reason) —— 产物标『未冒烟』" }
        default {
            Write-Warn2 "冒烟未过：$($smoke.reason)（看 $stage\smoke-logs）"
        }
    }
    # 这一腿以前挂在「包里带不带 workspace」上，而那个档 2026-09-15 就退役了——于是它从那天起
    # 一次都没真跑过，release.json 里永远是 skipped，谁也没发现。它其实不需要包里带 workspace：
    # 库由包内 surreal.exe 现起，配置取打包机现场那份，两样都在包外。
    Write-Step "冒烟门 C：Start-AMS 出厂默认（不给 -StoreMode）以空外部工作区起包内库并连它（SurrealKV@$kvSmokeStorePort，超时 ${SmokeTimeoutSeconds}s）"
    $kvSmoke = Invoke-SurrealKvSmoke
    switch ($kvSmoke.status) {
        'passed' { Write-Host "  [OK] 持久库腿通过：$($kvSmoke.reason)" -ForegroundColor Green }
        'skipped' { Write-Warn2 "持久库腿跳过：$($kvSmoke.reason)" }
        default { Write-Warn2 "持久库腿未过：$($kvSmoke.reason)（看 $stage\smoke-logs\surrealkv-smoke.*.log）" }
    }
    $legFailed = ($smoke.status -eq 'failed') -or ($setupSmoke.status -eq 'failed') -or
        ($kvSmoke.status -eq 'failed')
    if ($StrictSmoke -and $legFailed) {
        throw "冒烟未过且 -StrictSmoke，中止、不出包。（A=$($setupSmoke.status) / B=$($smoke.status) / C=$($kvSmoke.status)）"
    }
    if ($legFailed) {
        Write-Warn2 "非严格模式：仍出包，但标『未冒烟』。"
    }
}
$smoke.setup_leg = $setupSmoke
$smoke.surrealkv_leg = $kvSmoke
# 兼容读取历史清单的工具。
$smoke.rocks_leg = $kvSmoke
$smoked = (($smoke.status -eq 'passed') -and ($setupSmoke.status -eq 'passed') -and
    ($kvSmoke.status -eq 'passed'))

# ── 6. 组 zip + sha256 清单（assets 从源直灌，省磁盘） ───────────────────────
if ($IncludePc) {
    $pcStage = Join-Path $stage 'pc'
    New-Item -ItemType Directory -Force $pcStage | Out-Null
    Copy-Item -LiteralPath $pcExe -Destination (Join-Path $pcStage 'rs-plant.exe')
    Copy-Item -LiteralPath (Join-Path $stage 'DbOption.toml') -Destination $pcStage
    foreach ($asset in @('fonts', 'textures')) {
        $assetSource = Join-Path $webStage "assets\$asset"
        $assetDestination = Join-Path $pcStage "assets\$asset"
        New-Item -ItemType Directory -Force $assetDestination | Out-Null
        Copy-Item -Path "$assetSource\*" -Destination $assetDestination -Recurse
    }
    @'
param([string]$ModelApiUrl = 'http://127.0.0.1:9099')
$ErrorActionPreference = 'Stop'
$env:PLANT_MODEL_API_URL = $ModelApiUrl
$env:PLANT_DATA_API_URL = $ModelApiUrl
Start-Process -FilePath (Join-Path $PSScriptRoot 'pc\rs-plant.exe') -WorkingDirectory (Join-Path $PSScriptRoot 'pc') -WindowStyle Hidden
'@ | Set-Content -LiteralPath (Join-Path $stage 'Start-PC.ps1') -Encoding utf8
    "@echo off`r`npowershell -NoProfile -ExecutionPolicy Bypass -File `"%~dp0Start-PC.ps1`" %*`r`n" | Set-Content -LiteralPath (Join-Path $stage 'Start-PC.cmd') -Encoding ascii
    "`n## Windows PC 客户端`n先用 Start-AMS.cmd 完成服务配置，再双击 Start-PC.cmd。客户端默认连接 http://127.0.0.1:9099；可通过 Start-PC.ps1 -ModelApiUrl 指定服务地址。在客户端设置中配置项目与数据库接入点。`n" | Add-Content -LiteralPath (Join-Path $stage 'README.md') -Encoding utf8
}
$free = (Get-PSDrive (Split-Path $OutDir -Qualifier).TrimEnd(':')).Free
Write-Step ("组 zip（{0} 压缩）；目标盘剩余 {1:N1} GB" -f $CompressionLevel, ($free / 1GB))

$files = New-Object System.Collections.ArrayList
$resources = New-Object System.Collections.ArrayList
[void]$resources.Add([ordered]@{
    path = 'resource/surreal'
    bytes = [long](($surqlSources | Measure-Object Length -Sum).Sum)
    files = $surqlSources.Count
})
[void]$resources.Add([ordered]@{
    path = 'schema'
    bytes = [long](($schemaSources | Measure-Object Length -Sum).Sum)
    files = $schemaSources.Count
})
$cl = [System.IO.Compression.CompressionLevel]::$CompressionLevel
$fs = [System.IO.File]::Open($zip, [System.IO.FileMode]::Create)
$archive = New-Object System.IO.Compression.ZipArchive($fs, [System.IO.Compression.ZipArchiveMode]::Create)
try {
    # 6a. 暂存目录内的一切（程序 + workspace 小资源 + 脚本 + 文档），逐一算 sha256
    Get-ChildItem -LiteralPath $stage -Recurse -File | Where-Object { $_.FullName -notmatch '\\smoke-logs\\' } | ForEach-Object {
        $rel = $_.FullName.Substring($stage.Length + 1)
        $entry = ($rel -replace '\\', '/')
        [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $_.FullName, $entry, $cl) | Out-Null
        $h = Get-Sha256Compat $_.FullName
        [void]$files.Add([ordered]@{ path = $entry; sha256 = $h; bytes = $_.Length })
    }
    # 6b. 打包机现场的 assets 一个字节都不进包（2026-09-15 起只剩 runtime 这一档）：
    # 运行期资源由目标环境自己提供，-Workspace / AMS_WORKSPACE 指过去。

    # 6c. release.json（不含自身 hash；zip 整体 sha 另写到 sibling）
    $backendFile = @($files | Where-Object { $_.path -eq 'aios-database.exe' })
    if ($backendFile.Count -ne 1) { throw "发布清单中 aios-database.exe 应恰好一条，实际 $($backendFile.Count)" }
    $manifest = [ordered]@{
        name             = $Name
        tier             = $packageTier
        workspace_included = $false
        meshes_included  = $false
        backend_version  = $BackendVersion
        backend_features = @($backendFeatures.Split(','))
        surreal_version  = '4.0.2'
        surreal_build    = $surrealVersion
        default_store_mode = 'surrealkv'
        backend_build_id = $backendBuildInfo.build_id
        backend_build_epoch = $backendBuildInfo.build_epoch
        backend_git_commit = $backendBuildInfo.git_commit
        backend_git_dirty  = [bool]$backendBuildInfo.git_dirty
        backend_sha256   = $backendFile[0].sha256
        backend_bytes    = $backendFile[0].bytes
        backend_pdb      = $backendPdb
        e3d_io_git_commit = $e3dIoGitCommit
        plant_ui_version = $WebVersion
        web_source       = $webSource
        web_source_sha256 = $webSourceSha256
        created          = (Get-Date).ToString('o')
        smoke            = $smoke
        files            = $files
        resources        = $resources
    }
    $mjson = $manifest | ConvertTo-Json -Depth 8
    if ($IncludePc) {
        $manifest.pc_version = $WebVersion
        $manifest.pc_executable = 'pc/rs-plant.exe'
        $manifest.pc_sha256 = Get-Sha256Compat (Join-Path $pcStage 'rs-plant.exe')
        $manifest.pc_smoke = @{ status = 'not_run'; reason = 'PC release build passed; interactive desktop startup not tested' }
        $mjson = $manifest | ConvertTo-Json -Depth 8
    }
    $mentry = $archive.CreateEntry('release.json', $cl)
    $sw = New-Object System.IO.StreamWriter($mentry.Open(), [System.Text.UTF8Encoding]::new($false))
    $sw.Write($mjson); $sw.Flush(); $sw.Dispose()
}
finally {
    $archive.Dispose(); $fs.Dispose()
}

# ── 7. 整包 sha256 + sibling release.json ────────────────────────────────────
$zipHash = Get-Sha256Compat $zip
$zipBytes = (Get-Item -LiteralPath $zip).Length
"$Name.zip  sha256=$zipHash  bytes=$zipBytes" | Set-Content -LiteralPath "$zip.sha256" -Encoding ascii
$manifest.zip = [ordered]@{ name = "$Name.zip"; bytes = $zipBytes; sha256 = $zipHash }
$manifest | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $OutDir "$Name.release.json") -Encoding UTF8

# 暂存目录（不含 assets，不是完整包）清掉，回收磁盘；zip 才是交付物
Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue

Write-Host ""
Write-Step "完成"
Write-Host ("  产物 : {0} ({1:N1} MB)" -f $zip, ($zipBytes / 1MB))
Write-Host ("  sha256: {0}" -f $zipHash)
Write-Host ("  冒烟 : {0}{1}" -f $smoke.status, $(if ($smoke.reason) { " —— $($smoke.reason)" } else { '' })) -ForegroundColor $(if ($smoked) { 'Green' } else { 'Yellow' })
if (-not $smoked) { Write-Host "  注意: 本产物『未冒烟』(见 release.json.smoke)" -ForegroundColor Yellow }
