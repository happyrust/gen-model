#requires -Version 7
<#
内嵌模式走查（规范 048，里程碑出口用）：把 web-vue 的构建产物嵌进模拟代理再跑走查，和发布以后的形态一样（页面和接口同源）。
日常用代理模式（walk-all.ps1 -Vue）；里程碑出口以这里的结果为准。M6 切换以后 dashboard.html 本来就是新页面，这个脚本就不需要了。

做的事：
  1. 在 web-vue 里构建并过产物门禁（node scripts\gate.mjs，这一步不动 dashboard.html）。
  2. 等构建锁空出来，把产物临时写进 deploy-agent\src\dashboard.html，经 with-build-lock.ps1 编出代理；
     编完（或者编不成）立刻用 git checkout 把 dashboard.html 还原。
  3. 把嵌着新页面的代理拷到 -VueExeDir（缺省 target\vue-agent），再经 with-build-lock.ps1 把 target\debug 里的代理编回旧页面。
     两次编译之间 target\debug 里留一个 EMBEDS-VUE.txt，walk-all.ps1 看到它就不用这个目录里的代理（免得把新页面当成旧页面录基线）。
  4. 用拷出来的代理跑 walk-all.ps1。

dashboard.html 被改着的时间只有第 2 步编译的那一会儿。编译都经构建锁，不用 cargo clean。

用法：
  pwsh tests\walk-embedded.ps1                                    只跑 shell 一轮
  pwsh tests\walk-embedded.ps1 -Rounds main,plantui,watchdog,shell -Out <目录>

