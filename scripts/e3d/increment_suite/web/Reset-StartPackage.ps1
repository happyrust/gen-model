#requires -Version 7
<#
.SYNOPSIS
    核对私有副本是不是停在起点；不在的话就地还原回去。只有一份工程，不复制工程目录。起点由 Initialize-StartPackage.ps1 定。

      -CheckOnly       只看不动。结果三种：
                         就在起点                      退出 0
                         和起点不一样，但还原得了       退出 3（列出哪些文件、各多几个会话）
                         还原不了                      退出 4（列出是哪个文件的哪几块）
      不带 -CheckOnly   第二种情况就地还原：长度改回起点 → 写回留存段 → 修改时间改回 → 整文件校验和等于起点清单才算成；
                       起点之后多出来的文件删掉。还原完再核一遍。第三种情况一个字节也不动。
      -Start           回到起点并把后端起起来（每条用例开头用）：核对后端起点数据能用 → 停后端 → 副本还原到起点 →
                       把后端起点数据放回运行目录 → 起后端 → 等三水位齐平 → 三水位、模型树、模型记录和留存时逐项相同才算成，末尾打印三水位。
                       后端起点数据由 Initialize-StartPackage.ps1 留（<副本>\.baseline\backend\，做法在 _lib\BackendStart.ps1）。
                       后端程序、运行配置、口令文件、盯的库、副本的起点，有一样和留的时候不同就不用旧数据：退出 6，什么都不动，提示重新留。
      -NoFollow        配 -Start：后端按「不自动跟库」的方式起（跟库间隔拉到一天、关掉周期对账；验收「库变了、后端还没跟」那一段用）。
      -FollowSecs N    配 -Start：跟库间隔改成 N 秒（同时关掉周期对账）。不给就是后端自己的缺省（30 秒一拍）。
      -Stop            只把后端停掉（后端和它的数据库这两个进程），别的都不做：只停这套脚本起的、登记在运行目录里的进程，
                       停之前核对程序路径和启动时刻（和 -Start 开头停后端是同一段代码）。副本、后端起点数据、运行目录里的数据都不动，
                       什么都不起；页面服务不归它管（Invoke-PageService.ps1 -Action stop）。后端本来就停着也算成，退出 0。
                       不能和 -Start、-CheckOnly 一起用。

      -Scan full|stat    判断现状时：full（缺省）每个文件都重算校验和，约 20 秒；stat 只重算大小或修改时间变了的文件，其余当没变。
      -Verify full|stat  还原之后：full（缺省）整份副本逐文件重算一遍；stat 只看大小和修改时间（还原过的文件还原时已经逐个核过校验和）。
                         后端起点数据的文件也按它核：full 逐个重算校验和，stat 只看个数和大小。

    有 E3D 进程、有会话锁时不动手，也不核对（那时看到的不算数）。做的过程中拿着入口脚本用的那把会话锁。
    后端的端口在监听时：-CheckOnly 照常核对（后端对副本只读不写）；-Start 先把它停掉（只停这套脚本起的进程）；-Stop 只把它停掉；
    三个开关都不带的还原不动手（退出 2）——后端开着时不单独改副本，用 -Start，或者先用 -Stop 把后端停掉。
    -Start、-Stop 停完之后端口上还有别的进程在听（不是这套脚本起的）：不动它，退出 5（-Start 这时后端不起、副本不动）。
    后端的端口取自本机配置的 web 段（-BackendPorts 可改；没有 web 段时按 9199、8199）。
    每次的结果写一份记录到 <runs_dir>\web\_reset\（-RecordDir 可改）。

    -CheckOnly 另打两节：「后端启动前检查」（只看不起：工程路径、盯的库、端口、程序，以及有没有一处指向正式工程、现网端口或别的机器，
    做法在 _lib\WebStack.ps1）和「后端起点数据」（留没留、现在能不能用）。副本的结论优先：副本不在起点时退出码照旧；
    副本在起点而启动前检查没过，退出 7；副本在起点、启动前检查过了、留了后端起点数据但不能用，退出 6。本机配置没有 web 段就跳过这两节。

    退出码：0 在起点（或还原成了；-Start：后端也起来并核对过了；-Stop：后端停了，或本来就停着）；
            2 现在不能动手，等一等再来（有 E3D 进程或会话锁；单独还原时后端还开着也算）；3 还原得了（-CheckOnly）；4 还原不了，没动；
            5 做了但没核过（副本还原后核不过，或后端起来后和留存时不一样、没起来；-Stop、-Start：停完端口上还有别的进程在听，没动它——
              这不是等一等就会好的事，所以不归 2）；6 后端起点数据还没留或不能用（-Start 时什么都没动）；
            7 配置、开关或副本不对，还没定起点，后端启动前检查没过（-CheckOnly、-Start；-Start 时什么都没动）。

