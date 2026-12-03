# 多站点全部停止（stack down -AllSites / 停止.cmd）：
# 1. Read-SitesRegistry / Get-LocalStopTargets 对站点登记表的解析与容错
# 2. Invoke-DownAllSites 的跨站点汇总、exit 6 透传、-Force 与 -WhatIf
# 3. 真实多进程（默认站点 + 中文站点），确认 停止.cmd / stack down -AllSites 停掉全部站点下的四个本地服务

function Write-TestFileBom([string]$Path, [string]$Text) {
    [void][System.IO.Directory]::CreateDirectory((Split-Path -Parent $Path))
    $utf8Bom = New-Object System.Text.UTF8Encoding -ArgumentList $true
    [System.IO.File]::WriteAllText($Path, $Text, $utf8Bom)
}

function New-DummyStackToml([string]$Path, [int]$BasePort) {
    $toml = @"
[project]
e3d_root = "e3d"
name = "Sample-$BasePort"
code = $BasePort
e3d_version = "e3d31"

[database]
exe = "bin/surreal.exe"
port = $BasePort

[backend]
exe = "bin/aios-database.exe"
port = $($BasePort + 1)
config_template = "config/DbOption.factory.toml"
resource_dir = "resource"
schema_root = "schema"

[rs_server]
exe = "bin/rs-server.exe"
port = $($BasePort + 2)
template_dir = "rs-server"

[frontend]
kind = "nginx"
exe = "bin/nginx/nginx.exe"
root = "www"
port = $($BasePort + 3)

[timeouts]
stop_sec = 2
"@
    Write-TestFile $Path $toml
}

Test 'Read-SitesRegistry：文件不存在返回空；合法中文登记表正常解析' {
    $root = New-TestDir 'reg-ok'
    $entries = @(Read-SitesRegistry $root)
    Assert-Equal 0 $entries.Count '没有 sites\sites.toml 时返回空数组'

    Write-TestFileBom (Join-Path $root 'sites\sites.toml') @'
# 站点登记表
version = 1

[[site]]
name = "工程甲"
dir = "工程甲"
created_at = '2026-12-03T10:00:00+08:00'
created_version = "0.1.0"

[[site]]
name = 'Plant B'
dir = 'Plant B'
'@
    $entries = @(Read-SitesRegistry $root)
    Assert-Equal 2 $entries.Count '读出两个站点'
    Assert-Equal '工程甲' $entries[0].Name '第一个站点名'
    Assert-Equal '工程甲' $entries[0].Dir '第一个站点目录'
    Assert-Equal 'Plant B' $entries[1].Name '第二个站点名'
    Assert-Equal 'Plant B' $entries[1].Dir '第二个站点目录'
}

Test 'Read-SitesRegistry：版本不对、路径越界或目录重复按配置错误退出码 2 拒绝' {
    $rootBadVer = New-TestDir 'reg-ver'
    Write-TestFile (Join-Path $rootBadVer 'sites\sites.toml') "version = 2`n"
    [void](Assert-StackError { Read-SitesRegistry $rootBadVer } 2 '只认 version = 1' 'version = 2 拒绝')

    $rootZeroVer = New-TestDir 'reg-ver0'
    Write-TestFile (Join-Path $rootZeroVer 'sites\sites.toml') "version = 0`n"
    [void](Assert-StackError { Read-SitesRegistry $rootZeroVer } 2 '只认 version = 1' 'version = 0 拒绝')

    $rootTrav = New-TestDir 'reg-trav'
    Write-TestFile (Join-Path $rootTrav 'sites\sites.toml') @"
version = 1
[[site]]
name = "bad"
dir = "../evil"
"@
    [void](Assert-StackError { Read-SitesRegistry $rootTrav } 2 'dir' '路径穿越拒绝')

    $rootSlash = New-TestDir 'reg-slash'
    Write-TestFile (Join-Path $rootSlash 'sites\sites.toml') @"
version = 1
[[site]]
name = "bad"
dir = 'a\b'
"@
    [void](Assert-StackError { Read-SitesRegistry $rootSlash } 2 'dir' '带反斜杠拒绝')

    $rootDup = New-TestDir 'reg-dup'
    Write-TestFile (Join-Path $rootDup 'sites\sites.toml') @"
version = 1
[[site]]
name = "A"
dir = "SiteOne"
[[site]]
name = "B"
dir = "siteone"
"@
    [void](Assert-StackError { Read-SitesRegistry $rootDup } 2 '重复' '目录不区分大小写重复拒绝')
}

