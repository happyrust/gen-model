#requires -Version 7
<#
房间页的性能对拍（规范 048 的 SC-7：5000 间房时首屏和输入筛选的耗时不超过旧页面的 1.2 倍）。
备一个房间很多的模拟代理（环境变量 DEPLOY_DASH_MOCK_ROOMS），旧页面就是它自带的那一份；新页面两种来源：
  缺省：web-vue 的构建产物，由 vite preview 托管、/v1 转给同一个模拟代理（新页面的请求多走一道转发，量出来偏保守）；
  -VueExeDir：那个目录里嵌着新页面的代理（walk-embedded.ps1 编出来的），另起一个模拟代理托管，和旧页面一样是页面和接口同源。
再起一个无头浏览器，由 rooms-perf.js 轮流量两个页面。

用法：
  pwsh tests\rooms-perf.ps1                               5000 间房，每个页面量 5 遍，新页面用 web-vue\dist（先 npm.cmd run build）
  pwsh tests\rooms-perf.ps1 -VueExeDir target\vue-agent    新页面用嵌进代理的那一份
  pwsh tests\rooms-perf.ps1 -Rooms 5000 -Runs 7 -Out <目录>

结果在 -Out：perf.log（每一遍的数和中位数）、perf.json。退出码：0 达标，1 有一项超了，2 环境没备好或没量成。
只动自己起的进程：模拟代理按「程序和命令行里的根目录」来认，预览服务按进程号，浏览器按本次的资料夹。
#>
param(
    [int]$Rooms = 5000,
    [int]$Runs = 5,
    [int]$Port = 18695,
    [int]$VuePort = 14175,
    [int]$CdpPort = 19335,
    [string]$Root = (Join-Path $PSScriptRoot '..\target\test-run\mock-perf'),
    [string]$ExeDir = (Join-Path $PSScriptRoot '..\target\debug'),
    # 嵌着新页面的代理所在的目录。不给就用 vite preview 托管 web-vue\dist
    [string]$VueExeDir = '',
    [string]$Out = (Join-Path $PSScriptRoot '..\target\test-run\rooms-perf'),
    [string]$Browser = ''
)
$ErrorActionPreference = 'Stop'
$oldEncoding = [Console]::OutputEncoding
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$Root = [IO.Path]::GetFullPath($Root)
$ExeDir = [IO.Path]::GetFullPath($ExeDir)
$Out = [IO.Path]::GetFullPath($Out)
$agentExe = Join-Path $ExeDir 'deploy-dash-agent.exe'
$vueAgentExe = if ($VueExeDir) { Join-Path ([IO.Path]::GetFullPath($VueExeDir)) 'deploy-dash-agent.exe' } else { '' }
$vueRoot = "$Root-vue"
$agentUrl = "http://127.0.0.1:$Port"
$vueUrl = "http://127.0.0.1:$VuePort"
$vueDir = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\web-vue'))
$profileDir = Join-Path $Out 'profile'

function Exit-Early([string]$msg) { Write-Output "环境没备好：$msg"; [Console]::OutputEncoding = $oldEncoding; exit 2 }
if (-not (Test-Path -LiteralPath $agentExe)) { Exit-Early "缺代理程序 $agentExe。先经 output\ops\with-build-lock.ps1 编 deploy-dash" }
if (Test-Path -LiteralPath (Join-Path $ExeDir 'EMBEDS-VUE.txt')) { Exit-Early "$ExeDir 里的代理嵌的是新页面（见 EMBEDS-VUE.txt），当不了旧页面" }
if ($vueAgentExe -and -not (Test-Path -LiteralPath $vueAgentExe)) { Exit-Early "缺 $vueAgentExe。先跑 walk-embedded.ps1 编出嵌着新页面的代理" }
$viteJs = Join-Path $vueDir 'node_modules\vite\bin\vite.js'
if (-not $vueAgentExe) {
    if (-not (Test-Path -LiteralPath (Join-Path $vueDir 'dist\index.html'))) { Exit-Early "没有 $vueDir\dist\index.html。先在 web-vue 里 npm.cmd run build" }
    if (-not (Test-Path -LiteralPath $viteJs)) { Exit-Early "没有 $viteJs。先在 web-vue 里 npm.cmd ci" }
}
if (-not $Browser) {
    $Browser = @(
        "$env:ProgramFiles\Google\Chrome\Application\chrome.exe",
        "${env:ProgramFiles(x86)}\Google\Chrome\Application\chrome.exe",
        "$env:LOCALAPPDATA\Google\Chrome\Application\chrome.exe",
        "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe",
        "$env:ProgramFiles\Microsoft\Edge\Application\msedge.exe"
    ) | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
}
if (-not $Browser) { Exit-Early '没找到 Chrome 或 Edge，用 -Browser 指定浏览器程序' }
foreach ($p in @($Port, $CdpPort, $VuePort)) {
    if (Get-NetTCPConnection -LocalPort $p -State Listen -ErrorAction SilentlyContinue) { Exit-Early "端口 $p 被别的程序占着" }
}

