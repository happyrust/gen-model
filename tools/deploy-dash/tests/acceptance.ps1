# 部署面板全功能验收总控（gen-model #173，规格 specs/049-deploy-dash-acceptance/spec.md）：
# 按 acceptance-matrix.json 排好的子套件，在沙箱目录和 18600..18699 的高位端口上一个个跑完，
# 写 acceptance-summary.json / acceptance-summary.md，用一个退出码说成败。
#
#   fast          静态与纯逻辑：拼装一致性、网页单测、ps1 语法、本总控自查、stack 脚本契约、cargo test（和 CI deploy-dash-checks 同层）
#   full          再编三个 exe，跑 mock 代理接口、上传验签、升级端到端、无头浏览器走查、桌面三种自检
#   real-sandbox  再跑 --real --selftest（要 -RealWorkDir 指向带真实工程数据的桌面工作目录）
#
# 用法：
#   pwsh tests\acceptance.ps1 -Mode fast
#   pwsh tests\acceptance.ps1 -Mode full -BuildLock D:\work\plant-code\old\gen-model\output\ops\with-build-lock.ps1
#   pwsh tests\acceptance.ps1 -Mode full -Only web-walk -SkipBuild
#
# 退出码：0 计划内子套件全过且基线没有失败项；1 有失败、前置条件缺失或没跑完；2 参数或矩阵有错。
# 不杀不是自己起的进程：测试端口被占时，用到它的子套件记 blocked 并写明端口。
# 自己起的进程都放进一个 Job Object（关句柄即杀整棵树），finally 里收干净。
param(
    [ValidateSet('fast', 'full', 'real-sandbox')]
    [string]$Mode = 'full',
    [string]$OutDir = '',
    # output\ops\with-build-lock.ps1 的路径；给了就经它跑 cargo（本机必须），不给就直接跑（CI）
    [string]$BuildLock = '',
    [int]$Jobs = 2,
    [switch]$Offline,
    [switch]$SkipBuild,
    [string[]]$Only = @(),
    [switch]$StrictCoverage,
    [string]$BrowserExe = '',
    [string]$ExeDir = '',
    [string]$RealWorkDir = '',
    # 单个子套件（cargo 以外）最长跑多久
    [int]$SuiteTimeoutMinutes = 20
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'acceptance-lib.ps1')

$dashDir = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$repoDir = [IO.Path]::GetFullPath((Join-Path $dashDir '..\..'))
$manifest = Join-Path $dashDir 'Cargo.toml'
if (-not $ExeDir) { $ExeDir = Join-Path $dashDir 'target\debug' }
$Only = @($Only | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })

$matrix = Read-AcceptanceMatrix (Join-Path $PSScriptRoot 'acceptance-matrix.json')
$problems = @(Test-AcceptanceMatrix $matrix)
if ($problems.Count) {
    Write-Host '验收矩阵有错，不跑：'
    $problems | ForEach-Object { Write-Host "  - $_" }
    exit 2
}
try { $plan = @(Get-AcceptancePlan $matrix $Mode $Only) } catch { Write-Host $_.Exception.Message; exit 2 }
if ($BuildLock -and -not (Test-Path -LiteralPath $BuildLock)) { Write-Host "找不到编译锁脚本：$BuildLock"; exit 2 }

