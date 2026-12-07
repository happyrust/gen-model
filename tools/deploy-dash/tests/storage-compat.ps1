#requires -Version 7
<#
存储兼容检查（规范 048 的 SC-5，tasks.md T601 的后半）：同一个浏览器资料夹、同一个页面地址，先用旧页面存下服务器列表、当前站点、
登录状态、深色主题、侧栏折叠，再换成嵌新页面的代理打开，逐项核对；旧页面写的 localStorage 要一个字不差（新页面打开时没有改写）。

就是 walk-plan.json 里的 storage 一轮（walk-compat-old.json、walk-compat-new.json）。这一轮要在两份场景之间换代理，
walk-all.ps1 不跑它，由这里跑；结果目录和 walk-all.ps1 的一样（summary.txt、<场景>.log、请求记录、shots\storage\），
walk-baseline.ps1 录基线、walk-verdict.js 判定都照常用。

做法：重备模拟环境；起旧页面的代理和一台「二号机」（-Port2、-Root2，整遍不换）；新的浏览器资料夹里在旧页面上跑 walk-compat-old.json；
停掉旧代理，同一个端口、同一个根目录起 -NewExeDir 里的代理（令牌文件和建好的站点都留着）；再跑 walk-compat-new.json。
-Pass 定换代理时浏览器怎么办：
  reopen  经调试端口正常关掉浏览器（存储落盘），换完代理用同一个资料夹重开。就是 SC-5 说的「用旧页面建好的浏览器配置打开新页面」（缺省）
  reload  浏览器不关，在同一个标签页里接着跑。代理原地升级时用户看到的样子：sessionStorage 也还在，另外查 15 分钟状态历史是不是接着记
-NewExeDir 指向旧页面的代理（target\debug）就是对照：新旧都是旧页面，跑两遍交给 walk-baseline.ps1 录基线。

用法：
  pwsh tests\storage-compat.ps1 -NewExeDir target\debug -Out target\test-run\storage-base-a      对照（录基线要跑两遍）
  pwsh tests\storage-compat.ps1 -Out target\test-run\walk-m6-storage                              新页面（target\vue-agent，walk-embedded.ps1 编的）
  pwsh tests\storage-compat.ps1 -Pass reload -Out target\test-run\walk-m6-storage-reload
全部通过退出码 0，有不符退出码 1，环境没备好退出码 2。

只动自己起的进程：模拟代理按「程序是 -OldExeDir 或 -NewExeDir 里那个、命令行带这次的根目录」来认，浏览器按「命令行带本次的资料夹」来认。
#>
param(
    [ValidateSet('reopen', 'reload')][string]$Pass = 'reopen',
    [int]$Port = 18791,
    [int]$Port2 = 18792,
    [int]$CdpPort = 19433,
    [string]$Root = (Join-Path $PSScriptRoot '..\target\test-run\compat-a'),
    [string]$Root2 = (Join-Path $PSScriptRoot '..\target\test-run\compat-b'),
    [string]$OldExeDir = (Join-Path $PSScriptRoot '..\target\debug'),
    [string]$NewExeDir = (Join-Path $PSScriptRoot '..\target\vue-agent'),
    [string]$Out = (Join-Path $PSScriptRoot '..\target\test-run\walk-m6-storage'),
    # 浏览器程序。缺省找 Chrome，没有就找 Edge
    [string]$Browser = ''
)
$ErrorActionPreference = 'Stop'
$oldEncoding = [Console]::OutputEncoding
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$Root = [IO.Path]::GetFullPath($Root)
$Root2 = [IO.Path]::GetFullPath($Root2)
$OldExeDir = [IO.Path]::GetFullPath($OldExeDir)
$NewExeDir = [IO.Path]::GetFullPath($NewExeDir)
$Out = [IO.Path]::GetFullPath($Out)
$runBase = Split-Path -Parent $Root
$oldExe = Join-Path $OldExeDir 'deploy-dash-agent.exe'
$newExe = Join-Path $NewExeDir 'deploy-dash-agent.exe'
$agentUrl = "http://127.0.0.1:$Port"
$round = 'storage'

function Exit-Early([string]$msg) { Write-Output "环境没备好：$msg"; [Console]::OutputEncoding = $oldEncoding; exit 2 }
# 跑到一半发现环境不对：抛出去，由最外层接住、停掉自己起的进程后以退出码 2 结束
function Fail-Env([string]$msg) { throw "ENV:$msg" }