function Get-OurAgents {
    @(Get-CimInstance Win32_Process -Filter "Name='deploy-dash-agent.exe'" | Where-Object {
        $cmd = [string]$_.CommandLine
        $_.ExecutablePath -and (@($agentExe, $vueAgentExe) -icontains [IO.Path]::GetFullPath($_.ExecutablePath)) -and
        ($cmd.IndexOf("`"$Root`"", [StringComparison]::OrdinalIgnoreCase) -ge 0 -or $cmd.IndexOf("`"$vueRoot`"", [StringComparison]::OrdinalIgnoreCase) -ge 0)
    })
}
function Stop-OurAgents {
    $procs = Get-OurAgents
    foreach ($p in $procs) { Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue }
    if ($procs.Count -gt 0) { Start-Sleep -Milliseconds 800 }
}
function Stop-OurBrowser {
    $name = [IO.Path]::GetFileName($Browser)
    Get-CimInstance Win32_Process -Filter "Name='$name'" |
        Where-Object { ([string]$_.CommandLine).IndexOf($profileDir, [StringComparison]::OrdinalIgnoreCase) -ge 0 } |
        ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
}
function Wait-Http([string]$url, [int]$secs) {
    $deadline = (Get-Date).AddSeconds($secs)
    while ((Get-Date) -lt $deadline) {
        try { if ([int](Invoke-WebRequest -Uri $url -UseBasicParsing -TimeoutSec 2 -SkipHttpErrorCheck).StatusCode -eq 200) { return $true } } catch { }
        Start-Sleep -Milliseconds 400
    }
    return $false
}
# 起一个房间很多的模拟代理，切到「服务都在跑」，返回它的令牌
function Start-MockAgent([string]$exe, [string]$root, [int]$port, [string]$log) {
    & (Join-Path $PSScriptRoot 'mock-root.ps1') -Root $root -ExeDir (Split-Path -Parent $exe) -Reset | Out-Null
    foreach ($rel in 'run\gui\jobs', 'run\gui\watchdog.json') {
        $p = Join-Path $root $rel
        if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Recurse -Force }
    }
    $saved = $env:DEPLOY_DASH_MOCK_ROOMS
    $env:DEPLOY_DASH_MOCK_ROOMS = "$Rooms"
    try {
        $null = Start-Process -FilePath $exe -ArgumentList @('--root', "`"$root`"", '--listen', "127.0.0.1:$port", '--mock') `
            -WindowStyle Hidden -PassThru -RedirectStandardOutput $log -RedirectStandardError "$log.stderr"
    } finally {
        $env:DEPLOY_DASH_MOCK_ROOMS = $saved
    }
    if (-not (Wait-Http "http://127.0.0.1:$port/v1/ping" 30)) { throw "ENV:模拟代理 30 秒内没有应答，看 $log" }
    $tok = (Get-Content -Raw -LiteralPath (Join-Path $root 'run\gui\agent.token')).Trim()
    $fx = Invoke-WebRequest -Method POST -Uri "http://127.0.0.1:$port/v1/debug/fixture" -Headers @{ Authorization = "Bearer $tok" } `
        -Body '{"fixture":"running_healthy"}' -ContentType 'application/json' -UseBasicParsing -SkipHttpErrorCheck -TimeoutSec 15
    if ([int]$fx.StatusCode -ne 200) { throw "ENV:切到 running_healthy 没成（HTTP $([int]$fx.StatusCode)）" }
    return $tok
}

New-Item -ItemType Directory -Force -Path $Out | Out-Null
$vueProc = $null
$code = 2
try {
    Stop-OurAgents
    $tok = Start-MockAgent $agentExe $Root $Port (Join-Path $Out 'agent.log')
    $n = (Invoke-RestMethod -Uri "$agentUrl/v1/rooms" -Headers @{ Authorization = "Bearer $tok" } -TimeoutSec 30).rooms.Count
    if ($n -ne $Rooms) { throw "ENV:模拟代理给了 $n 间房，不是 $Rooms 间（DEPLOY_DASH_MOCK_ROOMS 没生效？）" }
    if ($vueAgentExe) {
        # 嵌着新页面的代理：用它自己的根目录和令牌，房间清单和旧的那个一样（同样的模拟数据）
        $vueTok = Start-MockAgent $vueAgentExe $vueRoot $VuePort (Join-Path $Out 'agent-vue.log')
    } else {
        $env:AGENT_URL = $agentUrl
        $vueProc = Start-Process -FilePath (Get-Command node).Source -WorkingDirectory $vueDir -WindowStyle Hidden -PassThru `
            -ArgumentList @("`"$viteJs`"", 'preview', '--host', '127.0.0.1', '--port', "$VuePort", '--strictPort') `
            -RedirectStandardOutput (Join-Path $Out 'vite-preview.log') -RedirectStandardError (Join-Path $Out 'vite-preview.log.stderr')
        if (-not (Wait-Http "$vueUrl/" 30)) { throw "ENV:vite preview 30 秒内没有应答，看 $Out\vite-preview.log" }
        $vueTok = $tok
    }
    if (Test-Path -LiteralPath $profileDir) { Remove-Item -LiteralPath $profileDir -Recurse -Force }
    $null = Start-Process -FilePath $Browser -PassThru -ArgumentList @(
        '--headless=new', "--remote-debugging-port=$CdpPort", "--user-data-dir=`"$profileDir`"",
        '--no-first-run', '--no-default-browser-check', '--disable-gpu', '--window-size=1440,900', 'about:blank')
    if (-not (Wait-Http "http://127.0.0.1:$CdpPort/json/version" 30)) { throw "ENV:浏览器的调试端口 $CdpPort 30 秒内没有应答" }
    $source = if ($vueAgentExe) { "嵌在代理里（$vueAgentExe）" } else { 'web-vue\dist，经 vite preview' }
    $head = @("房间页性能对拍（$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')）：$Rooms 间房，每个页面 $Runs 遍", "旧页面：$agentUrl/；新页面：$vueUrl/（$source）", '')
    $output = & node (Join-Path $PSScriptRoot 'rooms-perf.js') "$CdpPort" --page "old=$agentUrl/#token=$tok" --page "new=$vueUrl/#token=$vueTok" `
        --rooms "$Rooms" --runs "$Runs" --out (Join-Path $Out 'perf.json') 2>&1 | ForEach-Object { "$_" }
    $code = $LASTEXITCODE
    ($head + $output) | Set-Content -LiteralPath (Join-Path $Out 'perf.log') -Encoding utf8
    ($head + $output) | ForEach-Object { Write-Output $_ }
} catch {
    $m = [string]$_.Exception.Message
    if (-not $m.StartsWith('ENV:')) { throw }
    Write-Output "环境没备好：$($m.Substring(4))"
    $code = 2
} finally {
    Stop-OurBrowser
    Stop-OurAgents
    if ($vueProc) { Stop-Process -Id $vueProc.Id -Force -ErrorAction SilentlyContinue }
    [Console]::OutputEncoding = $oldEncoding
}
exit $code
