# 初始化点名的库：后端没有入队的库不白等。
# 全用假的应答——库列表、初始化请求的回执、后端闲不闲都换成假的，一个请求都不真发。

$script:InitSaid = New-Object System.Collections.ArrayList
$script:InitSleeps = 0
$script:InitPosted = New-Object System.Collections.ArrayList
$script:InitPostSeq = New-Object System.Collections.ArrayList
$script:InitRequested = $false
$script:InitReply = '{"enqueued":[],"warnings":[]}'
$script:InitDbnums = @()          # 库列表里有哪些库
$script:InitAlreadyReady = @()    # 请求之前就已经是「已初始化」的库
$script:InitBecomeReady = @()     # 请求发出之后，这些库变成「已初始化」
$script:InitServiceHealthBody = '{"status":"ok"}'
$script:InitResumeOk = $true
$script:InitPauseOk = $true
$script:InitExecuteOk = $true
$script:InitTaskResponses = @{}
$script:InitTaskPolls = @{}
$script:InitFailedTasksBody = '{"tasks":[]}'
$script:InitQueueBody = '{"rows":[]}'
$script:InitReadyAfterPolls = 0
$script:InitDbnumPollCount = 0
$script:InitFailedTasksCalls = 0
$script:InitQueueCalls = 0
$script:OrigTestBackendIdle = ${function:Test-BackendIdle}
function Say([string]$Text = '', [string]$Color = '') { [void]$script:InitSaid.Add($Text) }
function Start-Sleep { param([double]$Milliseconds = 0, [double]$Seconds = 0) $script:InitSleeps += 1 }
function Test-ServiceHealth($Cfg, [string]$Name) { return @{ Ok = $true; Json = (ConvertFrom-JsonSafe $script:InitServiceHealthBody) } }
function Test-BackendIdle($Cfg, [int[]]$IgnoreDbnums = @()) { return $true }
function Test-RecordedProcess($Cfg, [string]$Name, $Record) { return @{ Alive = $true; Ours = $true; Unreadable = $false; Why = ''; Proc = $null } }
function Test-Guards($Cfg, $State) { return '' }
function Get-ServiceNames($Cfg) { return , @('database', 'backend') }
function Get-DbnumRows($Cfg) {
    if ($script:InitRequested) { $script:InitDbnumPollCount += 1 }
    $allowReady = $script:InitRequested -and ($script:InitDbnumPollCount -ge $script:InitReadyAfterPolls)
    $rows = @()
    foreach ($db in $script:InitDbnums) {
        $ready = ($script:InitAlreadyReady -contains $db) -or ($allowReady -and $script:InitBecomeReady -contains $db)
        $rows += [pscustomobject]@{ dbnum = $db; db_type = 'DESI'; initialized = $ready; applied_sesno = 57; file_latest_sesno = 57; model_verdict = 'in_sync'; model_source = 'database' }
    }
    return $rows
}
$script:InitHealthBody = '{"status":"ok"}'
$script:InitHealthQueue = $null
function Invoke-StackHttp([string]$Method, [string]$Url, [string]$BodyJson = '', [int]$TimeoutSec = 5) {
    if ($Url -match '/api/v1/health') {
        $body = $script:InitHealthBody
        if ($null -eq $body) { $body = '{"status":"ok"}' }
        if ($null -ne $script:InitHealthQueue -and $script:InitHealthQueue.Count -gt 0) { $body = [string]$script:InitHealthQueue.Dequeue() }
        return @{ Ok = $true; Status = 200; Body = $body; Bytes = $body.Length; Error = '' }
    }
    if ($Url -match '/api/v1/tasks\?') {
        $script:InitFailedTasksCalls += 1
        return @{ Ok = $true; Status = 200; Body = $script:InitFailedTasksBody; Bytes = $script:InitFailedTasksBody.Length; Error = '' }
    }
    if ($Url -match '/api/v1/tasks/([^/?]+)$') {
        $tid = $Matches[1]
        if ($script:InitTaskResponses.ContainsKey($tid)) {
            $entry = $script:InitTaskResponses[$tid]
            if ($entry -is [scriptblock]) {
                $body = [string](& $entry $tid)
            } elseif (($entry -is [System.Collections.IList]) -and -not ($entry -is [string])) {
                $idx = if ($script:InitTaskPolls.ContainsKey($tid)) { [int]$script:InitTaskPolls[$tid] } else { 0 }
                if ($idx -ge $entry.Count) { $idx = $entry.Count - 1 }
                $script:InitTaskPolls[$tid] = $idx + 1
                $body = [string]$entry[$idx]
            } else {
                $body = [string]$entry
            }
            return @{ Ok = $true; Status = 200; Body = $body; Bytes = $body.Length; Error = '' }
        }
        return @{ Ok = $true; Status = 200; Body = '{"state":"running"}'; Bytes = 19; Error = '' }
    }
    if ($Url -match '/api/v1/queue$') {
        $script:InitQueueCalls += 1
        return @{ Ok = $true; Status = 200; Body = $script:InitQueueBody; Bytes = $script:InitQueueBody.Length; Error = '' }
    }
    if ($Method -eq 'POST' -and $Url -match '/api/v1/queue/resume') {
        [void]$script:InitPostSeq.Add('resume')
        if (-not $script:InitResumeOk) {
            return @{ Ok = $false; Status = 500; Body = 'resume denied'; Bytes = 13; Error = 'HTTP 500' }
        }
        return @{ Ok = $true; Status = 200; Body = '{"paused":false}'; Bytes = 16; Error = '' }
    }
    if ($Method -eq 'POST' -and $Url -match '/api/v1/queue/pause') {
        [void]$script:InitPostSeq.Add('pause')
        if (-not $script:InitPauseOk) {
            return @{ Ok = $false; Status = 500; Body = 'pause denied'; Bytes = 12; Error = 'HTTP 500' }
        }
        return @{ Ok = $true; Status = 200; Body = '{"paused":true}'; Bytes = 15; Error = '' }
    }
    if ($Method -eq 'POST') {
        [void]$script:InitPostSeq.Add('execute')
        [void]$script:InitPosted.Add($BodyJson)
        if (-not $script:InitExecuteOk) {
            return @{ Ok = $false; Status = 500; Body = 'execute failed'; Bytes = 14; Error = 'HTTP 500' }
        }
        $script:InitRequested = $true
    }
    return @{ Ok = $true; Status = 200; Body = $script:InitReply; Bytes = $script:InitReply.Length; Error = '' }
}
$initCfg = @{ Name = 'Sample'; Guard = @{ ProtectPorts = @() }; Backend = @{ Port = 51022 }; Project = @{ Name = 'Sample'; FolderName = 'Sample' }; Timeouts = @{ InitSec = 600 }; RsServer = @{ Enabled = $false; WaitStorageVersion = $false } }
$initState = @{ backend = @{ pid = 400; log = 'backend.log' } }
function Reset-Init {
    $script:InitSaid.Clear(); $script:InitPosted.Clear(); $script:InitPostSeq.Clear()
    $script:InitSleeps = 0; $script:InitRequested = $false
    $script:InitAlreadyReady = @()
    $script:InitServiceHealthBody = '{"status":"ok"}'
    $script:InitHealthBody = '{"status":"ok"}'
    $script:InitHealthQueue = $null
    $script:InitResumeOk = $true
    $script:InitPauseOk = $true
    $script:InitExecuteOk = $true
    $script:InitTaskResponses = @{}
    $script:InitTaskPolls = @{}
    $script:InitFailedTasksBody = '{"tasks":[]}'
    $script:InitQueueBody = '{"rows":[]}'
    $script:InitReadyAfterPolls = 0
    $script:InitDbnumPollCount = 0
    $script:InitFailedTasksCalls = 0
    $script:InitQueueCalls = 0
    $script:StackRoomDebtWaitSec = $null
}
function New-HealthQueue([string[]]$Bodies) {
    $q = New-Object System.Collections.Queue
    foreach ($b in @($Bodies)) { $q.Enqueue($b) }
    # 函数返回值会把队列展开成一条条字符串，逗号把它包成一个元素。
    return ,$q
}
function Get-InitSaid { return ($script:InitSaid -join "`n") }
$noFile = 'dbnum=6003: 在执行范围内，但本次扫描没有找到它的候选文件，没有可入队的批次'