退出码：walk-all.ps1 的退出码（0 全部通过，1 有不符，2 环境没备好）；3 = 构建或编译这一段没做成。
#>
param(
    [string[]]$Rounds = @('shell'),
    [string]$Out = (Join-Path $PSScriptRoot '..\target\test-run\walk-embedded'),
    [string]$VueExeDir = (Join-Path $PSScriptRoot '..\target\vue-agent'),
    # 构建锁脚本。缺省取主工作树里的 output\ops\with-build-lock.ps1
    [string]$BuildLock = '',
    # 等构建锁最多等多少分钟
    [int]$WaitLockMinutes = 180,
    [int]$Port = 18691,
    [int]$CdpPort = 19333
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$Rounds = @($Rounds | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
$dash = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$vueDir = Join-Path $dash 'web-vue'
$exeDir = Join-Path $dash 'target\debug'
$VueExeDir = [IO.Path]::GetFullPath($VueExeDir)
$Out = [IO.Path]::GetFullPath($Out)
$repo = (& git -C $PSScriptRoot rev-parse --show-toplevel).Trim()
$workDir = Split-Path -Parent $repo
$dashHtmlRel = 'tools/deploy-dash/deploy-agent/src/dashboard.html'
$dashHtml = Join-Path $repo $dashHtmlRel
$marker = Join-Path $exeDir 'EMBEDS-VUE.txt'
if (-not $BuildLock) {
    $common = (& git -C $PSScriptRoot rev-parse --path-format=absolute --git-common-dir).Trim()
    $BuildLock = Join-Path (Split-Path -Parent $common) 'output\ops\with-build-lock.ps1'
}
$lockFile = Join-Path (Split-Path -Parent $BuildLock) 'build.lock'
$manifest = Join-Path $dash 'Cargo.toml'
$buildLog = Join-Path $dash 'target\spec048-build.log'

function Stop-Here([string]$msg) { Write-Output "没做成：$msg"; exit 3 }
function Sha16([string]$file) { (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.Substring(0, 16).ToLowerInvariant() }

# 要编哪几个程序：守护那一轮用 deploy-agent-dev，其余用 deploy-dash-agent（见 walk-all.ps1）
$builds = @(, @('build', '-p', 'deploy-dash', '--offline', '--locked', '--manifest-path', $manifest))
$exes = @('deploy-dash-agent.exe')
if ($Rounds -contains 'watchdog') {
    $builds += , @('build', '-p', 'deploy-agent', '--bin', 'deploy-agent-dev', '--offline', '--locked', '--manifest-path', $manifest)
    $exes += 'deploy-agent-dev.exe'
}
function Invoke-Builds([string]$what) {
    $env:RUSTUP_TOOLCHAIN = 'stable'
    # 进度用 Write-Host：这个函数的输出流只留给返回的退出码
    foreach ($b in $builds) {
        Write-Host "  编译（$what）：cargo $($b[0..2] -join ' ') …"
        & pwsh -NoProfile -File $BuildLock -Who spec048 -WorkDir $workDir -Log $buildLog -CargoArgs ($b -join ',') -Jobs 2 -StartCommitFreeGb 14 -WaitMinutes $WaitLockMinutes | Select-Object -Last 2 | ForEach-Object { Write-Host "    $_" }
        $code = $LASTEXITCODE
        if ($code -ne 0) { return $code }
    }
    return 0
}

if (-not (Test-Path -LiteralPath $BuildLock)) { Stop-Here "找不到构建锁脚本 $BuildLock，用 -BuildLock 指定" }
& git -C $repo diff --quiet -- $dashHtmlRel
if ($LASTEXITCODE -ne 0) { Stop-Here "$dashHtmlRel 有没提交的改动。这个脚本会临时改写它再用 git checkout 还原，先把现有的改动处理掉" }

Write-Output '===== 1. 构建新页面并过产物门禁 ====='
Push-Location $vueDir
try {
    & node scripts/gate.mjs | Select-Object -Last 2 | ForEach-Object { Write-Output "  $_" }
    if ($LASTEXITCODE -ne 0) { Stop-Here '产物门禁没过，先在 web-vue 里 npm.cmd run check' }
} finally { Pop-Location }
$dist = Join-Path $vueDir 'dist\index.html'
$vueSha = Sha16 $dist
$legacySha = Sha16 $dashHtml

Write-Output '===== 2. 临时嵌入新页面，编出代理 ====='
$deadline = (Get-Date).AddMinutes($WaitLockMinutes)
$told = $false
while (Test-Path -LiteralPath $lockFile) {
    if (-not $told) { Write-Output "  构建锁被占着（$((Get-Content -LiteralPath $lockFile -ErrorAction SilentlyContinue | Select-Object -First 1) -replace ' cargo=.*$', '')），等它空出来再动 dashboard.html"; $told = $true }
    if ((Get-Date) -gt $deadline) { Stop-Here "等了 $WaitLockMinutes 分钟构建锁还没空出来" }
    Start-Sleep -Seconds 15
}
$rc = 0
try {
    Copy-Item -LiteralPath $dist -Destination $dashHtml -Force
    Set-Content -LiteralPath $marker -Value "这个目录里的代理嵌的是 web-vue 的新页面（sha256 开头 $vueSha），不是旧页面。walk-embedded.ps1 会把它编回去；要手工编回去见 tools\deploy-dash\Cargo.toml 开头。" -Encoding utf8
    $rc = Invoke-Builds '嵌新页面'
} finally {
    & git -C $repo checkout -- $dashHtmlRel
    Write-Output "  dashboard.html 已还原（sha256 开头 $(Sha16 $dashHtml)，还原前嵌的是 $vueSha）"
}
if ((Sha16 $dashHtml) -ne $legacySha) { Stop-Here 'dashboard.html 还原以后和开始时不一样，先查清楚' }
if ($rc -ne 0) { Stop-Here "嵌新页面的代理没编成（退出码 $rc，日志 $buildLog）。target\debug 里的代理可能是半新半旧的，重跑本脚本或手工编一遍" }

Write-Output '===== 3. 拷出嵌新页面的代理，把 target\debug 编回旧页面 ====='
New-Item -ItemType Directory -Force -Path $VueExeDir | Out-Null
foreach ($e in $exes) { Copy-Item -LiteralPath (Join-Path $exeDir $e) -Destination (Join-Path $VueExeDir $e) -Force }
Set-Content -LiteralPath (Join-Path $VueExeDir 'README.txt') -Value "walk-embedded.ps1 拷出来的代理，嵌的是 web-vue 的新页面（sha256 开头 $vueSha，$(Get-Date -Format 'yyyy-MM-dd HH:mm')）。" -Encoding utf8
$rc = Invoke-Builds '编回旧页面'
if ($rc -eq 0) { Remove-Item -LiteralPath $marker -Force -ErrorAction SilentlyContinue }
else { Write-Output "  注意：target\debug 里的代理没能编回旧页面（退出码 $rc），还嵌着新页面，EMBEDS-VUE.txt 留着。跑旧页面的走查前先编一遍（命令见 Cargo.toml 开头）" }

Write-Output '===== 4. 用嵌新页面的代理跑走查 ====='
& pwsh -NoProfile -File (Join-Path $PSScriptRoot 'walk-all.ps1') -ExeDir $VueExeDir -Rounds ($Rounds -join ',') -Out $Out -Port $Port -CdpPort $CdpPort | Where-Object { "$_" -notmatch 'mock-root>' }
$walk = $LASTEXITCODE
$summary = Join-Path $Out 'summary.txt'
if (Test-Path -LiteralPath $summary) {
    $served = [regex]::Match((Get-Content -Raw -LiteralPath $summary), 'sha256 开头 ([0-9a-f]{16})').Groups[1].Value
    if ($served -ne $vueSha) { Write-Output "注意：走查打开的页面 sha256 开头 $served，和刚构建的新页面 $vueSha 不一样，这一轮结果不算数"; if ($walk -eq 0) { $walk = 3 } }
    else { Write-Output "走查打开的就是刚构建的新页面（sha256 开头 $vueSha）" }
}
exit $walk