Test 'Get-LocalStopTargets：收集默认站点与已配置登记站点，缺默认或缺子站点目录时跳过继续' {
    $root = New-TestDir 'targets-full'
    New-DummyStackToml (Join-Path $root 'stack.toml') 53000
    New-DummyStackToml (Join-Path $root 'sites\工程甲\stack.toml') 53100
    Write-TestFileBom (Join-Path $root 'sites\工程甲\stack.ps1') '# site script'
    [void][System.IO.Directory]::CreateDirectory((Join-Path $root 'sites\无配置'))
    Write-TestFileBom (Join-Path $root 'sites\sites.toml') @"
version = 1
[[site]]
name = "工程甲"
dir = "工程甲"
[[site]]
name = "缺目录"
dir = "missing-dir"
[[site]]
name = "无配置"
dir = "无配置"
"@
    $plan = Get-LocalStopTargets $root
    Assert-Equal 2 $plan.Targets.Count '只收集有 stack.toml 的两个站点'
    Assert-True $plan.Targets[0].IsDefault '第一个是默认站点'
    Assert-Equal (Join-Path $root 'stack.ps1') $plan.Targets[0].Script '默认站点用根目录 stack.ps1'
    Assert-Equal '工程甲' $plan.Targets[1].Name '第二个是工程甲'
    Assert-Equal (Join-Path $root 'sites\工程甲\stack.ps1') $plan.Targets[1].Script '子站点优先用自己的 stack.ps1'
    Assert-Equal 2 $plan.Skipped.Count '两个缺目录/缺配置的站点记进跳过说明'

    # 仅登记站点、没有默认 stack.toml
    $rootNoDef = New-TestDir 'targets-nodef'
    New-DummyStackToml (Join-Path $rootNoDef 'sites\工程乙\stack.toml') 53200
    Write-TestFileBom (Join-Path $rootNoDef 'sites\sites.toml') @"
version = 1
[[site]]
name = "工程乙"
dir = "工程乙"
"@
    $planNoDef = Get-LocalStopTargets $rootNoDef
    Assert-Equal 1 $planNoDef.Targets.Count '没有默认 stack.toml 也收集到登记站点'
    Assert-Equal '工程乙' $planNoDef.Targets[0].Name '站点名对得上'
    Assert-Equal (Join-Path $rootNoDef 'stack.ps1') $planNoDef.Targets[0].Script '子站点没有自己的 stack.ps1 时回落到根目录 stack.ps1'
    Assert-Match ($planNoDef.Skipped -join "`n") '默认站点' '说明跳过了未配置的默认站点'

    # 没有任何站点
    $rootEmpty = New-TestDir 'targets-empty'
    $planEmpty = Get-LocalStopTargets $rootEmpty
    Assert-Equal 0 $planEmpty.Targets.Count '空白目录返回 0 个目标'
}