Test '从后端的提示里认出没有入队的库：只认点了名的、只认这两种说法' {
    $warnings = @(
        $noFile
        'dbnum=9999: 不在当前 MDB 声明的执行范围内，已拒绝（ADR-020：勾选是范围内的子集选择，不是第二条范围门）'
        'dbnum=7009：在执行范围内，但本次扫描没有找到它的候选文件，没有可入队的批次'
        'dbnum=8000: 在执行范围内，但本次扫描没有找到它的候选文件，没有可入队的批次'
        '目录版本核对已随本次执行另起任务（目录库不进数据批次）：结果见 /health.catalogue_reconcile'
        'dbnum=7352: 别的什么提示'
        $null
        ''
    )
    $found = @(Get-NotEnqueuedDbnums $warnings @(7352, 6003, 9999, 7009))
    Assert-Equal @(6003, 9999, 7009) @($found | ForEach-Object { $_.Dbnum }) '认出了三个（8000 没点名，不算；7352 那句不是这两种说法）'
    Assert-Match $found[0].Reason '没有找到它的候选文件' '带着后端给的原因'
    Assert-Equal 0 @(Get-NotEnqueuedDbnums @() @(7352)).Count '没有提示'
    Assert-Equal 0 @(Get-NotEnqueuedDbnums $null @(7352)).Count '提示是空的'
    Assert-Equal 0 @(Get-NotEnqueuedDbnums @('后端换了一种说法：库 6003 没有文件') @(6003)).Count '写法变了认不出来：返回空（那就和以前一样等）'
}

Test '点名的库里有一个后端没入队：马上说出来，不等它；其余的照常等到做完' {
    Reset-Init
    $script:InitDbnums = @(7352, 6003)
    $script:InitBecomeReady = @(7352)
    $script:InitReply = '{"enqueued":[{"dbnum":7352}],"warnings":["' + $noFile + '"]}'
    Invoke-Init $initCfg $initState @(7352, 6003)
    Assert-Equal @(6003) @($script:InitSkipped) '记下了没入队的库'
    Assert-Match $script:InitPosted[0] '"dbnums":\[7352,6003\]' '请求里两个库都带了'
    Assert-Match (Get-InitSaid) '库 6003 后端没有入队，这一次不会初始化' '说了'
    Assert-Match (Get-InitSaid) '其余点名的库（7352）照常等它们做完' '说了还等谁'
    Assert-Match (Get-InitSaid) '✓ 初始化完成' '7352 做完了'
    Assert-NotMatch (Get-InitSaid) '库 6003：数据到会话' '收尾的清单里没有 6003'
    Assert-True ($script:InitSleeps -lt 5) "没有为 6003 一直等下去（等了 $($script:InitSleeps) 圈）"
}