$plan = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'walk-plan.json') -Encoding utf8 | ConvertFrom-Json -AsHashtable
if (-not $plan.rounds.ContainsKey($round)) { Exit-Early "walk-plan.json 的 rounds 里没有 $round 这一轮" }
$scenOld, $scenNew = @($plan.rounds[$round])
if ($Root.IndexOf($Root2, [StringComparison]::OrdinalIgnoreCase) -ge 0 -or $Root2.IndexOf($Root, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
    Exit-Early '-Root 和 -Root2 的路径不能一个包着另一个（认自己起的代理是看命令行里有没有这段路径）'
}
foreach ($exe in @($oldExe, $newExe)) {
    if (-not (Test-Path -LiteralPath $exe)) { Exit-Early "缺代理程序 $exe" }
}
# walk-embedded.ps1 临时嵌新页面时在这里留的标记：旧页面那一侧必须真是旧页面
if (Test-Path -LiteralPath (Join-Path $OldExeDir 'EMBEDS-VUE.txt')) {
    Exit-Early "$OldExeDir 里的代理嵌的是新页面（见该目录下的 EMBEDS-VUE.txt），旧页面那一侧要用编回旧页面的代理"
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

function Get-OurAgents {
    @(Get-CimInstance Win32_Process -Filter "Name='deploy-dash-agent.exe'" | Where-Object {
        $cmd = [string]$_.CommandLine
        $_.ExecutablePath -and (@($oldExe, $newExe) -icontains [IO.Path]::GetFullPath($_.ExecutablePath)) -and
        ($cmd.IndexOf($Root, [StringComparison]::OrdinalIgnoreCase) -ge 0 -or $cmd.IndexOf($Root2, [StringComparison]::OrdinalIgnoreCase) -ge 0)
    })
}
function Stop-OurAgents {
    $procs = Get-OurAgents
    foreach ($p in $procs) { Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue }
    if ($procs.Count -gt 0) { Start-Sleep -Milliseconds 800 }
}
function Get-OurBrowser([string]$profileDir) {
    $name = [IO.Path]::GetFileName($Browser)
    @(Get-CimInstance Win32_Process -Filter "Name='$name'" |
        Where-Object { ([string]$_.CommandLine).IndexOf($profileDir, [StringComparison]::OrdinalIgnoreCase) -ge 0 })
}
function Stop-OurBrowser([string]$profileDir) {
    foreach ($p in (Get-OurBrowser $profileDir)) { Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue }
}
function Test-Listening([int]$p) {
    [bool](Get-NetTCPConnection -LocalPort $p -State Listen -ErrorAction SilentlyContinue)
}
function Wait-Http([string]$url, [int]$secs) {
    $deadline = (Get-Date).AddSeconds($secs)
    while ((Get-Date) -lt $deadline) {
        try {
            $r = Invoke-WebRequest -Uri $url -UseBasicParsing -TimeoutSec 2 -SkipHttpErrorCheck
            if ([int]$r.StatusCode -eq 200) { return $true }
        } catch { }
        Start-Sleep -Milliseconds 400
    }
    return $false
}
# 代理送出的页面的 sha256 开头，算法和 walk-all.ps1 一样（对得上 dashboard.html 或 web-vue\dist\index.html 的文件哈希）
function Get-PageSha([string]$url) {
    $page = Invoke-WebRequest -Uri "$url/" -UseBasicParsing -TimeoutSec 15
    $bytes = [Text.Encoding]::UTF8.GetBytes([string]$page.Content)
    [BitConverter]::ToString([Security.Cryptography.SHA256]::HashData($bytes)).Replace('-', '').ToLowerInvariant().Substring(0, 16)
}
# 起一个模拟代理并切到「服务都在跑」，返回进程
function Start-Agent([string]$exe, [string]$root, [int]$port, [string]$log) {
    if (Test-Listening $port) { Fail-Env "端口 $port 被别的程序占着" }
    $proc = Start-Process -FilePath $exe -ArgumentList @('--root', "`"$root`"", '--listen', "127.0.0.1:$port", '--mock') `
        -WindowStyle Hidden -PassThru -RedirectStandardOutput $log -RedirectStandardError "$log.stderr"
    $url = "http://127.0.0.1:$port"
    if (-not (Wait-Http "$url/v1/ping" 30)) { Fail-Env "模拟代理（$exe，端口 $port）30 秒内没有应答，看 $log" }
    $tokFile = Join-Path $root 'run\gui\agent.token'
    if (-not (Test-Path -LiteralPath $tokFile)) { Fail-Env "模拟代理起来了，但没有令牌文件 $tokFile" }
    $tok = (Get-Content -Raw -LiteralPath $tokFile).Trim()
    $fx = Invoke-WebRequest -Method POST -Uri "$url/v1/debug/fixture" -Headers @{ Authorization = "Bearer $tok" } `
        -Body '{"fixture":"running_healthy"}' -ContentType 'application/json' -UseBasicParsing -SkipHttpErrorCheck -TimeoutSec 15
    if ([int]$fx.StatusCode -ne 200) { Fail-Env "端口 $port 的模拟代理切到 running_healthy 没成（HTTP $([int]$fx.StatusCode)）" }
    return $proc
}
function Stop-Agent($proc, [int]$port) {
    if ($proc) { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue }
    $deadline = (Get-Date).AddSeconds(10)
    while ((Get-Date) -lt $deadline -and (Test-Listening $port)) { Start-Sleep -Milliseconds 300 }
    if (Test-Listening $port) { Fail-Env "停了旧代理，端口 $port 10 秒后还有程序在听" }
}
function Start-Browser([string]$profileDir) {
    if (Test-Listening $CdpPort) { Fail-Env "调试端口 $CdpPort 被别的程序占着，用 -CdpPort 换一个" }
    $null = Start-Process -FilePath $Browser -PassThru -ArgumentList @(
        '--headless=new', "--remote-debugging-port=$CdpPort", "--user-data-dir=`"$profileDir`"",
        '--no-first-run', '--no-default-browser-check', '--disable-gpu', '--window-size=1440,900', 'about:blank')
    if (-not (Wait-Http "http://127.0.0.1:$CdpPort/json/version" 30)) { Fail-Env "浏览器的调试端口 $CdpPort 30 秒内没有应答" }
}
# 经调试端口正常关浏览器：它自己把 localStorage 落盘。直接杀进程可能丢掉最后几秒写的；15 秒还没退就杀
function Close-Browser([string]$profileDir) {
    if ((Get-OurBrowser $profileDir).Count -eq 0) { return }
    try {
        $ver = Invoke-RestMethod -Uri "http://127.0.0.1:$CdpPort/json/version" -TimeoutSec 5
        $js = "const ws = new WebSocket(process.argv[1]); ws.onopen = () => ws.send(JSON.stringify({ id: 1, method: 'Browser.close' })); ws.onmessage = () => process.exit(0); ws.onerror = () => process.exit(0); setTimeout(() => process.exit(0), 5000);"
        & node -e $js $ver.webSocketDebuggerUrl | Out-Null
    } catch { }
    $deadline = (Get-Date).AddSeconds(15)
    while ((Get-Date) -lt $deadline -and (Get-OurBrowser $profileDir).Count -gt 0) { Start-Sleep -Milliseconds 300 }
    Stop-OurBrowser $profileDir
}
# 跑一份场景，参数和输出文件的写法和 walk-all.ps1 一样；返回退出码、全部输出、结尾那一行和不符的行
function Invoke-Walk([string]$scenario, [hashtable]$vars) {
    $name = [IO.Path]::GetFileNameWithoutExtension($scenario)
    $walkArgs = @(
        (Join-Path $PSScriptRoot 'web-walk.js'), "$CdpPort", (Join-Path $PSScriptRoot $scenario),
        '--run', $runBase, '--mock-root', $Root, '--agent-port', "$Port",
        '--shots', (Join-Path $Out "shots\$round"),
        '--dom', (Join-Path $Out "dom\$round"),
        '--reqlog', (Join-Path $Out "$name.reqlog.jsonl"),
        '--netlog', (Join-Path $Out "$name.netlog.jsonl"),
        '--storage', (Join-Path $Out "$name.storage.json"))
    foreach ($k in $vars.Keys) { $walkArgs += @('--var', "$k=$($vars[$k])") }
    $output = @(& node @walkArgs 2>&1 | ForEach-Object { "$_" })
    $code = $LASTEXITCODE
    $output | Set-Content -LiteralPath (Join-Path $Out "$name.log") -Encoding utf8
    $last = [string]($output | Where-Object { $_ -match '^== ' } | Select-Object -Last 1)
    if (-not $last) { $last = '没有跑到结尾' }
    $bad = @($output | Where-Object { $_ -match '^(FAIL |STEP-FAIL )' } | ForEach-Object { $_.Substring(0, [Math]::Min(300, $_.Length)) })
    $line = '{0,-22} {1}  (退出码 {2})' -f $scenario, $last, $code
    Write-Output "  $line" | Out-Host
    foreach ($b in $bad) { Write-Output "    $b" | Out-Host }
    $summary.Add($line)
    foreach ($b in $bad) { $summary.Add("    $b") }
    return @{ Code = $code; Output = $output }
}

if (Test-Path -LiteralPath $Out) { Remove-Item -LiteralPath $Out -Recurse -Force }
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$profileDir = Join-Path $Out "profile-$round"
$summary = [System.Collections.Generic.List[string]]::new()
$anyFail = $false
$envError = ''
$shaOld = ''
$shaNew = ''
$baselineMark = 'eval> 兼容基线: '

try {
    Write-Output "===== 第 $round 轮（$Pass）====="
    Stop-OurAgents
    foreach ($p in @($Port, $Port2, $CdpPort)) { if (Test-Listening $p) { Fail-Env "端口 $p 被别的程序占着" } }
    # 1. 备模拟环境：本页所在的这台和二号机都重置根目录，任务记录、守护记录、协同组定义清掉（和 walk-all.ps1 一样）
    foreach ($r in @($Root, $Root2)) {
        & (Join-Path $PSScriptRoot 'mock-root.ps1') -Root $r -ExeDir $OldExeDir -UpgradeKey -Reset | ForEach-Object { Write-Output "  mock-root> $_" }
        foreach ($rel in 'run\gui\jobs', 'run\gui\watchdog.json', 'run\gui\collab.json') {
            $q = Join-Path $r $rel
            if (Test-Path -LiteralPath $q) { Remove-Item -LiteralPath $q -Recurse -Force }
        }
    }
    # 2. 起旧页面的代理和二号机
    $agentA = Start-Agent $oldExe $Root $Port (Join-Path $Out "agent-$round-old.log")
    $null = Start-Agent $oldExe $Root2 $Port2 (Join-Path $Out "agent-$round-peer.log")
    $shaOld = Get-PageSha $agentUrl
    # 3. 旧页面上备好数据
    Start-Browser $profileDir
    $old = Invoke-Walk $scenOld @{ AGENT2_PORT = "$Port2" }
    if ($old.Code -ne 0) { $anyFail = $true }
    $mark = [string]($old.Output | Where-Object { $_.StartsWith($baselineMark) } | Select-Object -Last 1)
    if (-not $mark) { Fail-Env "$scenOld 的输出里没有「兼容基线」那一行，新页面那一份没法比" }
    $b64 = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($mark.Substring($baselineMark.Length)))
    # 4. 换代理：同一个端口、同一个根目录，程序换成 -NewExeDir 里的那个。令牌文件变了的话旧页面存的令牌本来就作废，没法比
    $tokFile = Join-Path $Root 'run\gui\agent.token'
    $tokBefore = (Get-FileHash -LiteralPath $tokFile -Algorithm SHA256).Hash
    if ($Pass -eq 'reopen') { Close-Browser $profileDir }
    Stop-Agent $agentA $Port
    $agentA = Start-Agent $newExe $Root $Port (Join-Path $Out "agent-$round-new.log")
    if ((Get-FileHash -LiteralPath $tokFile -Algorithm SHA256).Hash -ne $tokBefore) { Fail-Env "代理换了以后令牌文件变了（$tokFile）" }
    $shaNew = Get-PageSha $agentUrl
    if ($Pass -eq 'reopen') { Start-Browser $profileDir }
    # 5. 新页面上查
    $session = if ($Pass -eq 'reload') { 'kept' } else { 'fresh' }
    $new = Invoke-Walk $scenNew @{ AGENT2_PORT = "$Port2"; OLD_STATE_B64 = $b64; SESSION = $session }
    if ($new.Code -ne 0) { $anyFail = $true }
} catch {
    $m = [string]$_.Exception.Message
    if (-not $m.StartsWith('ENV:')) { throw }
    $envError = $m.Substring(4)
    Write-Output "环境没备好：$envError"
    $summary.Add("环境没备好，中途停下：$envError")
} finally {
    Close-Browser $profileDir
    Stop-OurAgents
    # 头两行的写法和 walk-all.ps1 一样（walk-verdict.js、walk-baseline.ps1 读它们）：这里的「页面」是换了代理以后的那一个
    $head = @(
        "走查结果（$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')，storage-compat.ps1，$Pass）",
        "页面：$agentUrl/（sha256 开头 $shaNew）；模拟代理：$agentUrl",
        "轮：$round",
        "先在旧页面（$oldExe，sha256 开头 $shaOld）上跑 $scenOld，再换成 $newExe 跑 $scenNew（$(if ($Pass -eq 'reopen') { '中间关掉浏览器、用同一个资料夹重开' } else { '浏览器不关，同一个标签页' })）",
        ''
    )
    ($head + $summary) | Set-Content -LiteralPath (Join-Path $Out 'summary.txt') -Encoding utf8
    [Console]::OutputEncoding = $oldEncoding
}

Write-Output "结果在 $Out\summary.txt"
if ($envError) { exit 2 }
if ($anyFail) { exit 1 }
exit 0
