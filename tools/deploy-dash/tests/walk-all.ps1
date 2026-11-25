#requires -Version 7
<#
一条命令跑完网页走查（规范 048 的 T007）：备模拟环境、起模拟代理、起无头浏览器、跑场景、收结果。

为什么要它：跑法以前只写在提交说明里（先停模拟代理、重置根目录、切到 running_healthy、浏览器用新的资料夹），
少一步就会有几条断言不过。规范 048 要拿同一组场景对拍新旧两个页面，跑法得固定下来。

分几轮跑，每一轮都用刚备好的模拟环境（任务记录和守护的记录清空）和新的浏览器资料夹。每一轮跑哪些场景写在 walk-plan.json 的 rounds 里（walk-verdict.js 也读它）：
  main      walk.json，接着 walk2.json（同一个浏览器页面）
  plantui   walk-plantui.json
  watchdog  walk-watchdog.json（这一轮用 deploy-agent-dev.exe：场景要注入「rs-server 退出」的故障，deploy-dash-agent 的模拟数据不认）
  shell     walk-shell.json（规范 048 M1 补的：登录、切页、深浅色、侧栏、切换服务器和站点）
  规范 048 后面的里程碑补的轮也在 walk-plan.json 里
  collab    walk-collab.json（规范 048 M5 补的异地协同）。这一轮另起两个模拟代理当另外两台服务器（-Port2、-Root2，-Port3、-Root3）：
            协同组的成员要在不同的站点上（同一个站点换个地址连两次，两个「成员」写的是同一份组定义，改组时版本号对不上），
            加成员又要一个同工程、还没进组的站点，而同一个代理上工程代号不能重复
  storage   walk-compat-old.json、walk-compat-new.json（规范 048 M6 补的存储兼容）：两份之间要换代理，由 storage-compat.ps1 跑，这里不跑

要用到的程序都在 -ExeDir：deploy-dash-agent.exe（cargo build -p deploy-dash）和 deploy-agent-dev.exe
（cargo build -p deploy-agent --bin deploy-agent-dev），都经 output\ops\with-build-lock.ps1 编。

用法：
  pwsh tests\walk-all.ps1                                   对着模拟代理自带的页面（内嵌的 dashboard.html）跑
  pwsh tests\walk-all.ps1 -Vue                              对着 web-vue 的构建产物跑：本脚本起 vite preview（它把 /v1 代理到模拟代理），跑完停掉。
                                                            先在 web-vue 里 npm.cmd run build
  pwsh tests\walk-all.ps1 -PageUrl http://127.0.0.1:4173    页面从别处打开（自己起的预览服务）
  pwsh tests\walk-all.ps1 -Rounds main,plantui -Out <目录>         只跑其中几轮（逗号分开）

结果在 -Out：每个场景一份 <场景>.log（走查输出）和 <场景>.reqlog.jsonl（请求记录），shots\<轮>\ 里是截图，
dom\<轮>\ 里是场景让存的页面结构（文本），另有 summary.txt。
每个场景还有 <场景>.netlog.jsonl（页面发出的全部请求，核对 SC-1）和 <场景>.storage.json（走完时浏览器存储里的键、密钥有没有落进去，
核对 SC-8），都是 web-walk.js 记的，不含查询串、请求体和存储里的值。
全部通过退出码 0，有不符的退出码 1，环境没备好退出码 2。