Test '点名的库后端一个都没入队：马上回来，不等' {
    Reset-Init
    $script:InitDbnums = @(6003)
    $script:InitBecomeReady = @()
    $script:InitReply = '{"enqueued":[],"warnings":["' + $noFile + '"]}'
    Invoke-Init $initCfg $initState @(6003)
    Assert-Equal @(6003) @($script:InitSkipped) '记下了'
    Assert-Equal 0 $script:InitSleeps '一圈都没等'
    Assert-NotMatch (Get-InitSaid) '初始化完成' '没有说做完了'
}

Test '都入队了：照常等到做完，没有「没入队」这回事；上一次的记录不带到这一次' {
    Reset-Init
    $script:InitSkipped = @(6003)
    $script:InitDbnums = @(7352)
    $script:InitBecomeReady = @(7352)
    $script:InitReply = '{"enqueued":[{"dbnum":7352}],"warnings":["生成器身份核对已随本次执行另起任务：结果见 /health.generator_reconcile"]}'
    Invoke-Init $initCfg $initState @(7352)
    Assert-Equal 0 @($script:InitSkipped).Count '没有没入队的'
    Assert-Match (Get-InitSaid) '✓ 初始化完成' '做完了'
    Assert-Match (Get-InitSaid) '后端提示：生成器身份核对' '别的提示照常显示'
}

$readyRoom = '{"status":"ok","room_build":{"resident":{"status":"ready","generation":"gen-a","rooms":6,"registered_panels":6,"panels_ready":6,"problems":[]}}}'
$blockedRoom = '{"status":"ok","room_build":{"resident":{"status":"blocked","phase":"mesh-warm","rooms":1,"registered_panels":2,"panels_ready":0,"problems":["面板没对齐"],"last_failure":{"reason":"面板没对齐","at":"2026-11-14T00:00:00Z"}}}}'
$degradedRoom = '{"status":"ok","room_build":{"resident":{"status":"degraded","generation":"g1","rooms":3,"registered_panels":4,"panels_ready":2,"problems":["缺两块面板"]}}}'
$loadingRoom = '{"status":"ok","room_build":{"resident":{"status":"loading","phase":"spatial-tree","rooms":0,"registered_panels":0,"panels_ready":0,"problems":[],"progress":{"phase":"spatial-tree","edge_recompute_in_flight":false}}}}'
$edgeRoom = '{"status":"ok","room_build":{"resident":{"status":"ready","generation":"gen-a","rooms":6,"registered_panels":6,"panels_ready":6,"problems":[],"progress":{"edge_recompute_in_flight":true,"dbnums_done":1,"dbnums_total":4}}}}'
$unsupportedRoom = '{"status":"ok","room_build":{"resident":{"status":"unsupported","reason":"project_hd/project_hh feature is absent","rooms":0,"registered_panels":0,"panels_ready":0,"problems":[]}}}'

Test '房间初始化没通过：不发库初始化请求' {
    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitHealthBody = $blockedRoom
    Assert-StackError { Invoke-Init $initCfg $initState @(7352) } 4 '房间模型初始化未通过' '挡住了' | Out-Null
    Assert-Equal 0 @($script:InitPosted).Count '没有发初始化请求'
    Assert-Match (Get-InitSaid) '面板没对齐' '把失败原因打出来了'
    Assert-Match (Get-InitSaid) 'stack rooms-rebuild' '指了重新初始化的命令'
}

Test '房间模型有缺口、没有确认：不发库初始化请求' {
    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitHealthBody = $degradedRoom
    Assert-StackError { Invoke-Init $initCfg $initState @(7352) } 4 '房间模型存在缺口' '缺口拦住了' | Out-Null
    Assert-Equal 0 @($script:InitPosted).Count '没有发初始化请求'
    Assert-Match (Get-InitSaid) '缺两块面板' '列出了缺口'
    Assert-Match (Get-InitSaid) 'AllowDegradedRooms' '说了确认之后怎么继续'
}

Test '房间模型有缺口、加了 -AllowDegradedRooms：继续，并把开关传给后端' {
    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitBecomeReady = @(7352)
    $script:InitReply = '{"enqueued":[{"dbnum":7352}],"warnings":[]}'
    $script:InitHealthBody = $degradedRoom
    Invoke-Init $initCfg $initState @(7352) -AllowDegradedRooms
    Assert-Equal 1 @($script:InitPosted).Count '发了初始化请求'
    Assert-Match $script:InitPosted[0] '"allow_degraded_rooms":true' '请求里带了确认'
    Assert-Match $script:InitPosted[0] '"dbnums":\[7352\]' '库号还在'
    Assert-Match (Get-InitSaid) '✓ 初始化完成' '库初始化做完了'
    Assert-Match (Get-InitSaid) '房间归属自动计算已对齐（房间数 3，代号 g1）' '缺口但不欠账，仍然报对齐'
    Assert-Match (Get-InitSaid) '仍有缺口' '同时说了还有缺口'
}

Test '房间还在初始化：等到就绪再发库初始化请求' {
    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitBecomeReady = @(7352)
    $script:InitReply = '{"enqueued":[{"dbnum":7352}],"warnings":[]}'
    $script:InitHealthQueue = New-HealthQueue @($loadingRoom, $edgeRoom, $readyRoom)
    $script:InitHealthBody = $readyRoom
    Invoke-Init $initCfg $initState @(7352)
    Assert-Equal 1 @($script:InitPosted).Count '等完才发了一次'
    Assert-NotMatch $script:InitPosted[0] 'allow_degraded_rooms' '没确认缺口时不带这个字段'
    Assert-Match (Get-InitSaid) '阶段 spatial-tree' '等的时候说了阶段'
    Assert-Match (Get-InitSaid) 'edge-recompute 1/4' '边还在重算时也接着等'
    Assert-Match (Get-InitSaid) '房间归属自动计算已对齐（房间数 6，代号 gen-a）' '就绪之后报了对齐'
    Assert-True ($script:InitSleeps -ge 2) "加载和边重算各等了一圈（$($script:InitSleeps)）"
}