Test 'Invoke-DownAllSites：透传 -WhatIf / -Force、不因单个忙或失败提前中止并汇总退出码' {
    $root = New-TestDir 'all-logic'
    New-DummyStackToml (Join-Path $root 'stack.toml') 54000
    New-DummyStackToml (Join-Path $root 'sites\站点甲\stack.toml') 54100
    New-DummyStackToml (Join-Path $root 'sites\站点乙\stack.toml') 54200
    Write-TestFileBom (Join-Path $root 'sites\sites.toml') @"
version = 1
[[site]]
name = "站点甲"
dir = "站点甲"
[[site]]
name = "站点乙"
dir = "站点乙"
"@

    $calls = New-Object System.Collections.ArrayList
    $said = New-Object System.Collections.ArrayList
    $resultsByName = @{}
    function Say([string]$Text = '', [string]$Color = '') { [void]$said.Add($Text) }
    function Invoke-SiteDownProcess($Target, [bool]$OnlyTell, [bool]$ForceBusy) {
        [void]$calls.Add([pscustomobject]@{ Name = $Target.Name; OnlyTell = $OnlyTell; Force = $ForceBusy })
        if ($resultsByName.ContainsKey($Target.Name)) { return [int]$resultsByName[$Target.Name] }
        return 0
    }

    # 1. 一个站点忙（exit 6）时仍停完其余站点，整体返回 6
    $resultsByName = @{ '默认站点' = 6; '站点甲' = 0; '站点乙' = 0 }
    $rc = Invoke-DownAllSites $root $false $false
    Assert-Equal 6 $rc '有站点忙时返回退出码 6'
    Assert-Equal 3 $calls.Count '三个站点都调到了，没有提前退出'

    # 2. 加 -Force 后向每个站点传 Force=true，全部成功返回 0
    $calls.Clear()
    $said.Clear()
    $resultsByName = @{}
    $rc = Invoke-DownAllSites $root $false $true
    Assert-Equal 0 $rc '加 -Force 全部停完返回 0'
    Assert-Equal 3 @($calls | Where-Object { $_.Force }).Count '每个站点都传了 -Force'

    # 3. 某站点失败（exit 2）时继续停下一个，整体返回非 0
    $calls.Clear()
    $resultsByName = @{ '默认站点' = 2; '站点甲' = 0; '站点乙' = 0 }
    $rc = Invoke-DownAllSites $root $false $false
    Assert-Equal 1 $rc '有站点失败（非忙）时返回 1'
    Assert-Equal 3 $calls.Count '仍然停完了其余站点'

    # 4. 某站点忙（exit 6）与另一站点失败（exit 2）同时出现：两类问题都要报出来，仍停完其余站点并返回 6
    $calls.Clear()
    $said.Clear()
    $resultsByName = @{ '默认站点' = 6; '站点甲' = 2; '站点乙' = 0 }
    $rc = Invoke-DownAllSites $root $false $false
    Assert-Equal 6 $rc '忙和失败同时出现时返回 6 以触发强停询问'
    Assert-Equal 3 $calls.Count '三个站点都调到了'
    $mixedOut = $said -join "`n"
    Assert-Match $mixedOut '默认站点' '报出了忙的站点'
    Assert-Match $mixedOut '站点甲（退出码 2）' '同时报出了失败的站点，不因忙而掩盖'

    # 5. -WhatIf 传到每个站点；遇站点检查失败返回 1
    $calls.Clear()
    $said.Clear()
    $resultsByName = @{}
    $rc = Invoke-DownAllSites $root $true $false
    Assert-Equal 0 $rc '-WhatIf 返回 0'
    Assert-Equal 3 @($calls | Where-Object { $_.OnlyTell }).Count '每个站点都传了 -WhatIf'

    $calls.Clear()
    $said.Clear()
    $resultsByName = @{ '默认站点' = 0; '站点甲' = 2; '站点乙' = 0 }
    $rc = Invoke-DownAllSites $root $true $false
    Assert-Equal 1 $rc '-WhatIf 时遇站点失败返回 1'
    Assert-Match ($said -join "`n") '站点甲（退出码 2）' '-WhatIf 报出了失败的站点'

    # 6. 没有已配置站点时返回 0 并说清楚
    $calls.Clear()
    $said.Clear()
    $emptyRoot = New-TestDir 'all-empty'
    $rc = Invoke-DownAllSites $emptyRoot $false $false
    Assert-Equal 0 $rc '没有任何已配置站点时返回 0'
    Assert-Equal 0 $calls.Count '没有调子进程'
    Assert-Match ($said -join "`n") '没有需要停止的服务' '说了没有需要停止的服务'
}