.EXAMPLE
    pwsh -NoProfile -File scripts/e3d/increment_suite/web/Reset-StartPackage.ps1 -Copy ams -CheckOnly -LocalConfig <本机配置>
.EXAMPLE
    pwsh -NoProfile -File scripts/e3d/increment_suite/web/Reset-StartPackage.ps1 -Copy ams -Start -LocalConfig <本机配置>
.EXAMPLE
    pwsh -NoProfile -File scripts/e3d/increment_suite/web/Reset-StartPackage.ps1 -Stop -LocalConfig <本机配置>
#>
param(
    [string]$Copy = 'ams',
    [switch]$CheckOnly,
    [switch]$Start,
    [switch]$Stop,
    [switch]$NoFollow,
    [int]$FollowSecs = 0,
    [ValidateSet('full', 'stat')][string]$Scan = 'full',
    [ValidateSet('full', 'stat')][string]$Verify = 'full',
    [string]$LocalConfig = '',
    [string]$Repo = '',
    [int[]]$BackendPorts = @(),
    [string]$RecordDir = ''
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
if (-not $Repo) { $Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path }
. (Join-Path $PSScriptRoot '_lib\StartPackage.ps1')
. (Join-Path $PSScriptRoot '_lib\WebStack.ps1')
. (Join-Path $PSScriptRoot '_lib\BackendStart.ps1')
if (-not $LocalConfig -and $env:INCR_SUITE_WEB_LOCAL_CONFIG) { $LocalConfig = $env:INCR_SUITE_WEB_LOCAL_CONFIG }
$clock = [Diagnostics.Stopwatch]::StartNew()

if ($Start -and $CheckOnly) { Write-Host '-Start 和 -CheckOnly 不能一起用。'; exit 7 }
if ($Stop -and ($Start -or $CheckOnly)) { Write-Host '-Stop 不能和 -Start、-CheckOnly 一起用。'; exit 7 }
if (($NoFollow -or $FollowSecs -ne 0) -and -not $Start) { Write-Host '-NoFollow / -FollowSecs 要和 -Start 一起用。'; exit 7 }
if ($NoFollow -and $FollowSecs -ne 0) { Write-Host '-NoFollow 和 -FollowSecs 只能给一个。'; exit 7 }
if ($FollowSecs -lt 0) { Write-Host '-FollowSecs 要是正数。'; exit 7 }
try {
    $loaded = Read-WebLocalConfig -LocalConfig $LocalConfig -Repo $Repo
    $cfg = $loaded.cfg
    $ci = Resolve-WebCopy -Cfg $cfg -Copy $Copy
    $settings = Read-WebStackSettings -Cfg $cfg -Repo $Repo
}
catch { Write-Host "配置或副本不对：$($_.Exception.Message)"; exit 7 }
if ($Start -and -not $settings) { Write-Host '本机配置里没有 web 段，起不了后端（-Start 用不了）。'; exit 7 }
if ($Stop -and -not $settings) { Write-Host '本机配置里没有 web 段，不知道后端是哪两个进程（-Stop 用不了）。'; exit 7 }
if (-not $BackendPorts.Count) { $BackendPorts = if ($settings) { @($settings.api_port, $settings.db_port) } else { @(9199, 8199) } }
$fx = [string]$cfg.fixture_exe
if (-not $RecordDir) { $RecordDir = Join-Path ([string]$cfg.runs_dir) 'web\_reset' }
# 不自动跟库：跟库间隔拉到一天（后端起来时照常扫一遍，之后一天内不再自己看库文件），周期对账由 Start-WebStack 一并关掉
$pollSecs = if ($NoFollow) { 86400 } else { $FollowSecs }

$record = [ordered]@{
    what = $(if ($CheckOnly) { 'check' } elseif ($Start) { 'start' } elseif ($Stop) { 'stop' } else { 'reset' }); started = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss')
    copy = $Copy; root = $ci.root; scan = $Scan; verify = $Verify
    start = $null; blockers = @(); before = $null; actions = @(); after = $null; backend = $null; backend_start = $null; stack = $null; steps = [ordered]@{}
    verdict = ''; exit = $null; seconds = $null
}
function Finish([int]$code, [string]$verdict) {
    $record.verdict = $verdict; $record.exit = $code; $record.seconds = [math]::Round($clock.Elapsed.TotalSeconds, 1)
    New-Item -ItemType Directory -Force -Path $RecordDir | Out-Null
    $path = Join-Path $RecordDir ('{0:yyyyMMdd-HHmmss-fff}-{1}.json' -f (Get-Date), $record.what)
    [IO.File]::WriteAllText($path, (($record | ConvertTo-Json -Depth 8) + "`n"), [Text.UTF8Encoding]::new($false))
    Write-Host "记录：$path（用时 $($record.seconds) 秒）"
    exit $code
}
function Get-StateSummary($s) {
    return [ordered]@{
        verdict = $s.verdict; mode = $s.mode; files_start = $s.files_start; files_now = $s.files_now; files_hashed = $s.files_hashed; seconds = $s.seconds
        changed = @($s.changed); added = @($s.added); missing = @($s.missing)
    }
}
function Show-State($s) {
    $restorable = @($s.changed | Where-Object { $_.class -eq 'restorable' })
    $mtimeOnly = @($s.changed | Where-Object { $_.class -eq 'mtime-only' })
    $bad = @($s.changed | Where-Object { $_.class -eq 'unrecoverable' })
    Write-Host ("和起点比：内容变了 {0} 个（还原得了 {1}，还原不了 {2}），只差修改时间 {3} 个，多出 {4} 个，少了 {5} 个；重算了 {6} / {7} 个文件，用时 {8} 秒" -f `
        ($restorable.Count + $bad.Count), $restorable.Count, $bad.Count, $mtimeOnly.Count, $s.added.Count, $s.missing.Count, $s.files_hashed, $s.files_now, $s.seconds)
    $headerOnly = @($restorable | Where-Object { $_.grew -eq 0 -and $_.keep_mode -eq 'head-tail' -and -not $_.sessions_added })
    foreach ($c in ($restorable | Where-Object { $headerOnly -notcontains $_ })) {
        $ses = if ($c.sessions_added) { "，会话 $($c.sesno_start) → $($c.sesno_now)（多 $($c.sessions_added) 个）" } else { '' }
        $size = if ($c.grew -ne 0) { ('{0:N0} → {1:N0} 字节（{2:+#,0;-#,0}）' -f $c.bytes_start, $c.bytes_now, $c.grew) } else { '大小没变' }
        Write-Host ("  [还原得了] {0}  {1}{2}；{3}" -f (Split-Path -Leaf $c.path), $size, $ses, $(if ($c.keep_mode -eq 'whole') { '整个文件留着' } else { "起点内容里 $($c.blocks_changed_in_start) 块不同，都在留存段之内" }))
    }
    if ($headerOnly.Count) {
        $names = if ($headerOnly.Count -le 4) { '：' + ((@($headerOnly | ForEach-Object { Split-Path -Leaf $_.path })) -join '、') } else { '' }
        Write-Host "  [还原得了] 另有 $($headerOnly.Count) 个库文件大小和会话都没变，只有留存段之内的块不同（文件头）$names"
    }
    foreach ($c in $mtimeOnly) { Write-Host "  [只差修改时间] $($c.path)" }
    foreach ($c in $bad) { Write-Host "  [还原不了] $($c.path)：$($c.reason)" }
    foreach ($a in $s.added) { Write-Host ("  [多出] {0}  {1:N0} 字节  {2}" -f $a.path, $a.bytes, $a.mtime) }
    foreach ($x in $s.missing) { Write-Host "  [少了] $($x.path)：$($x.reason)" }
}

function Get-BackendStartSummary($t) {
    # Test-BackendStart 的结果里记进记录的那几格（口令文件的指纹不往记录里带）。
    $out = [ordered]@{ ok = $t.ok; verify = $t.verify; seconds = $t.seconds; problems = @($t.problems) }
    if ($t.backend_start) {
        $d = $t.backend_start.descriptor
        $out.taken = $d.taken; $out.files = $d.data.files; $out.bytes = $d.data.bytes; $out.levels = $d.levels
        $out.snapshot = [ordered]@{ sha256 = $d.snapshot.content_sha256; roots = $d.snapshot.roots; nodes = $d.snapshot.nodes; records = $d.snapshot.records }
        $out.backend_version = $d.identity.backend_version; $out.backend_sha256 = $d.identity.backend_sha256
    }
    return $out
}
function Show-BackendStartLine($t) {
    $d = $t.backend_start.descriptor
    Write-Host ("后端起点数据：留于 {0}（后端 {1}），{2} 个文件 {3:N1} MB；{4}，用时 {5} 秒" -f $d.taken, $d.identity.backend_version, $d.data.files, ($d.data.bytes / 1MB),
        $(if ($t.verify -eq 'full') { '逐个文件重算过校验和，程序、配置、口令文件、盯的库、副本起点都和留的时候一样' } else { '核过文件个数和大小，程序、配置、口令文件、盯的库、副本起点都和留的时候一样' }), $t.seconds)
}

function Invoke-BackendSection {
    <#
        -CheckOnly 的两节（只看不动）：后端启动前检查、后端起点数据。
        返回 'ok' 都过了 / 'preflight' 启动前检查没过 / 'backend-start' 留了起点数据但不能用 / 'skipped' 本机配置没有 web 段。
        还没留后端起点数据不算没过，只提醒一句。
    #>
    if (-not $settings) {
        Write-Host '---- 后端启动前检查：本机配置里没有 web 段，跳过 ----'
        $record.backend = [ordered]@{ skipped = 'no-web-section' }
        return 'skipped'
    }
    $t = $null; $check = $null
    try {
        $t = Test-BackendStart -Settings $settings -Cfg $cfg -Copy $ci -Start $pack -Verify $Verify
        $check = $t.check
        if (-not $check) { $check = Test-WebStackPlan -Plan (New-WebStackPlan -Settings $settings -ProjectRoot $ci.root) -Cfg $cfg -CopyKey $ci.key }
    }
    catch {
        Write-Host "---- 后端启动前检查：做不了——$($_.Exception.Message) ----"
        $record.backend = [ordered]@{ ok = $false; error = $_.Exception.Message }
        return 'preflight'
    }
    Show-WebStackPreflight -Result $check
    $record.backend = [ordered]@{ ok = $check.ok; problems = @($check.problems); facts = $check.facts }
    $record.backend_start = Get-BackendStartSummary $t
    $codes = @($t.problems | ForEach-Object { $_.code })
    if ($codes -contains 'no-backend-start') {
        Write-Host "---- 后端起点数据：还没留（要用 -Start 先跑 Initialize-StartPackage.ps1 -Copy $Copy -BackendOnly）----"
        return $(if ($check.ok) { 'ok' } else { 'preflight' })
    }
    $own = @($t.problems | Where-Object { $_.code -ne 'preflight' })
    if ($own.Count) {
        Write-Host '---- 后端起点数据：现在不能用 ----'
        foreach ($p in $own) { Write-Host "  [$($p.code)] $($p.text)" }
    }
    else { Write-Host '---- 后端起点数据 ----'; Show-BackendStartLine $t }
    if (-not $check.ok) { return 'preflight' }
    return $(if ($own.Count) { 'backend-start' } else { 'ok' })
}

function Invoke-CopyRestore($state) {
    # 就地还原副本并再核一遍（调用方已经拿着会话锁）。返回退出码和结论：0 restored / 5 verify-failed。
    $actions = Restore-CopyToStart -Start $pack -State $state
    $record.actions = @($actions)
    $restored = @($actions | Where-Object { $_.did -eq 'restored' }).Count
    $deleted = @($actions | Where-Object { $_.did -eq 'deleted' }).Count
    $retimed = @($actions | Where-Object { $_.did -eq 'mtime' }).Count
    Write-Host "还原了 $restored 个文件（每个的校验和都等于起点清单），改回修改时间 $retimed 个，删掉多出来的 $deleted 个。"
    $after = Get-CopyState -Start $pack -Mode $Verify -FixtureExe $fx
    $record.after = Get-StateSummary $after
    if ($after.verdict -eq 'at-start') {
        Write-Host "还原之后再核：就在起点$(if ($Verify -eq 'stat') { '（只看了大小和修改时间）' } else { "（$($after.files_hashed) 个文件逐个重算，大小和校验和都等于起点清单）" })。"
        return @{ code = 0; verdict = 'restored' }
    }
    Write-Host '还原之后再核没有过：'; Show-State $after
    return @{ code = 5; verdict = 'verify-failed' }
}

if ($Stop) {
    # ── 只停后端：副本、后端起点数据、运行目录里的数据都不动，什么都不起（停的结果叫 $halt：$stop 和开关 -Stop 是同一个名字） ──
    $why = Get-StartBlockers -Repo $Repo -BackendPorts ([int[]]@())
    if ($why.Count) {
        $record.blockers = @($why)
        Write-Host "现在不能动手（有 E3D 在跑、有人拿着会话锁时不停后端）：$($why -join '；')"
        Finish 2 'blocked'
    }
    $lock = $null
    try { $lock = Enter-SessionLock -Repo $Repo -Round ([string]$cfg.round) -What '只停后端（副本不动）' }
    catch { Write-Host "现在不能动手：$($_.Exception.Message)"; Finish 2 'blocked' }
    $code = 0; $verdict = 'stopped'
    try {
        $procs = @(Get-Process -Name $script:WebE3dProcessNames -ErrorAction SilentlyContinue)
        if ($procs.Count) { $code = 2; $verdict = 'blocked'; Write-Host '拿到锁的时候有 E3D 进程起来了，不动手。' }
        else {
            $mark = $clock.Elapsed.TotalSeconds
            $stackState = Get-WebStackState -Settings $settings
            $halt = $null
            if ($stackState.server.ours -or $stackState.database.ours) {
                $halt = Stop-WebStack -Settings $settings
                Write-Host "停后端：$(if ($halt.stopped.Count) { $halt.stopped -join '、' } else { '没有可停的' })"
                foreach ($line in $halt.skipped) { Write-Host "  没动：$line" }
            }
            else {
                $verdict = 'already-stopped'
                Write-Host "后端本来就停着（后端：$($stackState.server.why)；数据库：$($stackState.database.why)）。"
            }
            $record.steps.stop_s = [math]::Round($clock.Elapsed.TotalSeconds - $mark, 1)
            $busy = @($settings.api_port, $settings.db_port | Where-Object { @(Get-WebStackListeners $_).Count })
            $record.stack = [ordered]@{
                before  = [ordered]@{ server = $stackState.server; database = $stackState.database; api_listeners = @($stackState.api_listeners); db_listeners = @($stackState.db_listeners) }
                stopped = @(if ($halt) { $halt.stopped }); skipped = @(if ($halt) { $halt.skipped }); ports_busy = @($busy)
            }
            if ($busy.Count) { $code = 5; $verdict = 'ports-busy'; Write-Host "端口 $($busy -join '、') 还有进程在听（不是这套脚本登记的进程，没动它）。" }
            else { Write-Host '后端的两个端口都没有进程在听了。副本和后端起点数据没有动。' }
        }
    }
    catch { $code = 5; $verdict = 'stop-failed'; Write-Host "出错：$($_.Exception.Message)" }
    finally { Exit-SessionLock $lock }
    Finish $code $verdict
}

# 起点自己是不是好的（变量叫 $pack：$start 和开关 -Start 是同一个名字）
try { $pack = Read-StartPackage -CopyRoot $ci.root -VerifyPack }
catch {
    $msg = $_.Exception.Message
    if ($msg -match '还没有定起点') { Write-Host $msg; Finish 7 'no-start' }
    Write-Host "还原不了：起点自己对不上——$msg"
    Write-Host '副本一个字节也没动。'
    Finish 4 'unrecoverable'
}
$record.start = [ordered]@{ taken = $pack.descriptor.taken; files = $pack.descriptor.files; bytes = $pack.descriptor.bytes; sesno = $pack.descriptor.sesno; manifest_sha256 = $pack.descriptor.manifest_sha256 }
Write-Host "副本 $Copy = $($ci.root)；起点定于 $($pack.descriptor.taken)（$($pack.descriptor.files) 个文件）"

# 后端的端口在听：-CheckOnly 照常核对，-Start 等会儿自己停；只有单独还原时算「不能动手」
$blockPorts = if ($CheckOnly -or $Start) { [int[]]@() } else { $BackendPorts }
$why = Get-StartBlockers -Repo $Repo -BackendPorts $blockPorts
if ($why.Count) {
    $record.blockers = @($why)
    Write-Host "现在不能动手（也不核对，这时看到的不算数）：$($why -join '；')"
    if (@($why | Where-Object { $_ -match '后端还开着' }).Count) { Write-Host '后端开着时不单独改副本：用 -Start（停后端 → 还原 → 放回后端起点数据 → 再起），或者先用 -Stop 把后端停掉再还原。' }
    Finish 2 'blocked'
}

if ($Start) {
    # ── 回到起点并起后端 ──
    $t = $null
    try { $t = Test-BackendStart -Settings $settings -Cfg $cfg -Copy $ci -Start $pack -Verify $Verify }
    catch { Write-Host "后端这边的检查做不了（后端、副本都没动）：$($_.Exception.Message)"; Finish 7 'backend-preflight-failed' }
    $record.backend_start = Get-BackendStartSummary $t
    $record.steps.backend_start_check_s = $t.seconds
    if ($t.check) { $record.backend = [ordered]@{ ok = $t.check.ok; problems = @($t.check.problems) } }
    if (-not $t.ok) {
        # 起点数据自己的问题（没留、坏了、绑着的东西变了）退出 6；只有启动前检查没过退出 7
        $own = @($t.problems | Where-Object { $_.code -ne 'preflight' })
        Write-Host $(if ($own.Count) { '后端起点数据现在不能用（后端、副本都没动）：' } else { '后端启动前检查没过（后端、副本都没动）：' })
        foreach ($p in $t.problems) { Write-Host "  [$($p.code)] $($p.text)" }
        if ($own.Count) { Finish 6 'backend-start-unusable' }
        Finish 7 'backend-preflight-failed'
    }
    Show-BackendStartLine $t
    $lock = $null
    try { $lock = Enter-SessionLock -Repo $Repo -Round ([string]$cfg.round) -What "回到起点并起后端（私有副本 $Copy）" }
    catch { Write-Host "现在不能动手：$($_.Exception.Message)"; Finish 2 'blocked' }
    $code = 0; $verdict = 'started'
    try {
        $mark = $clock.Elapsed.TotalSeconds
        $stackState = Get-WebStackState -Settings $settings
        if ($stackState.server.ours -or $stackState.database.ours) {
            $halt = Stop-WebStack -Settings $settings
            Write-Host "停后端：$(if ($halt.stopped.Count) { $halt.stopped -join '、' } else { '没有可停的' })"
        }
        else { Write-Host '后端本来就停着。' }
        $record.steps.stop_s = [math]::Round($clock.Elapsed.TotalSeconds - $mark, 1)
        $busy = @($settings.api_port, $settings.db_port | Where-Object { @(Get-WebStackListeners $_).Count })
        $procs = @(Get-Process -Name $script:WebE3dProcessNames -ErrorAction SilentlyContinue)
        # 这一种不归 2：2 是「等一等再来」（E3D 进程、会话锁），编排脚本见到 2 会一直等到时限；端口被别的进程占着是等不来的，和 -Stop 一样归 5
        if ($busy.Count) { $code = 5; $verdict = 'ports-busy'; Write-Host "端口 $($busy -join '、') 还有进程在听（不是这套脚本起的，没动它），不动手：后端没起，副本没动。" }
        elseif ($procs.Count) { $code = 2; $verdict = 'blocked'; Write-Host '拿到锁的时候有 E3D 进程起来了，不动手。' }
        else {
            $mark = $clock.Elapsed.TotalSeconds
            $state = Get-CopyState -Start $pack -Mode $Scan -FixtureExe $fx
            $record.before = Get-StateSummary $state
            Show-State $state
            if ($state.verdict -eq 'unrecoverable') { $code = 4; $verdict = 'unrecoverable'; Write-Host '还原不了：有改动落在留存段之外。副本一个字节也没动，后端停着。' }
            elseif ($state.verdict -eq 'at-start') { Write-Host "副本就在起点$(if ($Scan -eq 'stat') { '（只看了大小和修改时间）' } else { '：每个文件的大小和校验和都等于起点清单' })。" }
            else { $r = Invoke-CopyRestore $state; $code = $r.code; if ($code) { $verdict = $r.verdict } }
            $record.steps.copy_s = [math]::Round($clock.Elapsed.TotalSeconds - $mark, 1)
            if ($code -eq 0) {
                $mark = $clock.Elapsed.TotalSeconds
                $run = Start-WebStackFromStart -Settings $settings -Cfg $cfg -Copy $ci -BackendStart $t.backend_start -WatchPollSecs $pollSecs
                $record.stack = $run
                $record.steps.backend_s = [math]::Round($clock.Elapsed.TotalSeconds - $mark, 1)
                if ($null -ne $run.steps.ready_s) { $record.steps.to_ready_s = [math]::Round($mark + [double]$run.steps.restore_s + [double]$run.steps.ready_s, 1) }
                if ($run.ok) {
                    Write-Host ("后端起来了（数据库进程 {0}，后端进程 {1}{2}）：放回数据 {3} 秒，起到三水位齐平 {4} 秒，取快照 {5} 秒。" -f $run.pids.database, $run.pids.server,
                        $(if ($NoFollow) { '；不自动跟库' } elseif ($pollSecs -gt 0) { "；跟库间隔 $pollSecs 秒" } else { '' }), $run.steps.restore_s, $run.steps.ready_s, $run.steps.snapshot_s)
                    Write-Host "和留存时逐项相同：$($run.snapshot.roots) 个根，树节点 $($run.snapshot.nodes) 个，模型记录 $($run.snapshot.records) 条。"
                    Write-Host "从命令开始到后端就绪 $($record.steps.to_ready_s) 秒（核对后端起点数据 $($record.steps.backend_start_check_s) 秒，停后端 $($record.steps.stop_s) 秒，副本 $($record.steps.copy_s) 秒，其余是放回数据和起后端）。"
                }
                else {
                    $code = 5; $verdict = $(if ($run.diff_count) { 'backend-differs' } else { 'backend-not-ready' })
                    Write-Host "后端这一步没有过：$($run.why)"
                    foreach ($d in @($run.diffs | Select-Object -First 12)) { Write-Host "  $d" }
                    if ($run.diff_count -gt 12) { Write-Host "  ……共 $($run.diff_count) 处，全在记录里" }
                    if ($run.pids) { Write-Host '后端留着没停，方便查。' }
                }
                Write-Host "三水位：$(Format-WebStackLevels $run.levels)$(if ($run.ok) { '（等于留存时）' })"
            }
        }
    }
    catch { $code = 5; $verdict = 'start-failed'; Write-Host "出错：$($_.Exception.Message)" }
    finally { Exit-SessionLock $lock }
    Finish $code $verdict
}

$state = Get-CopyState -Start $pack -Mode $Scan -FixtureExe $fx
$record.before = Get-StateSummary $state
Show-State $state

if ($state.verdict -eq 'at-start') {
    Write-Host "就在起点$(if ($Scan -eq 'stat') { '（只看了大小和修改时间）' } else { '：每个文件的大小和校验和都等于起点清单' })。"
    if ($CheckOnly) {
        $section = Invoke-BackendSection
        if ($section -eq 'preflight') { Write-Host '副本在起点，但后端启动前检查没过（见上）。'; Finish 7 'backend-preflight-failed' }
        if ($section -eq 'backend-start') { Write-Host '副本在起点，但留的后端起点数据现在不能用（见上）。'; Finish 6 'backend-start-unusable' }
    }
    Finish 0 'at-start'
}
if ($state.verdict -eq 'unrecoverable') {
    Write-Host '还原不了：有改动落在留存段之外。副本一个字节也没动。'
    if ($CheckOnly) { $null = Invoke-BackendSection }
    Finish 4 'unrecoverable'
}
if ($CheckOnly) {
    Write-Host '和起点不一样，但还原得了（没动；去掉 -CheckOnly 就地还原，或用 -Start 还原并起后端）。'
    $null = Invoke-BackendSection
    Finish 3 'restorable'
}

# 就地还原（后端停着）
$lock = $null
try { $lock = Enter-SessionLock -Repo $Repo -Round ([string]$cfg.round) -What "还原到起点（私有副本 $Copy）" }
catch { Write-Host "现在不能动手：$($_.Exception.Message)"; Finish 2 'blocked' }
$code = 0; $verdict = 'restored'
try {
    $procs = @(Get-Process -Name $script:WebE3dProcessNames -ErrorAction SilentlyContinue)
    if ($procs.Count) { $code = 2; $verdict = 'blocked'; Write-Host '拿到锁的时候有 E3D 进程起来了，不动手。' }
    else { $r = Invoke-CopyRestore $state; $code = $r.code; $verdict = $r.verdict }
}
catch { $code = 5; $verdict = 'restore-failed'; Write-Host "还原出错：$($_.Exception.Message)" }
finally { Exit-SessionLock $lock }
Finish $code $verdict