Test '后端算不了房间：照常初始化，并说明这次不算房间' {
    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitBecomeReady = @(7352)
    $script:InitReply = '{"enqueued":[{"dbnum":7352}],"warnings":[]}'
    $script:InitHealthBody = $unsupportedRoom
    Invoke-Init $initCfg $initState @(7352)
    Assert-Equal 1 @($script:InitPosted).Count '发了初始化请求'
    Assert-Match (Get-InitSaid) '这个后端算不了房间（project_hd/project_hh feature is absent）' '说了算不了房间，并带出后端给的原因'
    Assert-Match (Get-InitSaid) '✓ 初始化完成' '库初始化做完了'
    Assert-NotMatch (Get-InitSaid) '房间归属自动计算已对齐' '不算房间，就不报对齐'

    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitBecomeReady = @(7352)
    $script:InitReply = '{"enqueued":[{"dbnum":7352}],"warnings":[]}'
    $script:InitHealthBody = '{"status":"ok","room_build":{"resident":{"status":"unsupported","rooms":0,"registered_panels":0,"panels_ready":0,"problems":[]}}}'
    Invoke-Init $initCfg $initState @(7352)
    Assert-Match (Get-InitSaid) '这个后端算不了房间（后端没有说明原因）' '后端没给原因时也说得清'
}

Test '房间归属还欠着账：先等自动盖章，盖上了再报对齐' {
    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitBecomeReady = @(7352)
    $script:InitReply = '{"enqueued":[{"dbnum":7352}],"warnings":[]}'
    $owing = '{"status":"ok","room_build":{"resident":{"status":"ready","generation":"gen-b","rooms":2,"registered_panels":2,"panels_ready":2,"problems":[]},"alignment_debt":{"resident_generation":"gen-b","owed_dbnums":[{"dbnum":7352}]}}}'
    $clear = '{"status":"ok","room_build":{"resident":{"status":"ready","generation":"gen-b","rooms":2,"registered_panels":2,"panels_ready":2,"problems":[]},"alignment_debt":null}}'
    $script:InitHealthQueue = New-HealthQueue @($clear, $owing, $clear)
    $script:InitHealthBody = $clear
    Invoke-Init $initCfg $initState @(7352)
    Assert-Match (Get-InitSaid) '房间归属自动计算已对齐（房间数 2，代号 gen-b）' '欠账盖上之后报对齐'
    Assert-NotMatch (Get-InitSaid) '仍在欠账里' '盖上了就不报警'
}

Test '房间归属的欠账一直在：说出来，不把库初始化说成失败' {
    Reset-Init
    $script:StackRoomDebtWaitSec = 0
    $script:InitDbnums = @(7352)
    $script:InitBecomeReady = @(7352)
    $script:InitReply = '{"enqueued":[{"dbnum":7352}],"warnings":[]}'
    $owing = '{"status":"ok","room_build":{"resident":{"status":"degraded","generation":"gen-b","rooms":2,"registered_panels":2,"panels_ready":1,"problems":["还差一块"]},"alignment_debt":{"resident_generation":"gen-b","owed_dbnums":[{"dbnum":7352}]}}}'
    $script:InitHealthBody = $owing
    Invoke-Init $initCfg $initState @(7352) -AllowDegradedRooms
    Assert-Match (Get-InitSaid) '✓ 初始化完成' '库本身做完了'
    Assert-Match (Get-InitSaid) '仍在欠账里：7352' '点了还欠着的库号'
}

Test '队列处于暂停状态（部署面板默认站点）：先临时恢复出队，初始化完成后自动暂停回去' {
    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitBecomeReady = @(7352)
    $script:InitReply = '{"enqueued":[{"dbnum":7352}],"warnings":[]}'
    $pausedHealth = '{"status":"ok","queue_paused":true,"room_build":{"resident":{"status":"ready","generation":"gen-a","rooms":6,"registered_panels":6,"panels_ready":6,"problems":[]}}}'
    $script:InitServiceHealthBody = $pausedHealth
    $script:InitHealthBody = $pausedHealth
    Invoke-Init $initCfg $initState @(7352)
    Assert-Equal @('resume', 'execute', 'pause') @($script:InitPostSeq) '顺序必须是：先 resume，再 execute，最后 pause'
    Assert-Equal 1 @($script:InitPosted).Count '发了一次初始化请求'
    Assert-Match (Get-InitSaid) '先临时恢复出队，初始化完成后再暂停回去' '说明了临时恢复'
    Assert-Match (Get-InitSaid) '✓ 初始化完成' '初始化做完了'
    Assert-Match (Get-InitSaid) '后端任务队列已暂停回去' '结束后暂停回去了'
}