Test '真进程：停止.cmd / stack down -AllSites 停掉默认站点与面板登记站点的全部本地服务' {
    $root = New-TestDir 'live-all'
    $stackDir = $script:StackDir
    $pingSrc = Join-Path ([Environment]::GetEnvironmentVariable('SystemRoot')) 'System32\PING.EXE'
    if (-not (Test-Path -LiteralPath $pingSrc -PathType Leaf)) { Skip-Test '缺少 PING.EXE' }

    # 复制 stack.ps1 / stack.cmd / 停止.cmd 到临时安装根
    [System.IO.File]::Copy((Join-Path $stackDir 'stack.ps1'), (Join-Path $root 'stack.ps1'), $true)
    [System.IO.File]::Copy((Join-Path $stackDir 'stack.cmd'), (Join-Path $root 'stack.cmd'), $true)
    [System.IO.File]::Copy((Join-Path $stackDir 'stack-down.cmd'), (Join-Path $root '停止.cmd'), $true)

    $site1 = $root
    $site2 = Join-Path $root 'sites\工程甲'
    $site3 = Join-Path $root 'sites\工程乙'
    New-DummyStackToml (Join-Path $site1 'stack.toml') 55000
    New-DummyStackToml (Join-Path $site2 'stack.toml') 55100
    New-DummyStackToml (Join-Path $site3 'stack.toml') 55200
    [System.IO.File]::Copy((Join-Path $stackDir 'stack.ps1'), (Join-Path $site2 'stack.ps1'), $true)
    Write-TestFileBom (Join-Path $root 'sites\sites.toml') @"
version = 1
[[site]]
name = "工程甲"
dir = "工程甲"
[[site]]
name = "工程乙"
dir = "工程乙"
"@

    $spawnedPids = New-Object System.Collections.ArrayList
    $startDummyService = {
        param([string]$SiteRoot, [string]$RelExe, [int]$Port)
        $exePath = Join-Path $SiteRoot $RelExe
        [void][System.IO.Directory]::CreateDirectory((Split-Path -Parent $exePath))
        [System.IO.File]::Copy($pingSrc, $exePath, $true)
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = $exePath
        $psi.Arguments = '-n 120 127.0.0.1'
        $psi.WorkingDirectory = $SiteRoot
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $proc = [System.Diagnostics.Process]::Start($psi)
        [void]$spawnedPids.Add($proc.Id)
        $info = $null
        for ($i = 0; $i -lt 25; $i++) {
            $info = Get-ProcInfo $proc.Id
            if ($null -ne $info -and $info.ExecutablePath) { break }
            Start-Sleep -Milliseconds 100
        }
        if ($null -eq $info) { throw "找不到刚起的假服务进程 $($proc.Id)" }
        return @{
            pid = [int]$proc.Id
            startTicks = (Get-ProcTicks $info)
            startedAt = (Format-ProcClock $info)
            exe = [string]$info.ExecutablePath
            marker = ''
            port = $Port
            wrapperPid = 0
            wrapperTicks = ''
            log = ''
            adopted = ''
        }
    }

    $writeState = {
        param([string]$SiteRoot, [hashtable]$Services)
        $cfg = Get-StackConfig (Join-Path $SiteRoot 'stack.toml')
        Save-StackState $cfg $Services
    }

    $hostExe = (Get-Process -Id $PID).Path
    $runStack = {
        param([string[]]$ArgList)
        $oldPref = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            $out = & $hostExe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'stack.ps1') @ArgList 2>&1
            $code = $LASTEXITCODE
        } finally { $ErrorActionPreference = $oldPref }
        return @{ Code = $code; Text = (@($out | ForEach-Object { "$_" }) -join "`n") }
    }

    try {
        # 默认站点（4 个服务）
        $s1 = @{
            database  = (& $startDummyService $site1 'bin\surreal.exe' 55000)
            backend   = (& $startDummyService $site1 'bin\aios-database.exe' 55001)
            rs_server = (& $startDummyService $site1 'bin\rs-server.exe' 55002)
            frontend  = (& $startDummyService $site1 'bin\nginx\nginx.exe' 55003)
        }
        & $writeState $site1 $s1

        # 工程甲（4 个服务）
        $s2 = @{
            database  = (& $startDummyService $site2 'bin\surreal.exe' 55100)
            backend   = (& $startDummyService $site2 'bin\aios-database.exe' 55101)
            rs_server = (& $startDummyService $site2 'bin\rs-server.exe' 55102)
            frontend  = (& $startDummyService $site2 'bin\nginx\nginx.exe' 55103)
        }
        & $writeState $site2 $s2

        # 工程乙（无 backend 的 3 个服务，模拟空闲站点）
        $s3 = @{
            database  = (& $startDummyService $site3 'bin\surreal.exe' 55200)
            rs_server = (& $startDummyService $site3 'bin\rs-server.exe' 55202)
            frontend  = (& $startDummyService $site3 'bin\nginx\nginx.exe' 55203)
        }
        & $writeState $site3 $s3

        # 1. 不带 -Force 跑 down -AllSites：工程乙停掉，默认站点与工程甲因后端未应答返回 6
        $r1 = & $runStack @('down', '-AllSites', '-Config', (Join-Path $root 'stack.toml'))
        Assert-Equal 6 $r1.Code "不带 -Force 时退出码应为 6（实际 $($r1.Code)：$($r1.Text)）"
        foreach ($svc in 'database', 'rs_server', 'frontend') {
            Assert-True ($null -eq (Get-ProcInfo $s3[$svc].pid)) "工程乙的 $svc 已停"
        }
        Assert-True ($null -ne (Get-ProcInfo $s1['backend'].pid)) '默认站点的 backend 还没停（等待确认强停）'
        Assert-True ($null -ne (Get-ProcInfo $s2['backend'].pid)) '工程甲的 backend 还没停（等待确认强停）'

        # 2. 带 -Force 跑 down -AllSites：默认站点与工程甲全部停掉，state.json 清空
        $r2 = & $runStack @('down', '-AllSites', '-Config', (Join-Path $root 'stack.toml'), '-Force')
        Assert-Equal 0 $r2.Code "带 -Force 时全部停完退出码应为 0（实际 $($r2.Code)：$($r2.Text)）"
        foreach ($svc in 'database', 'backend', 'rs_server', 'frontend') {
            Assert-True ($null -eq (Get-ProcInfo $s1[$svc].pid)) "默认站点的 $svc 已停"
            Assert-True ($null -eq (Get-ProcInfo $s2[$svc].pid)) "工程甲的 $svc 已停"
        }
        foreach ($siteDir in $site1, $site2, $site3) {
            $cfgTmp = Get-StackConfig (Join-Path $siteDir 'stack.toml')
            Assert-Equal 0 (Read-StackState $cfgTmp).Count "$siteDir 的 state.json 已清空"
        }

        # 3. 拖入单个配置文件给 停止.cmd：只停那一个站点，不动别的站点
        $s2b = @{ frontend = (& $startDummyService $site2 'bin\nginx\nginx.exe' 55103) }
        & $writeState $site2 $s2b
        $s3b = @{ frontend = (& $startDummyService $site3 'bin\nginx\nginx.exe' 55203) }
        & $writeState $site3 $s3b
        $oldPref = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            $cmdOut = & cmd.exe /c "`"$root\停止.cmd`" `"$site3\stack.toml`" <NUL" 2>&1
            $cmdRc = $LASTEXITCODE
        } finally { $ErrorActionPreference = $oldPref }
        Assert-Equal 0 $cmdRc "拖入单站点配置运行 停止.cmd 退出码 0（输出：$($cmdOut -join "`n")）"
        Assert-True ($null -eq (Get-ProcInfo $s3b['frontend'].pid)) '被拖入的工程乙前端已停'
        Assert-True ($null -ne (Get-ProcInfo $s2b['frontend'].pid)) '未拖入的工程甲前端不受影响'

        # 4. 默认站点未配置（无根目录 stack.toml）时，双击 停止.cmd（不带参数）仍能停掉工程甲
        Remove-Item -LiteralPath (Join-Path $root 'stack.toml') -Force
        $oldPref = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            $cmdOut2 = & cmd.exe /c "`"$root\停止.cmd`" <NUL" 2>&1
            $cmdRc2 = $LASTEXITCODE
        } finally { $ErrorActionPreference = $oldPref }
        Assert-Equal 0 $cmdRc2 "无默认 stack.toml 时 停止.cmd 仍能停掉登记站点（输出：$($cmdOut2 -join "`n")）"
        Assert-True ($null -eq (Get-ProcInfo $s2b['frontend'].pid)) '无默认 stack.toml 时工程甲前端也被停掉'
    } finally {
        foreach ($pidItem in $spawnedPids) {
            $p = Get-ProcInfo ([int]$pidItem)
            if ($null -ne $p) { Stop-Process -Id ([int]$pidItem) -Force -ErrorAction SilentlyContinue }
        }
    }
}