只动自己起的进程：模拟代理按「程序就是 -ExeDir 里那个、命令行带这个 -Root（或 -Root2、-Root3）」来认，浏览器按「命令行带本次的资料夹」来认。
同一台机器上别的代理和浏览器不碰。
#>
param(
    [int]$Port = 18691,
    [int]$CdpPort = 19333,
    [string]$Root = (Join-Path $PSScriptRoot '..\target\test-run\mock'),
    # collab 一轮另起的两个模拟代理（另外两台服务器）的端口和根目录。几个根目录的路径不能一个包着另一个：
    # 认自己起的代理、mock-root.ps1 判断根目录有没有代理开着，都是看命令行里有没有这段路径
    [int]$Port2 = 18692,
    [string]$Root2 = (Join-Path $PSScriptRoot '..\target\test-run\collab-b'),
    [int]$Port3 = 18693,
    [string]$Root3 = (Join-Path $PSScriptRoot '..\target\test-run\collab-c'),
    [string]$ExeDir = (Join-Path $PSScriptRoot '..\target\debug'),
    [string]$Out = (Join-Path $PSScriptRoot '..\target\test-run\walk-out'),
    # 页面从哪里打开。缺省是模拟代理自己
    [string]$PageUrl = '',
    # 页面换成 web-vue 的构建产物（web-vue\dist）：起 vite preview 托管它，页面地址指过去
    [switch]$Vue,
    [int]$VuePort = 14173,
    # 跑哪几轮，逗号分开；不写就跑 walk-plan.json 里的全部
    [string[]]$Rounds = @(),
    # 浏览器程序。缺省找 Chrome，没有就找 Edge
    [string]$Browser = ''
)
$ErrorActionPreference = 'Stop'
$oldEncoding = [Console]::OutputEncoding
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$Root = [IO.Path]::GetFullPath($Root)
$Root2 = [IO.Path]::GetFullPath($Root2)
$Root3 = [IO.Path]::GetFullPath($Root3)
$ExeDir = [IO.Path]::GetFullPath($ExeDir)
$Out = [IO.Path]::GetFullPath($Out)
$runBase = Split-Path -Parent $Root
$agentExe = Join-Path $ExeDir 'deploy-dash-agent.exe'
$devExe = Join-Path $ExeDir 'deploy-agent-dev.exe'
$agentUrl = "http://127.0.0.1:$Port"
# collab 一轮另起的两台，Tag 只用在输出和日志文件名里
$peers = @(
    @{ Tag = 'B'; Port = $Port2; Root = $Root2 },
    @{ Tag = 'C'; Port = $Port3; Root = $Root3 }
)
if (-not $PageUrl) { $PageUrl = $agentUrl }
$PageUrl = $PageUrl.TrimEnd('/')
$scenarios = (Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'walk-plan.json') -Encoding utf8 | ConvertFrom-Json -AsHashtable).rounds
$vueDir = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\web-vue'))
$vueProc = $null
if ($Vue) { $PageUrl = "http://127.0.0.1:$VuePort" }
# 用 pwsh -File 调用时数组参数会变成一个带逗号的字符串，这里拆开
$Rounds = @($Rounds | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
# storage 一轮要在两份场景之间换代理，由 storage-compat.ps1 跑，这里不跑
if ($Rounds.Count -eq 0) { $Rounds = @($scenarios.Keys | Where-Object { $_ -ne 'storage' }) }
if ($Rounds -contains 'storage') {
    Write-Output 'storage 一轮要在两份场景之间换代理，用 tests\storage-compat.ps1 跑'
    [Console]::OutputEncoding = $oldEncoding
    exit 2
}
$unknown = @($Rounds | Where-Object { -not $scenarios.ContainsKey($_) })
if ($unknown.Count -gt 0) {
    Write-Output "不认识的轮：$($unknown -join '、')。可以写 $(@($scenarios.Keys) -join '、')"
    [Console]::OutputEncoding = $oldEncoding
    exit 2
}

# 跑到一半发现环境不对：抛出去，由最外层接住、停掉自己起的进程后以退出码 2 结束
$envError = ''
function Fail-Env([string]$msg) { throw "ENV:$msg" }
function Exit-Early([string]$msg) { Write-Output "环境没备好：$msg"; [Console]::OutputEncoding = $oldEncoding; exit 2 }

$allRoots = @($Root, $Root2, $Root3)
for ($i = 0; $i -lt $allRoots.Count; $i++) {
    for ($j = 0; $j -lt $allRoots.Count; $j++) {
        if ($i -ne $j -and $allRoots[$i].IndexOf($allRoots[$j], [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            Exit-Early "-Root、-Root2、-Root3 的路径不能一个包着另一个（$($allRoots[$i]) 带着 $($allRoots[$j])）"
        }
    }
}
if (-not (Test-Path -LiteralPath $agentExe)) {
    Exit-Early "缺代理程序 $agentExe。先经 output\ops\with-build-lock.ps1 编 deploy-dash（编法见 tools\deploy-dash\Cargo.toml 开头的说明）"
}
# walk-embedded.ps1 临时把新页面嵌进代理时会在这里留一个标记，编回旧页面以后删掉。标记还在说明没编回去
if (Test-Path -LiteralPath (Join-Path $ExeDir 'EMBEDS-VUE.txt')) {
    Exit-Early "$ExeDir 里的代理嵌的是 web-vue 的新页面（见该目录下的 EMBEDS-VUE.txt）。先编回旧页面；要跑新页面用 walk-embedded.ps1 或 -Vue"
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

# 命令行里带不带这次用的某个根目录
function Test-OurRoot([string]$cmd) {
    foreach ($r in $allRoots) { if ($cmd.IndexOf($r, [StringComparison]::OrdinalIgnoreCase) -ge 0) { return $true } }
    return $false
}
function Get-OurAgents {
    @(Get-CimInstance Win32_Process -Filter "Name='deploy-dash-agent.exe' OR Name='deploy-agent-dev.exe'" | Where-Object {
        $_.ExecutablePath -and (@($agentExe, $devExe) -icontains [IO.Path]::GetFullPath($_.ExecutablePath)) -and
        (Test-OurRoot ([string]$_.CommandLine))
    })
}
function Stop-OurAgents {
    $procs = Get-OurAgents
    foreach ($p in $procs) { Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue }
    if ($procs.Count -gt 0) { Start-Sleep -Milliseconds 800 }
}
function Stop-OurBrowser([string]$profileDir) {
    $name = [IO.Path]::GetFileName($Browser)
    Get-CimInstance Win32_Process -Filter "Name='$name'" |
        Where-Object { ([string]$_.CommandLine).IndexOf($profileDir, [StringComparison]::OrdinalIgnoreCase) -ge 0 } |
        ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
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

New-Item -ItemType Directory -Force -Path $Out | Out-Null
if ($Vue) {
    $viteJs = Join-Path $vueDir 'node_modules\vite\bin\vite.js'
    if (-not (Test-Path -LiteralPath (Join-Path $vueDir 'dist\index.html'))) { Exit-Early "没有 $vueDir\dist\index.html。先在 web-vue 里 npm.cmd run build" }
    if (-not (Test-Path -LiteralPath $viteJs)) { Exit-Early "没有 $viteJs。先在 web-vue 里 npm.cmd ci" }
    if (Test-Listening $VuePort) { Exit-Early "端口 $VuePort 被别的程序占着，用 -VuePort 换一个" }
    # vite.config.ts 从 AGENT_URL 读「/v1 代理到哪里」
    $env:AGENT_URL = $agentUrl
    $vueProc = Start-Process -FilePath (Get-Command node).Source -WorkingDirectory $vueDir -WindowStyle Hidden -PassThru `
        -ArgumentList @("`"$viteJs`"", 'preview', '--host', '127.0.0.1', '--port', "$VuePort", '--strictPort') `
        -RedirectStandardOutput (Join-Path $Out 'vite-preview.log') -RedirectStandardError (Join-Path $Out 'vite-preview.log.stderr')
    if (-not (Wait-Http "$PageUrl/" 30)) {
        Stop-Process -Id $vueProc.Id -Force -ErrorAction SilentlyContinue
        Exit-Early "vite preview 30 秒内没有应答，看 $Out\vite-preview.log"
    }
}
$summary = [System.Collections.Generic.List[string]]::new()
$anyFail = $false
$pageSha = ''

try {
    foreach ($round in $Rounds) {
        Write-Output "===== 第 $round 轮 ====="
        # 1. 备模拟环境：先停我们自己的模拟代理，再重置根目录（开升级），清空任务记录和守护的记录
        Stop-OurAgents
        if (Test-Listening $Port) { Fail-Env "端口 $Port 被别的程序占着，用 -Port 换一个" }
        if (Test-Listening $CdpPort) { Fail-Env "调试端口 $CdpPort 被别的程序占着，用 -CdpPort 换一个" }
        & (Join-Path $PSScriptRoot 'mock-root.ps1') -Root $Root -ExeDir $ExeDir -UpgradeKey -Reset | ForEach-Object { Write-Output "  mock-root> $_" }
        $roots = @($Root)
        if ($round -eq 'collab') {
            # 另外两台的根目录也照样备一遍
            foreach ($peer in $peers) {
                if (Test-Listening $peer.Port) { Fail-Env "端口 $($peer.Port) 被别的程序占着，用 -Port2、-Port3 换" }
                & (Join-Path $PSScriptRoot 'mock-root.ps1') -Root $peer.Root -ExeDir $ExeDir -UpgradeKey -Reset | ForEach-Object { Write-Output "  mock-root-$($peer.Tag)> $_" }
                $roots += $peer.Root
            }
        }
        # 代理起来时读回根目录里留下的任务：任务记录页的整张列表（表格的列宽跟着最宽的那一格走）、「任务」日志里放回的输出、
        # 面板日志里「读回几个任务」那一句，都随前面跑过什么而变，同一个页面跑两遍也对不上。所以每一轮都从没有任务记录开始。
        # watchdog.json 里守护最近几次重启记的是任务号，任务清了它也得清（场景拿「上一次重启的任务号」和新任务比大小）；
        # 文件不在时代理照 agent.toml 的缺省起来：开着、没有暂停、没有记录。
        # collab.json 是这个站点的协同组定义（walk-collab.json 下发时写），留着的话下一轮一进协同页就是「已建组」，也得清
        foreach ($r in $roots) {
            foreach ($rel in 'run\gui\jobs', 'run\gui\watchdog.json', 'run\gui\collab.json') {
                $p = Join-Path $r $rel
                if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Recurse -Force }
            }
        }

        # 2. 起模拟代理，切到「服务都在跑」
        $agentLog = Join-Path $Out "agent-$round.log"
        $exe = $agentExe
        if ($round -eq 'watchdog') {
            if (-not (Test-Path -LiteralPath $devExe)) { Fail-Env "缺 $devExe（守护场景要用它注入故障）。先编：cargo build -p deploy-agent --bin deploy-agent-dev" }
            $exe = $devExe
        }
        $null = Start-Process -FilePath $exe -ArgumentList @('--root', "`"$Root`"", '--listen', "127.0.0.1:$Port", '--mock') `
            -WindowStyle Hidden -PassThru -RedirectStandardOutput $agentLog -RedirectStandardError "$agentLog.stderr"
        if (-not (Wait-Http "$agentUrl/v1/ping" 30)) { Fail-Env "模拟代理 30 秒内没有应答，看 $agentLog" }
        $tokFile = Join-Path $Root 'run\gui\agent.token'
        if (-not (Test-Path -LiteralPath $tokFile)) { Fail-Env "模拟代理起来了，但没有令牌文件 $tokFile" }
        $tok = (Get-Content -Raw -LiteralPath $tokFile).Trim()
        $fx = Invoke-WebRequest -Method POST -Uri "$agentUrl/v1/debug/fixture" -Headers @{ Authorization = "Bearer $tok" } `
            -Body '{"fixture":"running_healthy"}' -ContentType 'application/json' -UseBasicParsing -SkipHttpErrorCheck -TimeoutSec 15
        if ([int]$fx.StatusCode -ne 200) { Fail-Env "切到 running_healthy 没成（HTTP $([int]$fx.StatusCode)）" }
        if ($round -eq 'collab') {
            # 另外两台：同一个程序，各用自己的根目录和端口，同样切到「服务都在跑」
            foreach ($peer in $peers) {
                $peerUrl = "http://127.0.0.1:$($peer.Port)"
                $peerLog = Join-Path $Out "agent-$round-$($peer.Tag).log"
                $null = Start-Process -FilePath $agentExe -ArgumentList @('--root', "`"$($peer.Root)`"", '--listen', "127.0.0.1:$($peer.Port)", '--mock') `
                    -WindowStyle Hidden -PassThru -RedirectStandardOutput $peerLog -RedirectStandardError "$peerLog.stderr"
                if (-not (Wait-Http "$peerUrl/v1/ping" 30)) { Fail-Env "$($peer.Tag) 台的模拟代理 30 秒内没有应答，看 $peerLog" }
                $peerTokFile = Join-Path $peer.Root 'run\gui\agent.token'
                if (-not (Test-Path -LiteralPath $peerTokFile)) { Fail-Env "$($peer.Tag) 台的模拟代理起来了，但没有令牌文件 $peerTokFile" }
                $peerTok = (Get-Content -Raw -LiteralPath $peerTokFile).Trim()
                $peerFx = Invoke-WebRequest -Method POST -Uri "$peerUrl/v1/debug/fixture" -Headers @{ Authorization = "Bearer $peerTok" } `
                    -Body '{"fixture":"running_healthy"}' -ContentType 'application/json' -UseBasicParsing -SkipHttpErrorCheck -TimeoutSec 15
                if ([int]$peerFx.StatusCode -ne 200) { Fail-Env "$($peer.Tag) 台切到 running_healthy 没成（HTTP $([int]$peerFx.StatusCode)）" }
            }
        }
        if (-not (Wait-Http "$PageUrl/" 15)) { Fail-Env "页面 $PageUrl/ 打不开" }
        if (-not $pageSha) {
            $page = Invoke-WebRequest -Uri "$PageUrl/" -UseBasicParsing -TimeoutSec 15
            $bytes = [Text.Encoding]::UTF8.GetBytes([string]$page.Content)
            $pageSha = [BitConverter]::ToString([Security.Cryptography.SHA256]::HashData($bytes)).Replace('-', '').ToLowerInvariant().Substring(0, 16)
        }

        # 3. 起无头浏览器，用新的资料夹（第一步要看到令牌框）
        $profileDir = Join-Path $Out "profile-$round"
        if (Test-Path -LiteralPath $profileDir) { Remove-Item -LiteralPath $profileDir -Recurse -Force }
        $null = Start-Process -FilePath $Browser -PassThru -ArgumentList @(
            '--headless=new', "--remote-debugging-port=$CdpPort", "--user-data-dir=`"$profileDir`"",
            '--no-first-run', '--no-default-browser-check', '--disable-gpu', '--window-size=1440,900', 'about:blank')
        if (-not (Wait-Http "http://127.0.0.1:$CdpPort/json/version" 30)) { Fail-Env "浏览器的调试端口 $CdpPort 30 秒内没有应答" }

        # 4. 跑这一轮的场景
        try {
            foreach ($scenario in $scenarios[$round]) {
                $name = [IO.Path]::GetFileNameWithoutExtension($scenario)
                $walkArgs = @(
                    (Join-Path $PSScriptRoot 'web-walk.js'), "$CdpPort", (Join-Path $PSScriptRoot $scenario),
                    '--run', $runBase, '--mock-root', $Root, '--agent-port', "$Port",
                    '--shots', (Join-Path $Out "shots\$round"),
                    '--dom', (Join-Path $Out "dom\$round"),
                    '--reqlog', (Join-Path $Out "$name.reqlog.jsonl"),
                    '--netlog', (Join-Path $Out "$name.netlog.jsonl"),
                    '--storage', (Join-Path $Out "$name.storage.json"))
                if ($PageUrl -ne $agentUrl) { $walkArgs += @('--var', "AGENT_URL=$PageUrl") }
                # 场景里用 ${AGENT2_PORT}、${AGENT3_PORT} 连另外两台
                if ($round -eq 'collab') { $walkArgs += @('--var', "AGENT2_PORT=$Port2", '--var', "AGENT3_PORT=$Port3") }
                $output = & node @walkArgs 2>&1 | ForEach-Object { "$_" }
                $code = $LASTEXITCODE
                $output | Set-Content -LiteralPath (Join-Path $Out "$name.log") -Encoding utf8
                $last = [string]($output | Where-Object { $_ -match '^== ' } | Select-Object -Last 1)
                $bad = @($output | Where-Object { $_ -match '^(FAIL |STEP-FAIL )' })
                if (-not $last) { $last = '没有跑到结尾' }
                $line = '{0,-22} {1}  (退出码 {2})' -f $scenario, $last, $code
                Write-Output "  $line"
                foreach ($b in $bad) { Write-Output ("    " + $b.Substring(0, [Math]::Min(300, $b.Length))) }
                $summary.Add($line)
                foreach ($b in $bad) { $summary.Add('    ' + $b.Substring(0, [Math]::Min(300, $b.Length))) }
                if ($code -ne 0) { $anyFail = $true }
            }
        } finally {
            Stop-OurBrowser $profileDir
        }
    }
} catch {
    $m = [string]$_.Exception.Message
    if (-not $m.StartsWith('ENV:')) { throw }
    $envError = $m.Substring(4)
    Write-Output "环境没备好：$envError"
    $summary.Add("环境没备好，中途停下：$envError")
} finally {
    Stop-OurAgents
    # 只停本次起的那个预览进程
    if ($vueProc) { Stop-Process -Id $vueProc.Id -Force -ErrorAction SilentlyContinue }
    Get-ChildItem -LiteralPath $Out -Directory -Filter 'profile-*' -ErrorAction SilentlyContinue | ForEach-Object { Stop-OurBrowser $_.FullName }
    $head = @(
        "走查结果（$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')）",
        "页面：$PageUrl/（sha256 开头 $pageSha）；模拟代理：$agentUrl",
        "轮：$($Rounds -join '、')",
        ''
    )
    ($head + $summary) | Set-Content -LiteralPath (Join-Path $Out 'summary.txt') -Encoding utf8
    [Console]::OutputEncoding = $oldEncoding
}

Write-Output "结果在 $Out\summary.txt"
if ($envError) { exit 2 }
if ($anyFail) { exit 1 }
exit 0