Test '队列暂停时初始化出错或全部跳过：退出前仍经 finally 把队列暂停回去' {
    $pausedHealth = '{"status":"ok","queue_paused":true}'

    # 场景 A：POST /api/v1/update/execute 返回失败
    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitServiceHealthBody = $pausedHealth
    $script:InitHealthBody = $pausedHealth
    $script:InitExecuteOk = $false
    Assert-StackError { Invoke-Init $initCfg $initState @(7352) } 4 '后端没有接受初始化请求' '初始化请求失败' | Out-Null
    Assert-Equal @('resume', 'execute', 'pause') @($script:InitPostSeq) '初始化失败也要把队列暂停回去'

    # 场景 B：所有点名的库都被后端跳过，提前 return
    Reset-Init
    $script:InitDbnums = @(6003)
    $script:InitServiceHealthBody = $pausedHealth
    $script:InitHealthBody = $pausedHealth
    $script:InitReply = '{"enqueued":[],"warnings":["' + $noFile + '"]}'
    Invoke-Init $initCfg $initState @(6003)
    Assert-Equal @('resume', 'execute', 'pause') @($script:InitPostSeq) '全部跳过提前 return 也要把队列暂停回去'
}

Test '队列暂停但临时恢复接口失败：立停且不发初始化请求，也不再调用暂停' {
    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitServiceHealthBody = '{"status":"ok","queue_paused":true}'
    $script:InitHealthBody = '{"status":"ok","queue_paused":true}'
    $script:InitResumeOk = $false
    Assert-StackError { Invoke-Init $initCfg $initState @(7352) } 4 '临时恢复出队失败' '立停并指明原因' | Out-Null
    Assert-Equal @('resume') @($script:InitPostSeq) '只试了 resume，没有发 execute 也没有发 pause'
    Assert-Equal 0 @($script:InitPosted).Count '没有把批次排进已暂停的队列'
}

Test '队列未暂停（含部署面板已先恢复、或房间等待期间被恢复）：不发 resume 也不发 pause' {
    # 场景 A：queue_paused=false
    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitBecomeReady = @(7352)
    $script:InitReply = '{"enqueued":[{"dbnum":7352}],"warnings":[]}'
    $script:InitServiceHealthBody = '{"status":"ok","queue_paused":false}'
    $script:InitHealthBody = '{"status":"ok","queue_paused":false}'
    Invoke-Init $initCfg $initState @(7352)
    Assert-Equal @('execute') @($script:InitPostSeq) '队列开着时不碰 resume/pause'

    # 场景 B：开始时暂停，但等房间就绪后已经变成 queue_paused=false（以最新状态为准）
    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitBecomeReady = @(7352)
    $script:InitReply = '{"enqueued":[{"dbnum":7352}],"warnings":[]}'
    $script:InitServiceHealthBody = '{"status":"ok","queue_paused":true}'
    $loadingPaused = '{"status":"ok","queue_paused":true,"room_build":{"resident":{"status":"loading","phase":"spatial-tree","rooms":0,"registered_panels":0,"panels_ready":0,"problems":[],"progress":{"phase":"spatial-tree","edge_recompute_in_flight":false}}}}'
    $readyUnpaused = '{"status":"ok","queue_paused":false,"room_build":{"resident":{"status":"ready","generation":"gen-a","rooms":6,"registered_panels":6,"panels_ready":6,"problems":[]}}}'
    $script:InitHealthQueue = New-HealthQueue @($loadingPaused, $readyUnpaused)
    $script:InitHealthBody = $readyUnpaused
    Invoke-Init $initCfg $initState @(7352)
    Assert-Equal @('execute') @($script:InitPostSeq) '房间就绪时队列已恢复，就不再重复 resume/pause'
}

Test '点名的库都已初始化：即便队列暂停也不碰队列开关' {
    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitAlreadyReady = @(7352)
    $script:InitServiceHealthBody = '{"status":"ok","queue_paused":true}'
    $script:InitHealthBody = '{"status":"ok","queue_paused":true}'
    Invoke-Init $initCfg $initState @(7352)
    Assert-Equal 0 @($script:InitPostSeq).Count '不需要初始化时不发任何队列或执行请求'
    Assert-Match (Get-InitSaid) '都已经初始化过了，不重复做' '直接确认完成'
}

Test '混合故障：缺库 + blocked + task 失败均记录并跳过，健康库照常完成，队列最后只恢复一次，命令返回退出码 7' {
    Reset-Init
    $script:InitDbnums = @(7352, 8100, 8200)
    $script:InitBecomeReady = @(7352)
    $pausedHealth = '{"status":"ok","queue_paused":true,"room_build":{"resident":{"status":"ready","generation":"gen-a","rooms":2,"registered_panels":2,"panels_ready":2,"problems":[]}}}'
    $script:InitServiceHealthBody = $pausedHealth
    $script:InitHealthBody = $pausedHealth
    $script:InitReply = '{"enqueued":[{"dbnum":7352,"task_id":"t-ok"},{"dbnum":8200,"task_id":"t-bad"}],"blocked":[{"dbnum":8100,"reason":"版本锁冲突"}],"warnings":[]}'
    $script:InitTaskResponses = @{
        't-ok' = '{"task_id":"t-ok","state":"succeeded"}'
        't-bad' = '{"task_id":"t-bad","state":"failed","result":{"batch":{"message":"模型生成异常"}}}'
    }

    & {
        function Read-StackState($Cfg) { return @{ backend = @{ pid = 400; log = 'backend.log' } } }
        function Invoke-Adopt($Cfg, $State, $Persist) { return @() }
        function Test-IsManagedDatabase($Cfg) { return $true }
        function Get-ServiceState($Cfg, $State, $Name) { return @{ State = 'ok'; Title = $Name; Reason = '' } }
        $rc = Invoke-InitCommand $initCfg @(7352, 9999, 8100, 8200)
        Assert-Equal 7 $rc '混合故障存在成功库与跳过库时返回部分完成退出码 7'
    }

    Assert-Equal @(7352) @($script:InitSucceeded) '健康库 7352 记录在成功列表'
    Assert-Equal 3 @($script:InitIssues).Count '缺失 9999、blocked 8100、失败 8200 全部记录'
    Assert-Equal @('preflight', 'enqueue', 'task') @($script:InitIssues | ForEach-Object { $_.Stage }) '失败阶段归因正确'
    Assert-Equal @('resume', 'execute', 'pause') @($script:InitPostSeq) '队列只在整轮全部收敛后 pause 一次'
    Assert-Match (Get-InitSaid) '初始化部分完成' '打印部分完成汇总'
    Assert-Match (Get-InitSaid) '版本锁冲突' '汇总中包含 blocked 原因'
    Assert-Match (Get-InitSaid) '模型生成异常' '汇总中包含任务失败原因'
}