$started = Get-Date
if (-not $OutDir) { $OutDir = Join-Path $dashDir ('target\acceptance\' + $started.ToString('yyyyMMdd-HHmmss')) }
$OutDir = [IO.Path]::GetFullPath($OutDir)
$logDir = Join-Path $OutDir 'logs'
$sandbox = Join-Path $OutDir 'sandbox'
$shots = Join-Path $OutDir 'shots'
foreach ($d in $OutDir, $logDir, $sandbox, $shots) { [void](New-Item -ItemType Directory -Force -Path $d) }

$ports = @{ agent = 18691; cdp = 18695; upA = 18681; upB = 18682; deskB = 18601; deskC = 18602; deskNobody = 18609 }
# 子套件要用的端口（开跑前探一次，被占就 blocked）
$suitePorts = @{
    'mock-webcheck'          = @($ports.agent)
    'mock-upload'            = @($ports.agent)
    'web-walk'               = @($ports.agent, $ports.cdp)
    'upgrade-e2e'            = @($ports.upA, $ports.upB)
    'desktop-selftest-agent' = @($ports.deskB)
    'desktop-selftest-fleet' = @($ports.deskB, $ports.deskC, $ports.deskNobody)
}
# 要编译产物的子套件
$needsExe = @{
    'mock-webcheck'          = @('deploy-dash-agent.exe')
    'mock-upload'            = @('deploy-dash-agent.exe')
    'web-walk'               = @('deploy-dash-agent.exe', 'deploy-agent-dev.exe')
    'upgrade-e2e'            = @('deploy-dash-agent.exe', 'deploy-dash.exe')
    'desktop-selftest'       = @('deploy-dash.exe')
    'desktop-selftest-agent' = @('deploy-dash.exe', 'deploy-dash-agent.exe')
    'desktop-selftest-fleet' = @('deploy-dash.exe', 'deploy-dash-agent.exe')
    'real-sandbox'           = @('deploy-dash.exe')
}

# ---------------- Job Object：自己起的进程连同子孙一起收 ----------------
if (-not ('AccJob' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class AccJob {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern IntPtr CreateJobObject(IntPtr attrs, string name);
    [DllImport("kernel32.dll")] static extern bool SetInformationJobObject(IntPtr job, int cls, IntPtr info, uint len);
    [DllImport("kernel32.dll")] static extern bool AssignProcessToJobObject(IntPtr job, IntPtr proc);
    [DllImport("kernel32.dll")] public static extern bool CloseHandle(IntPtr h);
    [StructLayout(LayoutKind.Sequential)] struct Basic { public long A; public long B; public uint LimitFlags; public UIntPtr C; public UIntPtr D; public uint E; public UIntPtr F; public uint G; public uint H; }
    [StructLayout(LayoutKind.Sequential)] struct Io { public ulong A, B, C, D, E, F; }
    [StructLayout(LayoutKind.Sequential)] struct Ext { public Basic B; public Io I; public UIntPtr P1, P2, P3, P4; }
    public static IntPtr Create() {
        IntPtr h = CreateJobObject(IntPtr.Zero, null);
        Ext e = new Ext();
        e.B.LimitFlags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        int len = Marshal.SizeOf(typeof(Ext));
        IntPtr p = Marshal.AllocHGlobal(len);
        try { Marshal.StructureToPtr(e, p, false); SetInformationJobObject(h, 9, p, (uint)len); } finally { Marshal.FreeHGlobal(p); }
        return h;
    }
    public static bool Assign(IntPtr job, IntPtr proc) { return AssignProcessToJobObject(job, proc); }
}
'@
}
$script:job = [AccJob]::Create()
$script:mine = New-Object System.Collections.Generic.List[System.Diagnostics.Process]

function Quote-Arg([string]$a) { if ($a -match '[\s"]') { '"' + ($a -replace '"', '\"') + '"' } else { $a } }

# 起一个进程，输出落到 $Log（stderr 落到 $Log.stderr），放进 Job。
function Start-Mine([string]$File, [string[]]$ArgList, [string]$Log, [string]$WorkDir = $dashDir) {
    $sp = @{ FilePath = $File; PassThru = $true; NoNewWindow = $true; WorkingDirectory = $WorkDir; RedirectStandardOutput = $Log; RedirectStandardError = "$Log.stderr" }
    if ($ArgList.Count) { $sp.ArgumentList = (@($ArgList | ForEach-Object { Quote-Arg $_ }) -join ' ') }
    $p = Start-Process @sp
    [void]$p.Handle
    [void][AccJob]::Assign($script:job, $p.Handle)
    $script:mine.Add($p)
    $p
}

function Stop-Mine($p) {
    if ($p -and -not $p.HasExited) { & taskkill.exe /T /F /PID $p.Id *> $null }
}

# 跑到结束（或超时），回退出码；超时杀掉整棵树、回 -1。
function Invoke-Mine([string]$File, [string[]]$ArgList, [string]$Log, [int]$TimeoutMinutes = $SuiteTimeoutMinutes, [string]$WorkDir = $dashDir) {
    $p = Start-Mine $File $ArgList $Log $WorkDir
    $ms = if ($TimeoutMinutes -gt 0) { $TimeoutMinutes * 60000 } else { -1 }
    if (-not $p.WaitForExit($ms)) {
        Stop-Mine $p
        Add-Content -LiteralPath "$Log.stderr" -Value "[acceptance] 超过 $TimeoutMinutes 分钟，已结束进程树"
        return -1
    }
    $p.WaitForExit()
    [int]$p.ExitCode
}

function Invoke-Pwsh([string]$Script, [string[]]$ArgList, [string]$Log, [int]$TimeoutMinutes = $SuiteTimeoutMinutes) {
    Invoke-Mine 'pwsh' (@('-NoProfile', '-File', $Script) + $ArgList) $Log $TimeoutMinutes
}

function Test-PortFree([int]$Port) {
    $l = $null
    try { $l = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, $Port); $l.Start(); $true } catch { $false } finally { if ($l) { $l.Stop() } }
}

function Wait-Ping([int]$Port, [int]$Secs = 30) {
    $deadline = (Get-Date).AddSeconds($Secs)
    while ((Get-Date) -lt $deadline) {
        try { if ((Invoke-WebRequest -Uri "http://127.0.0.1:$Port/v1/ping" -UseBasicParsing -TimeoutSec 2).StatusCode -eq 200) { return $true } } catch {}
        Start-Sleep -Milliseconds 300
    }
    $false
}

function Start-MockAgent([string]$Exe, [string]$Root, [int]$Port, [string]$Log, [string[]]$Extra = @()) {
    $p = Start-Mine (Join-Path $ExeDir $Exe) (@('--root', $Root, '--listen', "127.0.0.1:$Port", '--mock') + $Extra) $Log
    if (-not (Wait-Ping $Port)) { Stop-Mine $p; throw "mock 代理没起来（$Exe，端口 $Port），看 $Log" }
    $p
}

function Find-Browser {
    if ($BrowserExe) { if (Test-Path -LiteralPath $BrowserExe) { return $BrowserExe } else { return $null } }
    $cands = @(
        "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe",
        "$env:ProgramFiles\Microsoft\Edge\Application\msedge.exe",
        "$env:ProgramFiles\Google\Chrome\Application\chrome.exe",
        "${env:ProgramFiles(x86)}\Google\Chrome\Application\chrome.exe",
        "$env:LOCALAPPDATA\Google\Chrome\Application\chrome.exe"
    )
    $cands | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
}

function Invoke-Cargo([string]$Name, [string[]]$CargoArgs) {
    $log = Join-Path $logDir "$Name.log"
    $all = @($CargoArgs) + @('--locked', '--manifest-path', $manifest)
    if ($Offline) { $all += '--offline' }
    $env:RUSTUP_TOOLCHAIN = 'stable'
    # cargo 要在仓库目录树之外起：仓库 .cargo\config.toml 里的 -Z threads=8 只有 nightly 认
    $outside = Split-Path $repoDir -Parent
    if ($BuildLock) {
        Invoke-Mine 'pwsh' @('-NoProfile', '-File', $BuildLock, '-Who', 'deploy-dash-acceptance', '-WorkDir', $outside, '-Log', $log, '-CargoArgs', ($all -join ','), '-Jobs', "$Jobs") "$log.lock" 0 $outside
    } else {
        Invoke-Mine 'cargo' $all $log 0 $outside
    }
}

# ---------------- 子套件 ----------------
$results = @{}
function Set-Result([string]$Id, [string]$Status, $Code, [double]$Secs, [string]$Log, [string]$Detail) {
    $results[$Id] = [pscustomobject]@{ status = $Status; exit_code = $Code; elapsed_secs = [math]::Round($Secs, 1); log = $Log; detail = $Detail }
    Write-Host ("[{0}] {1}{2}" -f $Status.ToUpper(), $Id, $(if ($Detail) { "  — $Detail" } else { '' }))
}

# 跑一组命令（每个返回退出码），全 0 才 passed
function Invoke-Steps([string]$Id, [scriptblock]$Body) {
    $t0 = Get-Date
    $log = Join-Path $logDir "$Id.log"
    try {
        $out = & $Body $log
        $codes = @($out | Where-Object { $_ -is [int] })
        $bad = @($codes | Where-Object { $_ -ne 0 })
        $code = if ($bad.Count) { $bad[0] } else { 0 }
        Set-Result $Id $(if ($bad.Count) { 'failed' } else { 'passed' }) $code ((Get-Date) - $t0).TotalSeconds $log $(if ($bad.Count) { "退出码 $($codes -join ',')" } else { '' })
    } catch {
        Set-Result $Id 'failed' $null ((Get-Date) - $t0).TotalSeconds $log ("异常：" + $_.Exception.Message)
    }
}

$tests = Join-Path $dashDir 'tests'
$bodies = [ordered]@{
    'web-build-check' = {
        param($log)
        Invoke-Mine 'node' @((Join-Path $dashDir 'web\build\build.js'), '--check') $log
        Invoke-Mine 'node' @('--check', (Join-Path $tests 'web-walk.js')) "$log.walk"
    }
    'web-unit' = { param($log) Invoke-Mine 'node' @((Join-Path $tests 'web-unit.js')) $log }
    'ps-syntax' = {
        param($log)
        $errs = foreach ($f in Get-ChildItem -LiteralPath $tests -Recurse -Filter '*.ps1' -File) {
            $tk = $null; $e = $null
            [void][System.Management.Automation.Language.Parser]::ParseFile($f.FullName, [ref]$tk, [ref]$e)
            foreach ($x in @($e)) { "$($f.Name):$($x.Extent.StartLineNumber) $($x.Message)" }
        }
        @($errs) | Set-Content -LiteralPath $log -Encoding utf8
        if (@($errs).Count) { 1 } else { 0 }
    }
    'acceptance-selftest' = { param($log) Invoke-Pwsh (Join-Path $tests 'acceptance-selftest.ps1') @() $log }
    'stack-tests' = {
        param($log)
        $st = Join-Path $repoDir 'scripts\stack\tests\Run-StackTests.ps1'
        Invoke-Pwsh $st @() $log
        Invoke-Mine 'powershell' @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $st) "$log.ps51"
    }
    # --no-fail-fast：一个测试二进制失败不挡后面的，一次看全
    'cargo-test' = { param($log) Invoke-Cargo 'cargo-test' @('test', '--workspace', '--no-fail-fast') }
    'cargo-build' = {
        param($log)
        # 桌面界面在 gui 特性后面（缺省不编）；不带它的 deploy-dash.exe 跑 --selftest 只会说「未启用桌面 GUI 特性」
        Invoke-Cargo 'cargo-build-dash' @('build', '-p', 'deploy-dash', '--bin', 'deploy-dash', '--features', 'gui')
        Invoke-Cargo 'cargo-build-headless' @('build', '-p', 'deploy-dash', '--bin', 'deploy-dash-agent', '--features', 'headless-agent')
        Invoke-Cargo 'cargo-build-dev' @('build', '-p', 'deploy-agent', '--bin', 'deploy-agent-dev')
    }
    'mock-webcheck' = {
        param($log)
        $root = Join-Path $sandbox 'webcheck\mock'
        Invoke-Pwsh (Join-Path $tests 'mock-root.ps1') @('-Root', $root, '-ExeDir', $ExeDir, '-Reset') "$log.mock-root"
        $a = Start-MockAgent 'deploy-dash-agent.exe' $root $ports.agent "$log.agent"
        try {
            Invoke-Pwsh (Join-Path $tests 'webcheck.ps1') @('-Port', "$($ports.agent)", '-Root', $root) $log
            Invoke-Pwsh (Join-Path $tests 'webcheck-running.ps1') @('-Port', "$($ports.agent)", '-Root', $root) "$log.running"
        } finally { Stop-Mine $a }
    }
    'mock-upload' = {
        param($log)
        $root = Join-Path $sandbox 'upload\mock'
        Invoke-Pwsh (Join-Path $tests 'mock-root.ps1') @('-Root', $root, '-ExeDir', $ExeDir, '-Reset', '-UpgradeKey') "$log.mock-root"
        $a = Start-MockAgent 'deploy-dash-agent.exe' $root $ports.agent "$log.agent"
        try { Invoke-Pwsh (Join-Path $tests 'upload-check.ps1') @('-Port', "$($ports.agent)", '-Root', $root) $log } finally { Stop-Mine $a }
    }
    'upgrade-e2e' = {
        param($log)
        Invoke-Pwsh (Join-Path $tests 'upgrade-e2e.ps1') @('-Root', (Join-Path $sandbox 'up-e2e'), '-ExeDir', $ExeDir, '-PortA', "$($ports.upA)", '-PortB', "$($ports.upB)", '-Scene', 'suite') $log
    }
    'web-walk' = {
        param($log)
        $browser = Find-Browser
        $run = Join-Path $sandbox 'walk'
        $prof = Join-Path $sandbox 'browser-profile'
        $b = Start-Mine $browser @('--headless=new', "--remote-debugging-port=$($ports.cdp)", "--user-data-dir=$prof", '--no-first-run', '--no-default-browser-check', '--disable-sync', '--disable-extensions', '--disable-gpu', 'about:blank') "$log.browser"
        try {
            $deadline = (Get-Date).AddSeconds(30)
            while (-not (Test-NetConnectionQuiet $ports.cdp) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 300 }
            # 每一组用一个刚备好的 mock 根和一台新起的代理；walk2 接着 walk 的页面往下走（不重新打开），两份放同一组。
            # walk-watchdog 要注入「起不来」，只有 deploy-agent-dev 认
            foreach ($g in @(
                    @{ files = @('walk.json', 'walk2.json'); exe = 'deploy-agent-dev.exe'; extra = @('--fixture', 'running_healthy') },
                    @{ files = @('walk-plantui.json'); exe = 'deploy-agent-dev.exe'; extra = @('--fixture', 'running_healthy') },
                    @{ files = @('walk-watchdog.json'); exe = 'deploy-agent-dev.exe'; extra = @() })) {
                $group = [IO.Path]::GetFileNameWithoutExtension($g.files[0])
                $root = Join-Path $run 'mock'
                Invoke-Pwsh (Join-Path $tests 'mock-root.ps1') @('-Root', $root, '-ExeDir', $ExeDir, '-Reset', '-UpgradeKey') "$log.$group.mock-root"
                $a = Start-MockAgent $g.exe $root $ports.agent "$log.$group.agent" $g.extra
                try {
                    foreach ($f in $g.files) {
                        $name = [IO.Path]::GetFileNameWithoutExtension($f)
                        Invoke-Mine 'node' @((Join-Path $tests 'web-walk.js'), "$($ports.cdp)", (Join-Path $tests $f), '--run', $run, '--shots', (Join-Path $shots $name), '--agent-port', "$($ports.agent)", '--mock-root', $root) "$log.$name"
                    }
                } finally { Stop-Mine $a }
            }
        } finally { Stop-Mine $b }
    }
    'desktop-selftest' = {
        param($log)
        Invoke-Mine (Join-Path $ExeDir 'deploy-dash.exe') @('--selftest', '--work-dir', (Join-Path $sandbox 'desk-local'), '--shots-dir', (Join-Path $shots 'desk-local')) $log
    }
    'desktop-selftest-agent' = {
        param($log)
        Invoke-Mine (Join-Path $ExeDir 'deploy-dash.exe') @('--selftest', '--selftest-via-agent', '--work-dir', (Join-Path $sandbox 'desk-agent'), '--shots-dir', (Join-Path $shots 'desk-agent')) $log
    }
    'desktop-selftest-fleet' = {
        param($log)
        Invoke-Mine (Join-Path $ExeDir 'deploy-dash.exe') @('--selftest', '--selftest-fleet', '--work-dir', (Join-Path $sandbox 'desk-fleet'), '--shots-dir', (Join-Path $shots 'desk-fleet')) $log
    }
    'real-sandbox' = {
        param($log)
        Invoke-Mine (Join-Path $ExeDir 'deploy-dash.exe') @('--real', '--selftest', '--work-dir', $RealWorkDir, '--shots-dir', (Join-Path $shots 'real')) $log 60
    }
}

function Test-NetConnectionQuiet([int]$Port) {
    $c = [Net.Sockets.TcpClient]::new()
    try { $c.Connect('127.0.0.1', $Port); $true } catch { $false } finally { $c.Dispose() }
}

# 开跑前就能判定不能跑的原因；空串是可以跑
function Get-BlockReason([string]$Id) {
    if ($Id -in @('web-build-check', 'web-unit', 'web-walk') -and -not (Get-Command node -ErrorAction SilentlyContinue)) { return '找不到 node' }
    if ($Id -eq 'stack-tests' -and -not (Test-Path -LiteralPath (Join-Path $repoDir 'scripts\stack\tests\Run-StackTests.ps1'))) { return '找不到 scripts\stack\tests\Run-StackTests.ps1' }
    if ($Id -in @('cargo-test', 'cargo-build') -and -not $SkipBuild -and -not (Get-Command cargo -ErrorAction SilentlyContinue)) { return '找不到 cargo' }
    if ($needsExe.ContainsKey($Id)) {
        if ('cargo-build' -in $plan -and $results['cargo-build'] -and $results['cargo-build'].status -ne 'passed') { return 'cargo-build 没过，没有可用的 exe' }
        $miss = @($needsExe[$Id] | Where-Object { -not (Test-Path -LiteralPath (Join-Path $ExeDir $_)) })
        if ($miss.Count) { return "缺编译产物：$($miss -join ', ')（在 $ExeDir）" }
    }
    if ($Id -eq 'web-walk' -and -not (Find-Browser)) { return '找不到无头浏览器（Edge / Chrome），用 -BrowserExe 指定' }
    if ($Id -eq 'real-sandbox' -and (-not $RealWorkDir -or -not (Test-Path -LiteralPath $RealWorkDir))) { return '没给 -RealWorkDir（带真实工程数据的桌面工作目录）' }
    if ($suitePorts.ContainsKey($Id)) {
        $busy = @($suitePorts[$Id] | Where-Object { -not (Test-PortFree $_) })
        if ($busy.Count) { return "测试端口被占：$($busy -join ', ')（不杀别人的进程，请先让出端口）" }
    }
    ''
}

Write-Host "部署面板验收：模式 $Mode，计划 $($plan.Count) 个子套件；输出 $OutDir"
try {
    foreach ($id in $plan) {
        if ($id -eq 'cargo-build' -and $SkipBuild) {
            $miss = @('deploy-dash.exe', 'deploy-dash-agent.exe', 'deploy-agent-dev.exe' | Where-Object { -not (Test-Path -LiteralPath (Join-Path $ExeDir $_)) })
            if ($miss.Count) { Set-Result $id 'blocked' $null 0 '' "-SkipBuild 但缺 $($miss -join ', ')" }
            else { Set-Result $id 'passed' 0 0 '' "-SkipBuild：沿用 $ExeDir 里现有的 exe，没有重新编译" }
            continue
        }
        $why = Get-BlockReason $id
        if ($why) { Set-Result $id 'blocked' $null 0 '' $why; continue }
        Write-Host "--- $id"
        Invoke-Steps $id $bodies[$id]
    }
} finally {
    foreach ($p in $script:mine) { Stop-Mine $p }
    [void][AccJob]::CloseHandle($script:job)
}

$summary = Get-AcceptanceSummary -Matrix $matrix -Mode $Mode -Results $results -Only $Only -StrictCoverage:$StrictCoverage `
    -StartedAt $started.ToString('o') -ElapsedSecs ([math]::Round(((Get-Date) - $started).TotalSeconds, 1))
$summary | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $OutDir 'acceptance-summary.json') -Encoding utf8
ConvertTo-AcceptanceMarkdown $summary | Set-Content -LiteralPath (Join-Path $OutDir 'acceptance-summary.md') -Encoding utf8
$c = $summary.counts
Write-Host ''
Write-Host ("== {0}：基线通过 {1} · 失败 {2} · 无自动用例 {3} · 本模式不跑 {4}；扩展登记 {5}；子套件失败 {6}" -f $summary.overall, $c.passed, $c.failed, $c.uncovered, $c.not_in_mode, $c.staged_extension, $c.suites_failed)
Write-Host "   报告：$(Join-Path $OutDir 'acceptance-summary.md')"
exit (Get-AcceptanceExitCode $summary)