Test '全部点名库均未初始化成功时：Invoke-InitCommand 返回退出码 4' {
    Reset-Init
    $script:InitDbnums = @(8200)
    $script:InitBecomeReady = @()
    $script:InitReply = '{"enqueued":[{"dbnum":8200,"task_id":"t-bad"}],"blocked":[],"warnings":[]}'
    $script:InitTaskResponses = @{
        't-bad' = '{"task_id":"t-bad","state":"failed","error":"解析异常"}'
    }
    & {
        function Read-StackState($Cfg) { return @{ backend = @{ pid = 400; log = 'backend.log' } } }
        function Invoke-Adopt($Cfg, $State, $Persist) { return @() }
        function Test-IsManagedDatabase($Cfg) { return $true }
        function Get-ServiceState($Cfg, $State, $Name) { return @{ State = 'ok'; Title = $Name; Reason = '' } }
        $rc = Invoke-InitCommand $initCfg @(9999, 8200)
        Assert-Equal 4 $rc '无任何库成功时返回退出码 4'
    }
    Assert-Equal 0 @($script:InitSucceeded).Count '无成功库'
    Assert-Equal 2 @($script:InitIssues).Count '两个问题均记入账本'
}

Test '历史失败任务不污染本轮结果：真实命中回退接口且仅忽略旧 finished_at，当前 +08:00 新失败正常捕获' {
    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitBecomeReady = @(7352)
    $script:InitReadyAfterPolls = 2
    $script:InitReply = '{"enqueued":[{"dbnum":7352}],"warnings":[]}'
    $script:InitFailedTasksBody = '{"tasks":[{"task_id":"t-old","dbnum":7352,"finished_at":"2020-01-01T08:00:00+08:00","result":{"batch":{"message":"去年的故障"}}}]}'
    & {
        function Read-StackState($Cfg) { return @{ backend = @{ pid = 400; log = 'backend.log' } } }
        function Invoke-Adopt($Cfg, $State, $Persist) { return @() }
        function Test-IsManagedDatabase($Cfg) { return $true }
        function Get-ServiceState($Cfg, $State, $Name) { return @{ State = 'ok'; Title = $Name; Reason = '' } }
        $rc = Invoke-InitCommand $initCfg @(7352)
        Assert-Equal 0 $rc '历史失败被忽略，本轮正常返回 0'
    }
    Assert-True ($script:InitFailedTasksCalls -ge 1) '确认实际调用了 Get-FailedInitTasks 回退分支'
    Assert-Equal 0 @($script:InitIssues).Count '无错账记录'

    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitBecomeReady = @()
    $script:InitReply = '{"enqueued":[{"dbnum":7352}],"warnings":[]}'
    $freshIso = (Get-Date).AddMinutes(1).ToString('yyyy-MM-ddTHH:mm:sszzz')
    $script:InitFailedTasksBody = '{"tasks":[{"task_id":"t-cur","dbnum":7352,"finished_at":"' + $freshIso + '","result":{"batch":{"message":"当轮真实故障"}}}]}'
    & {
        function Read-StackState($Cfg) { return @{ backend = @{ pid = 400; log = 'backend.log' } } }
        function Invoke-Adopt($Cfg, $State, $Persist) { return @() }
        function Test-IsManagedDatabase($Cfg) { return $true }
        function Get-ServiceState($Cfg, $State, $Name) { return @{ State = 'ok'; Title = $Name; Reason = '' } }
        $rc = Invoke-InitCommand $initCfg @(7352)
        Assert-Equal 4 $rc '当轮新失败正常捕获并返回退出码 4'
    }
    Assert-Match (Get-InitSaid) '当轮真实故障' '捕获并输出当轮错因'
}

Test '前置依赖阻塞：真实 queued 阻塞行经真实 Test-BackendIdle 收敛退出码 7，空/同相/重跑中均不误判' {
    Reset-Init
    $script:InitDbnums = @(7352, 8300, 8400)
    $script:InitBecomeReady = @(7352, 8400)
    $script:InitReadyAfterPolls = 2
    $script:InitReply = '{"enqueued":[{"dbnum":7352,"task_id":"t-ok"},{"dbnum":8300,"task_id":"t-wait"},{"dbnum":8400,"task_id":"t-same"}],"warnings":[]}'
    $script:InitTaskResponses = @{
        't-ok' = '{"task_id":"t-ok","state":"succeeded"}'
        't-wait' = '{"task_id":"t-wait","state":"queued"}'
        't-same' = @('{"task_id":"t-same","state":"queued"}', '{"task_id":"t-same","state":"succeeded"}')
    }
    $script:InitFailedTasksBody = '{"tasks":[]}'
    $script:InitQueueBody = '{"blockers":[{"phase":"meta","dbnum":5100,"message":"系统库 SYST 失败导致阻塞"},{"phase":"design","dbnum":7003,"message":"同相旧错"}],"rows":[{"dbnum":8300,"task_id":"t-wait","state":"queued","phase":"design","blocked_by_phase":"meta","waiting_on":[5100]},{"dbnum":8400,"task_id":"t-same","state":"queued","phase":"design","blocked_by_phase":"design","waiting_on":[7003]}]}'
    & {
        function Test-BackendIdle($Cfg, [int[]]$IgnoreDbnums = @()) {
            $script:InitQueueBody = '{"blockers":[{"phase":"meta","dbnum":5100,"message":"系统库 SYST 失败导致阻塞"},{"phase":"design","dbnum":7003,"message":"同相旧错"}],"rows":[{"dbnum":8300,"task_id":"t-wait","state":"queued","phase":"design","blocked_by_phase":"meta","waiting_on":[5100]}]}'
            & $script:OrigTestBackendIdle $Cfg $IgnoreDbnums
        }
        function Read-StackState($Cfg) { return @{ backend = @{ pid = 400; log = 'backend.log' } } }
        function Invoke-Adopt($Cfg, $State, $Persist) { return @() }
        function Test-IsManagedDatabase($Cfg) { return $true }
        function Get-ServiceState($Cfg, $State, $Name) { return @{ State = 'ok'; Title = $Name; Reason = '' } }
        $rc = Invoke-InitCommand $initCfg @(7352, 8300, 8400)
        Assert-Equal 7 $rc '真实 Test-BackendIdle 忽略滞留 queued 阻塞行并收敛返回 7'
    }
    Assert-True ($script:InitQueueCalls -ge 1) '确认实际查了队列'
    Assert-Equal @(7352, 8400) @($script:InitSucceeded) '8400 不被同相 design blocker 误杀'
    Assert-Equal @('prerequisite') @($script:InitIssues | ForEach-Object { $_.Stage }) '仅 8300 阻塞归因为 prerequisite'
    Assert-Match (Get-InitSaid) 'SYST 失败导致阻塞' '输出阻塞原因'

    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitBecomeReady = @(7352)
    $script:InitReadyAfterPolls = 2
    $script:InitReply = '{"enqueued":[{"dbnum":7352,"task_id":"t-ok"}],"warnings":[]}'
    $script:InitTaskResponses = @{ 't-ok' = @('{"task_id":"t-ok","state":"queued"}', '{"task_id":"t-ok","state":"succeeded"}') }
    $script:InitQueueBody = '{"blockers":[],"rows":[{"dbnum":7352,"task_id":"t-ok","state":"queued","phase":"design","blocked_by_phase":"meta","waiting_on":[5100]}]}'
    & {
        function Read-StackState($Cfg) { return @{ backend = @{ pid = 400; log = 'backend.log' } } }
        function Invoke-Adopt($Cfg, $State, $Persist) { return @() }
        function Test-IsManagedDatabase($Cfg) { return $true }
        function Get-ServiceState($Cfg, $State, $Name) { return @{ State = 'ok'; Title = $Name; Reason = '' } }
        $rc = Invoke-InitCommand $initCfg @(7352)
        Assert-Equal 0 $rc 'blockers 为空时正常系统库等待不误判阻塞，返回 0'
    }
    Assert-True ($script:InitQueueCalls -ge 1) '确认首轮实际查了空 blockers 队列'
    Assert-Equal 0 @($script:InitIssues).Count '空 blockers 不记错账'

    Reset-Init
    $script:InitDbnums = @(7352)
    $script:InitBecomeReady = @(7352)
    $script:InitReadyAfterPolls = 2
    $script:InitReply = '{"enqueued":[{"dbnum":7352,"task_id":"t-ok"}],"warnings":[]}'
    $script:InitTaskResponses = @{ 't-ok' = @('{"task_id":"t-ok","state":"queued"}', '{"task_id":"t-ok","state":"succeeded"}') }
    $script:InitQueueBody = '{"blockers":[{"phase":"meta","dbnum":5100,"message":"临时失败重试中"}],"rows":[{"dbnum":5100,"task_id":"t-meta","state":"queued","phase":"meta"},{"dbnum":7352,"task_id":"t-ok","state":"queued","phase":"design","blocked_by_phase":"meta","waiting_on":[5100]}]}'
    & {
        function Read-StackState($Cfg) { return @{ backend = @{ pid = 400; log = 'backend.log' } } }
        function Invoke-Adopt($Cfg, $State, $Persist) { return @() }
        function Test-IsManagedDatabase($Cfg) { return $true }
        function Get-ServiceState($Cfg, $State, $Name) { return @{ State = 'ok'; Title = $Name; Reason = '' } }
        $rc = Invoke-InitCommand $initCfg @(7352)
        Assert-Equal 0 $rc 'meta 相仍有活跃行重试时不误杀 7352'
    }
    Assert-Equal 0 @($script:InitIssues).Count 'meta 重试期不记错账'
}

Test '任务终态 yielded 自动记录并跳过继续' {
    Reset-Init
    $script:InitDbnums = @(7352, 8500)
    $script:InitBecomeReady = @(7352)
    $script:InitReply = '{"enqueued":[{"dbnum":7352,"task_id":"t-ok"},{"dbnum":8500,"task_id":"t-yield"}],"warnings":[]}'
    $script:InitTaskResponses = @{
        't-ok' = '{"task_id":"t-ok","state":"succeeded"}'
        't-yield' = '{"task_id":"t-yield","state":"yielded"}'
    }
    & {
        function Read-StackState($Cfg) { return @{ backend = @{ pid = 400; log = 'backend.log' } } }
        function Invoke-Adopt($Cfg, $State, $Persist) { return @() }
        function Test-IsManagedDatabase($Cfg) { return $true }
        function Get-ServiceState($Cfg, $State, $Name) { return @{ State = 'ok'; Title = $Name; Reason = '' } }
        $rc = Invoke-InitCommand $initCfg @(7352, 8500)
        Assert-Equal 7 $rc 'yielded 任务自动跳过返回 7'
    }
    Assert-Equal @(8500) @($script:InitIssues | ForEach-Object { $_.Dbnum }) 'yielded 库记入错账'
}

Test 'H1：dbnums 先亮 initialized=true 时仍以任务终态为准，捕获 running->partial/failed 返回 7' {
    Reset-Init
    $script:InitDbnums = @(7352, 8600, 8700)
    $script:InitBecomeReady = @(7352, 8600, 8700)
    $script:InitReadyAfterPolls = 1
    $script:InitReply = '{"enqueued":[{"dbnum":7352,"task_id":"t-ok"},{"dbnum":8600,"task_id":"t-part"},{"dbnum":8700,"task_id":"t-fail"}],"warnings":[]}'
    $script:InitTaskResponses = @{
        't-ok'   = @('{"task_id":"t-ok","state":"running"}', '{"task_id":"t-ok","state":"succeeded"}')
        't-part' = @('{"task_id":"t-part","state":"running"}', '{"task_id":"t-part","state":"partial","error":"部分模型根 3/10 失败"}')
        't-fail' = @('{"task_id":"t-fail","state":"running"}', '{"task_id":"t-fail","state":"failed","result":{"batch":{"message":"model_gen 阶段崩溃"}}}')
    }
    & {
        function Read-StackState($Cfg) { return @{ backend = @{ pid = 400; log = 'backend.log' } } }
        function Invoke-Adopt($Cfg, $State, $Persist) { return @() }
        function Test-IsManagedDatabase($Cfg) { return $true }
        function Get-ServiceState($Cfg, $State, $Name) { return @{ State = 'ok'; Title = $Name; Reason = '' } }
        $rc = Invoke-InitCommand $initCfg @(7352, 8600, 8700)
        Assert-Equal 7 $rc '即使 dbnums 先行 initialized=true，仍等待任务终态并准确返回退出码 7'
    }
    Assert-Equal @(7352) @($script:InitSucceeded) '仅 t-ok 进入成功列表'
    Assert-Equal @(8600, 8700) @($script:InitIssues | ForEach-Object { $_.Dbnum }) 'partial 与 model_gen 失败全部记入错账'
    Assert-Match (Get-InitSaid) '部分模型根 3/10 失败' '输出 partial 原因'
    Assert-Match (Get-InitSaid) 'model_gen 阶段崩溃' '输出 model_gen 失败原因'
}

Test 'M1：同相 design blocker 命中当前库及被挡 meta sibling 不误抑制阻塞检出' {
    Reset-Init
    $script:InitDbnums = @(7352, 8300, 8400)
    $script:InitBecomeReady = @(7352)
    $script:InitReply = '{"enqueued":[{"dbnum":7352,"task_id":"t-ok"},{"dbnum":8300,"task_id":"t-wait"},{"dbnum":8400,"task_id":"t-self"}],"warnings":[]}'
    $script:InitTaskResponses = @{
        't-ok'   = '{"task_id":"t-ok","state":"succeeded"}'
        't-wait' = '{"task_id":"t-wait","state":"queued"}'
        't-self' = '{"task_id":"t-self","state":"queued"}'
    }
    $script:InitQueueBody = '{"blockers":[{"phase":"meta","dbnum":5100,"message":"SYST 解析异常"},{"phase":"design","dbnum":8400,"message":"当前设计库前置版本锁定"}],"rows":[{"dbnum":5101,"task_id":"t-5101","state":"queued","phase":"meta","blocked_by_phase":"meta"},{"dbnum":8300,"task_id":"t-wait","state":"queued","phase":"design","blocked_by_phase":"meta","waiting_on":[5100]},{"dbnum":8400,"task_id":"t-self","state":"queued","phase":"design","blocked_by_phase":"design","waiting_on":[8400]}]}'
    & {
        function Test-BackendIdle($Cfg, [int[]]$IgnoreDbnums = @()) {
            $script:InitQueueBody = '{"blockers":[],"rows":[]}'
            & $script:OrigTestBackendIdle $Cfg $IgnoreDbnums
        }
        function Read-StackState($Cfg) { return @{ backend = @{ pid = 400; log = 'backend.log' } } }
        function Invoke-Adopt($Cfg, $State, $Persist) { return @() }
        function Test-IsManagedDatabase($Cfg) { return $true }
        function Get-ServiceState($Cfg, $State, $Name) { return @{ State = 'ok'; Title = $Name; Reason = '' } }
        $rc = Invoke-InitCommand $initCfg @(7352, 8300, 8400)
        Assert-Equal 7 $rc '同相目标库与被挡 meta sibling 均即时检出阻塞并返回 7'
    }
    Assert-Equal @(7352) @($script:InitSucceeded) '仅 7352 成功'
    Assert-Equal @(8300, 8400) @($script:InitIssues | ForEach-Object { $_.Dbnum }) '8300 与 8400 均检出前置阻塞'
    Assert-Match (Get-InitSaid) '当前设计库前置版本锁定' '同相阻塞原因输出'
}
