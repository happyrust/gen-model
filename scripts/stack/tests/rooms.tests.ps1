# 房间参照模型：重建命令的轮询、失败出口，以及 status 的 JSON 里多出来的 rooms 字段。
# 全用假的应答，一个请求都不真发。
# 后半是带回执的后端（「先清后建」的版本）：阶段按回执走，成败按回执判。

$script:RoomSaid = New-Object System.Collections.ArrayList
$script:RoomQueue = New-Object System.Collections.Queue
$script:RoomHealth = @{ Ok = $true; Json = (ConvertFrom-JsonSafe '{"status":"ok","mode":"normal"}'); Reason = '' }
function Say([string]$Text = '', [string]$Color = '') { [void]$script:RoomSaid.Add($Text) }
function Start-Sleep { param([double]$Milliseconds = 0, [double]$Seconds = 0) }
function Test-ServiceHealth($Cfg, [string]$Name) { return $script:RoomHealth }
function Invoke-StackHttp([string]$Method, [string]$Url, [string]$BodyJson = '', [int]$TimeoutSec = 5) {
    if ($script:RoomQueue.Count -eq 0) { throw "没有预备应答：$Method $Url" }
    return $script:RoomQueue.Dequeue()
}
function Get-RoomSaid { return ($script:RoomSaid -join "`n") }
function Reset-Room {
    $script:RoomSaid.Clear()
    $script:RoomQueue.Clear()
    $script:RoomHealth = @{ Ok = $true; Json = (ConvertFrom-JsonSafe '{"status":"ok","mode":"normal"}'); Reason = '' }
}
function Add-Http([int]$Status, [string]$Body) {
    $ok = ($Status -ge 200 -and $Status -lt 300)
    $err = ''
    if (-not $ok) { $err = "HTTP $Status" }
    $script:RoomQueue.Enqueue(@{ Ok = $ok; Status = $Status; Body = $Body; Bytes = $Body.Length; Error = $err })
}
function New-Resident([string]$Status, [string]$Phase, [bool]$Edge, [int]$Done, [int]$Total, [string]$Generation, [int]$RoomCount, [int]$Panels, [string]$Reason) {
    $edgeText = 'false'
    if ($Edge) { $edgeText = 'true' }
    $extra = ',"problems":[]'
    if ($Reason) { $extra = ',"last_failure":{"reason":"' + $Reason + '","at":"2026-11-14T00:00:00Z"},"problems":["' + $Reason + '"]' }
    $gen = ''
    if ($Generation) { $gen = ',"generation":"' + $Generation + '"' }
    return '{"status":"ok","room_build":{"resident":{"status":"' + $Status + '","phase":"' + $Phase + '"' + $gen + ',"rooms":' + $RoomCount + ',"registered_panels":' + $Panels + ',"panels_ready":' + $Panels + $extra + ',"progress":{"phase":"' + $Phase + '","edge_recompute_in_flight":' + $edgeText + ',"dbnums_done":' + $Done + ',"dbnums_total":' + $Total + '}}}}'
}
$roomCfg = @{ Name = 'Sample'; Backend = @{ Port = 51022 }; Timeouts = @{ InitSec = 30 } }

Test 'rooms-rebuild：source-snapshot → mesh-warm → edge-recompute → ready' {
    Reset-Room
    Add-Http 202 '{"status":"accepted","phase":"source-snapshot"}'
    Add-Http 200 (New-Resident 'loading' 'source-snapshot' $false 0 3 '' 0 0 '')
    Add-Http 200 (New-Resident 'loading' 'mesh-warm' $false 0 3 '' 0 0 '')
    Add-Http 200 (New-Resident 'loading' 'edge-recompute' $true 1 3 '' 2 4 '')
    Add-Http 200 (New-Resident 'ready' '' $false 3 3 'g1' 4 8 '')
    $code = Invoke-RoomsRebuild $roomCfg @{}
    Assert-Equal 0 $code '退出码 0'
    $text = Get-RoomSaid
    Assert-Match $text '已请求重建房间模型（阶段 source-snapshot）' '接受了请求'
    Assert-Match $text '房间重建：source-snapshot' '看到了 source-snapshot'
    Assert-Match $text '房间重建：mesh-warm' '看到了 mesh-warm'
    Assert-Match $text '房间重建：edge-recompute 1/3' '边重算带了库进度'
    Assert-Match $text '✓ 房间模型已就绪（房间数 4，面板 8/8，代号 g1）' '完成时报了房间数和面板数'
}

Test 'rooms-rebuild：409 updating 接着看进度；unsupported 和设置模式直接停' {
    Reset-Room
    Add-Http 409 '{"code":"updating","message":"已有重建在跑"}'
    Add-Http 200 (New-Resident 'loading' 'mesh-warm' $false 0 1 '' 0 0 '')
    Add-Http 200 (New-Resident 'ready' '' $false 1 1 'g2' 1 1 '')
    $code = Invoke-RoomsRebuild $roomCfg @{}
    Assert-Equal 0 $code '接着看完，退出码 0'
    Assert-Match (Get-RoomSaid) '已经在跑' '说明了后端已经在重建'
    Assert-Match (Get-RoomSaid) '房间模型已就绪（房间数 1，面板 1/1，代号 g2）' '最后仍报到就绪'

    Reset-Room
    Add-Http 409 '{"code":"unsupported","message":"本进程没有房间体制（编译时没有 project_hd / project_hh 特性）"}'
    Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '这个后端算不了房间，没法重建房间模型：本进程没有房间体制' '后端算不了房间就停，并带出后端给的原因' | Out-Null

    Reset-Room
    Add-Http 409 '{"code":"unsupported"}'
    Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '没法重建房间模型：后端没有说明原因' '后端没给原因时也说得清' | Out-Null

    Reset-Room
    $script:RoomHealth = @{ Ok = $true; Json = (ConvertFrom-JsonSafe '{"mode":"setup"}'); Reason = '' }
    Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '设置模式' '设置模式不重建' | Out-Null
    Assert-Equal 0 $script:RoomQueue.Count '设置模式没有去请求重建'

    Reset-Room
    $script:RoomHealth = @{ Ok = $false; Json = $null; Reason = '没有应答' }
    Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '没法重建房间模型' '后端不健康就停' | Out-Null
}

Test 'rooms-rebuild：重建过程中被挡住，带原因退出' {
    Reset-Room
    Add-Http 202 '{"status":"accepted","phase":"source-snapshot"}'
    Add-Http 200 (New-Resident 'blocked' 'mesh-warm' $false 0 2 '' 0 0 '网格暖不起来')
    Assert-StackError { Invoke-RoomsRebuild $roomCfg @{ backend = @{ log = 'backend.log' } } } 4 '网格暖不起来' '挡住了并带出原因' | Out-Null
    Assert-Match (Get-RoomSaid) '网格暖不起来' '失败原因打在输出里'
}

Test 'status 的 JSON 在原有字段上多一个 rooms；没有 resident 时 rooms 为 null' {
    $row = @{ Name = 'backend'; Title = '后端'; State = 'ok'; Port = 51022; Pid = 4; Version = 'v'; Detail = '已连数据库'; Reason = ''; Next = ''; Checked = 'health'; Log = 'b.log'; MemGb = 1.25 }
    $health = ConvertFrom-JsonSafe (New-Resident 'ready' 'idle' $false 0 0 'g1' 4 8 '')
    $doc = New-StackStatusDocument @{ Name = 'Sample' } @($row) $health
    Assert-Equal 'Sample' $doc.name '原来的 name 还在'
    Assert-Equal 'backend' @($doc.services)[0].name 'services 还在'
    Assert-Equal 'ok' @($doc.services)[0].state 'services.state 还在'
    Assert-Equal 'ready' $doc.rooms.status '加上了 rooms.status'
    Assert-Equal 8 $doc.rooms.registered_panels '面板总数用 registered_panels'
    Assert-Equal 4 $doc.rooms.rooms '房间数'
    Assert-Equal 'g1' $doc.rooms.generation '代号'

    $empty = New-StackStatusDocument @{ Name = 'Sample' } @($row) (ConvertFrom-JsonSafe '{"status":"ok"}')
    Assert-Equal 'backend' @($empty.services)[0].name '没有房间状态时 services 仍在'
    Assert-Equal $null $empty.rooms '没有 resident 时 rooms 为 null'

    $script:RoomSaid.Clear()
    Show-RoomStatusLine (Get-RoomInitState $health)
    Assert-Match (Get-RoomSaid) '房间参照模型：ready' '人看的状态里有房间一行'
    Assert-Match (Get-RoomSaid) '房间 4' '人看的状态里有房间数'
    Assert-Match (Get-RoomSaid) '面板 8/8' '人看的状态里有面板数'
    Assert-Match (Get-RoomSaid) '代号 g1' '人看的状态里有代号'
}

# ───────────── 带回执的后端（「先清后建」的版本） ─────────────
# 应答按真后端的样子拼：resident 里没有 phase 和 problems 两格，走到哪一步在 progress.phase；
# initialization.room_bootstrap.stage 在后端启动之后一直是 complete；回执在 room_build.reinit。
# 回执的开始时刻是「哪一趟」的标识，这里多数用 A、B、C 这样的字样（两种 PowerShell 读出来一样）。
function New-Receipt([string]$State, [string]$Stage, [string]$StartedAt, [string]$Extra = '') {
    return '{"state":"' + $State + '","stage":"' + $Stage + '","trigger":"rooms_rebuild","started_at":"' + $StartedAt + '"' + $Extra + '}'
}
function New-Progress([string]$Phase, [bool]$Edge = $false, [int]$Done = 0, [int]$Total = 0, [int]$PanelsDone = 0, [int]$PanelsTotal = 0) {
    $edgeText = 'false'
    if ($Edge) { $edgeText = 'true' }
    return '{"phase":"' + $Phase + '","files_done":0,"files_total":29,"meshes_done":0,"meshes_total":0,"meshes_failed":0,"panels_done":' + $PanelsDone + ',"panels_total":' + $PanelsTotal + ',"dbnums_done":' + $Done + ',"dbnums_total":' + $Total + ',"edge_recompute_in_flight":' + $edgeText + '}'
}
# $Receipt 不给：一次都没做过的样子（回执那一格在、值是 null）。给 '-'：没有那一格（老后端）。
function New-ReinitHealth([string]$Status, [string]$Progress, [string]$Receipt = '', [int]$RoomCount = 215, [int]$Panels = 230, [string]$Generation = 'g2', [string]$Bootstrap = '{"status":"ready","stage":"complete"}') {
    $reinit = ',"reinit":null'
    if ($Receipt -eq '-') { $reinit = '' }
    elseif ($Receipt) { $reinit = ',"reinit":' + $Receipt }
    $gen = ''
    if ($Generation) { $gen = ',"generation":"' + $Generation + '"' }
    return '{"status":"ok","initialization":{"room_bootstrap":' + $Bootstrap + '},"room_build":{"resident":{"status":"' + $Status + '"' + $gen + ',"rooms":' + $RoomCount + ',"registered_panels":' + $Panels + ',"panels_ready":' + $Panels + ',"progress":' + $Progress + '}' + $reinit + '}}'
}
function Set-RoomBefore([string]$HealthJson) {
    $script:RoomHealth = @{ Ok = $true; Json = (ConvertFrom-JsonSafe $HealthJson); Reason = '' }
}
function Assert-RoomSaid([string[]]$Expected, [string]$What) {
    Assert-Equal ($Expected -join "`n") (Get-RoomSaid) $What
}
# 回执里头四格之外的部分：做成的一趟、重启后读回来的一趟、启动补齐正在做的一趟、启动补齐做完的一趟
$reinitDone = ',"finished_at":"2026-11-18T18:14:13.156+08:00","duration_ms":166660,"persisted":true,"clear_committed":true,"cleared_before":false,"generate":{"rooms":215,"panels":230,"funnel":{"candidates":7339,"keyword_hits":215,"compliant":215}},"recompute":{"targets":29,"succeeded":29,"failed":0,"relations":72265,"libraries":[]}'
$reinitReadBack = ',"error":"进程在这一次做完之前没了（重启后从库里读回）","persisted":true,"clear_committed":true,"cleared_before":false'
$reinitCompleting = $reinitReadBack + ',"startup":{"at":"2026-11-18T18:20:00+08:00","action":"recompute","duration_ms":null,"error":null}'
$reinitCompleted = ',"duration_ms":9000,"persisted":true,"clear_committed":true,"cleared_before":false,"generate":{"rooms":215,"panels":230},"recompute":{"targets":29,"succeeded":29,"failed":0,"libraries":[]},"startup":{"at":"2026-11-18T18:20:00+08:00","action":"recompute","duration_ms":155000,"error":null}'
# 空闲时的装载进度（停在最后一步、旗已放下）；后端刚起来、还在启动自检时的那一格；触发被接受的应答
$reinitIdle = New-Progress 'edge-recompute' $false 29 29
$reinitRestarting = '{"status":"initializing","stage":null}'
$reinitAccepted = '{"status":"accepted","phase":"clear"}'
# 触发之前看到的：上一趟（A）做成了
$reinitBeforeA = New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'succeeded' 'done' 'A' $reinitDone) 215 230 'g1'

Test 'rooms-rebuild（带回执）：五个阶段按回执走，回执收尾、逐库重算的旗放下才报完成' {
    Reset-Room
    Set-RoomBefore $reinitBeforeA
    Add-Http 202 $reinitAccepted
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'clear') (New-Receipt 'running' 'clear' 'B') 215 230 'g1')
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'source-snapshot') (New-Receipt 'running' 'source-snapshot' 'B') 0 0 '')
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'panel-generate' $false 0 0 107 230) (New-Receipt 'running' 'panel-generate' 'B') 0 0 '')
    # 新模型已经换上（ready）、逐库重算的旗还没竖起来的那一下：回执还在跑，不能报完成
    Add-Http 200 (New-ReinitHealth 'ready' (New-Progress 'edge-recompute' $false 0 29) (New-Receipt 'running' 'edge-recompute' 'B'))
    Add-Http 200 (New-ReinitHealth 'ready' (New-Progress 'edge-recompute' $true 24 29) (New-Receipt 'running' 'edge-recompute' 'B'))
    # 回执收尾了、旗还没放下：再等一轮
    Add-Http 200 (New-ReinitHealth 'ready' (New-Progress 'edge-recompute' $true 29 29) (New-Receipt 'succeeded' 'done' 'B' $reinitDone))
    Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'succeeded' 'done' 'B' $reinitDone))
    $code = Invoke-RoomsRebuild $roomCfg @{}
    Assert-Equal 0 $code '退出码 0'
    Assert-Equal 0 $script:RoomQueue.Count '七次应答都看完了才下结论'
    Assert-RoomSaid @(
        '重建房间参照模型'
        '  已请求重建房间模型（阶段 clear）'
        '  房间重建：clear'
        '  房间重建：source-snapshot'
        '  房间重建：panel-generate 面板 107/230'
        '  房间重建：edge-recompute 0/29'
        '  房间重建：edge-recompute 24/29'
        '  房间重建：edge-recompute 29/29'
        '  ✓ 房间模型已就绪（房间数 215，面板 230/230，代号 g2）'
        '    这一趟：215 间房、230 块面板、重算 29 个库、用时 2 分 46 秒'
    ) '一步一行（没有启动自检留下的 complete），完成后带上回执里的那一句'
}

Test 'rooms-rebuild（带回执）：回执说失败就报失败并带原因，哪怕房间状态看着是好的' {
    # 清理之前就停了：旧模型还在，状态一直是 ready——只看状态会当成做完了
    Reset-Room
    Set-RoomBefore $reinitBeforeA
    Add-Http 202 $reinitAccepted
    Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'failed' 'clear' 'B' ',"error":"重算清单的来源「有模型行的库」读不出来：连接断了","persisted":true,"clear_committed":false,"cleared_before":false') 215 230 'g1')
    $message = Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '' '清理之前失败'
    Assert-Equal '房间模型重建失败：重算清单的来源「有模型行的库」读不出来：连接断了。这一次在清掉旧数据之前就停了，原有的房间数据没有动。' $message '原因和「旧数据没动」都说了'
    Assert-NotMatch (Get-RoomSaid) '已就绪' '没有报完成'

    # 清理之后失败：数据已经清掉，要说清楚没补齐、怎么补
    Reset-Room
    Set-RoomBefore $reinitBeforeA
    Add-Http 202 $reinitAccepted
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'source-snapshot') (New-Receipt 'running' 'source-snapshot' 'B' ',"clear_committed":true') 0 0 '')
    Add-Http 200 (New-ReinitHealth 'blocked' (New-Progress 'source-snapshot') (New-Receipt 'failed' 'source-snapshot' 'B' ',"error":"重新生成房间模型失败：设计文件读不出来","persisted":true,"clear_committed":true,"cleared_before":false') 0 0 '')
    $message = Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '' '清理之后失败'
    Assert-Equal '房间模型重建失败：重新生成房间模型失败：设计文件读不出来。房间数据已经清掉、没有补齐。处理好原因后再运行一次 stack rooms-rebuild；后端重启时也会自动补齐。' $message '说了数据已清、怎么补'
    Assert-RoomSaid @(
        '重建房间参照模型'
        '  已请求重建房间模型（阶段 clear）'
        '  房间重建：source-snapshot'
    ) '失败那一下不再多打一行阶段'
}

Test 'rooms-rebuild（带回执）：做完了但有库的房间关系没算成，报失败并点名' {
    $partial = ',"duration_ms":166660,"persisted":true,"clear_committed":true,"cleared_before":false,"generate":{"rooms":215,"panels":230},"recompute":{"targets":29,"succeeded":28,"failed":1,"libraries":[{"dbnum":7997,"stamped":false,"detail":"读模型行超时"},{"dbnum":8000,"stamped":true,"detail":""}]}'
    Reset-Room
    Set-RoomBefore $reinitBeforeA
    Add-Http 202 $reinitAccepted
    # 逐库重算的旗还竖着：等它放下再下结论
    Add-Http 200 (New-ReinitHealth 'ready' (New-Progress 'edge-recompute' $true 29 29) (New-Receipt 'succeeded' 'done' 'B' $partial))
    Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'succeeded' 'done' 'B' $partial))
    $message = Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '' '有库没算成'
    Assert-Equal '房间模型重建没有做全：1 个库的房间关系没算成。没算成的库：7997（读模型行超时）。处理好原因后再运行一次 stack rooms-rebuild。' $message '点了名，带了原因和下一步'
    Assert-Equal 0 $script:RoomQueue.Count '旗放下之后才下的结论'
    Assert-NotMatch (Get-RoomSaid) '已就绪' '没有报完成'

    # 没算成的库多：只点前三个，说总数
    $many = Get-RoomReinitReceipt (ConvertFrom-JsonSafe (New-Receipt 'succeeded' 'done' 'B' ',"recompute":{"targets":29,"succeeded":24,"failed":5,"libraries":[{"dbnum":1,"stamped":false},{"dbnum":2,"stamped":true},{"dbnum":3,"stamped":false,"detail":"超时"},{"dbnum":4,"stamped":false},{"dbnum":5,"stamped":false},{"dbnum":6,"stamped":false}]}'))
    Assert-Equal '房间模型重建没有做全：5 个库的房间关系没算成。没算成的库：1、3（超时）、4 等 5 个。处理好原因后再运行一次 stack rooms-rebuild。' (Format-RoomReinitFailure $many) '多于三个时点三个、说总数'
}

Test 'rooms-rebuild（带回执）：后端中途重启，等它启动补齐；补齐一直没开张就报被中断' {
    Reset-Room
    Set-RoomBefore $reinitBeforeA
    Add-Http 202 $reinitAccepted
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'source-snapshot') (New-Receipt 'running' 'source-snapshot' 'B' ',"clear_committed":true') 0 0 '')
    # 后端没了又起来：先是连不上，再是还没有房间状态，然后在装载模型（回执读回来是「被中断」）
    Add-Http 0 ''
    Add-Http 200 '{"status":"ok"}'
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'spatial-tree') (New-Receipt 'interrupted' 'source-snapshot' 'B' $reinitReadBack) 0 0 '' $reinitRestarting)
    # 模型装好了、补齐还没开张的那一下
    Add-Http 200 (New-ReinitHealth 'ready' (New-Progress 'mesh-warm') (New-Receipt 'interrupted' 'source-snapshot' 'B' $reinitReadBack))
    # 补齐在做：回执还是「被中断」，补齐那一节开了张；做完改记成「启动时补齐」
    Add-Http 200 (New-ReinitHealth 'ready' (New-Progress 'edge-recompute' $true 3 29) (New-Receipt 'interrupted' 'edge-recompute' 'B' $reinitCompleting))
    Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'completed_at_startup' 'done' 'B' $reinitCompleted))
    $code = Invoke-RoomsRebuild $roomCfg @{}
    Assert-Equal 0 $code '补齐做成，退出码 0'
    Assert-Equal 0 $script:RoomQueue.Count '一直等到补齐收尾'
    Assert-RoomSaid @(
        '重建房间参照模型'
        '  已请求重建房间模型（阶段 clear）'
        '  房间重建：source-snapshot'
        '  房间重建：spatial-tree'
        '  房间重建：edge-recompute 3/29'
        '  ✓ 房间模型已就绪（房间数 215，面板 230/230，代号 g2）'
        '    这一趟中途被中断，后端重启后已补齐：215 间房、230 块面板、重算 29 个库、重启后补齐用时 2 分 35 秒'
    ) '重启期间接着等，补齐做完按补齐后的回执报'

    # 模型装好了，补齐却一直没开张：多看三眼，然后报被中断
    Reset-Room
    Set-RoomBefore $reinitBeforeA
    Add-Http 202 $reinitAccepted
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'source-snapshot') (New-Receipt 'running' 'source-snapshot' 'B' ',"clear_committed":true') 0 0 '')
    foreach ($i in 1..4) { Add-Http 200 (New-ReinitHealth 'ready' (New-Progress 'mesh-warm') (New-Receipt 'interrupted' 'source-snapshot' 'B' $reinitReadBack) 0 0 'g2') }
    $message = Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '' '补齐一直没开张'
    Assert-Equal '房间模型重建被中断：进程在这一次做完之前没了（重启后从库里读回）。房间数据已经清掉、没有补齐。后端启动时会自动补齐；没有补上就再运行一次 stack rooms-rebuild。' $message '说了数据已清、会自动补、补不上怎么办'
    Assert-Equal 0 $script:RoomQueue.Count '多看了三眼才下结论'
    Assert-NotMatch (Get-RoomSaid) '已就绪' '没有报完成'

    # 补齐做了、没做成
    $startupFailed = Get-RoomReinitReceipt (ConvertFrom-JsonSafe (New-Receipt 'interrupted' 'edge-recompute' 'B' ($reinitReadBack + ',"startup":{"at":"x","action":"recompute","duration_ms":1200,"error":"有 2 个库没算成"}')))
    Assert-Equal $false $startupFailed.Completing '补齐有了结果就不算还在补'
    Assert-Equal '房间模型重建被中断：进程在这一次做完之前没了（重启后从库里读回）。后端重启后的补齐没做成：有 2 个库没算成。房间数据还没补齐，请再运行一次 stack rooms-rebuild。' (Format-RoomReinitFailure $startupFailed) '补齐没做成时说出补齐的原因'
}

Test 'rooms-rebuild（带回执）：409 updating 时接着看的那一趟也按回执判；占着的是别的事就不拿上一趟的回执说事' {
    # 触发之前就有一趟在跑（别处触发的）：接着看它，它失败就报失败
    Reset-Room
    Set-RoomBefore (New-ReinitHealth 'loading' (New-Progress 'panel-generate' $false 0 0 10 230) (New-Receipt 'running' 'panel-generate' 'B' ',"clear_committed":true') 0 0 '')
    Add-Http 409 '{"code":"updating","message":"已有重建在跑"}'
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'panel-generate' $false 0 0 107 230) (New-Receipt 'running' 'panel-generate' 'B' ',"clear_committed":true') 0 0 '')
    Add-Http 200 (New-ReinitHealth 'blocked' (New-Progress 'panel-generate' $false 0 0 107 230) (New-Receipt 'failed' 'panel-generate' 'B' ',"error":"重新生成房间模型失败：面板几何算不出来","persisted":true,"clear_committed":true,"cleared_before":false') 0 0 '')
    $message = Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '' '接着看的那一趟失败了'
    Assert-Equal '房间模型重建失败：重新生成房间模型失败：面板几何算不出来。房间数据已经清掉、没有补齐。处理好原因后再运行一次 stack rooms-rebuild；后端重启时也会自动补齐。' $message '按那一趟的回执报了失败'
    Assert-RoomSaid @(
        '重建房间参照模型'
        '  房间模型正在重建（后端说已经在跑：已有重建在跑），接着看进度。'
        '  房间重建：panel-generate 面板 107/230'
    ) '说明了是接着看，进度照打'

    # 占着的是别的事（比如生成模型之后的逐库重算），回执还是上一趟失败的那一份：不拿它说事，按房间状态判
    Reset-Room
    $oldFailed = New-Receipt 'failed' 'clear' 'A' ',"error":"上一趟的事","persisted":true,"clear_committed":false,"cleared_before":false'
    Set-RoomBefore (New-ReinitHealth 'ready' (New-Progress 'edge-recompute' $true 5 29) $oldFailed)
    Add-Http 409 '{"code":"updating","message":"逐库重算在跑"}'
    Add-Http 200 (New-ReinitHealth 'ready' (New-Progress 'edge-recompute' $true 5 29) $oldFailed)
    Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle $oldFailed)
    $code = Invoke-RoomsRebuild $roomCfg @{}
    Assert-Equal 0 $code '按房间状态判，退出码 0'
    Assert-RoomSaid @(
        '重建房间参照模型'
        '  房间模型正在重建（后端说已经在跑：逐库重算在跑），接着看进度。'
        '  房间重建：edge-recompute 5/29'
        '  ✓ 房间模型已就绪（房间数 215，面板 230/230，代号 g2）'
    ) '没有「这一趟」那一句，也没有把上一趟的失败报出来'

    # 触发之前后端正在给上一趟做启动补齐：接着看的就是它
    Reset-Room
    Set-RoomBefore (New-ReinitHealth 'ready' (New-Progress 'edge-recompute' $true 3 29) (New-Receipt 'interrupted' 'edge-recompute' 'A' $reinitCompleting))
    Add-Http 409 '{"code":"updating","message":"启动补齐在跑"}'
    Add-Http 200 (New-ReinitHealth 'ready' (New-Progress 'edge-recompute' $true 20 29) (New-Receipt 'interrupted' 'edge-recompute' 'A' $reinitCompleting))
    Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'completed_at_startup' 'done' 'A' $reinitCompleted))
    $code = Invoke-RoomsRebuild $roomCfg @{}
    Assert-Equal 0 $code '补齐做成，退出码 0'
    Assert-RoomSaid @(
        '重建房间参照模型'
        '  房间模型正在重建（后端说已经在跑：启动补齐在跑），接着看进度。'
        '  房间重建：edge-recompute 20/29'
        '  ✓ 房间模型已就绪（房间数 215，面板 230/230，代号 g2）'
        '    这一趟中途被中断，后端重启后已补齐：215 间房、230 块面板、重算 29 个库、重启后补齐用时 2 分 35 秒'
    ) '按补齐后的回执报'

    # 接着看的那一趟（B）还没清库后端就重启了，重启后读回的是没见过的更早一趟（Z，当年是做成的）：不拿 Z 的「做成」当结果
    Reset-Room
    Set-RoomBefore (New-ReinitHealth 'loading' (New-Progress 'clear') (New-Receipt 'running' 'clear' 'B') 215 230 'g1')
    Add-Http 409 '{"code":"updating","message":"已有重建在跑"}'
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'spatial-tree') (New-Receipt 'succeeded' 'done' 'Z' $reinitDone) 0 0 '' $reinitRestarting)
    foreach ($i in 1..3) { Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'succeeded' 'done' 'Z' $reinitDone) 215 230 'g1') }
    $message = Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '房间模型重建的结局没法确认' '接着看的那一趟读不到了'
    Assert-NotMatch $message '没有动' '说不准的时候不说旧数据没动'
    Assert-Equal 0 $script:RoomQueue.Count '等模型装好才下的结论'
    Assert-NotMatch (Get-RoomSaid) '已就绪' '没有拿更早一趟的「做成」报完成'
}

Test 'rooms-rebuild（带回执）：这一趟的回执见过又读不到了，不当成做完' {
    # 后端在清掉旧数据之前重启：进行中的回执还没落库，重启后读回的是上一趟的——库里还是上一趟的回执，清理就一定没有提交
    Reset-Room
    Set-RoomBefore $reinitBeforeA
    Add-Http 202 $reinitAccepted
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'clear') (New-Receipt 'running' 'clear' 'B') 215 230 'g1')
    Add-Http 0 ''
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'spatial-tree') (New-Receipt 'succeeded' 'done' 'A' $reinitDone) 0 0 '' $reinitRestarting)
    # 模型装好之后连着三眼都读不到这一趟的回执，才下结论
    foreach ($i in 1..3) { Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'succeeded' 'done' 'A' $reinitDone) 215 230 'g1') }
    $message = Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '' '重启后读回的是上一趟的回执'
    Assert-Equal '房间模型重建被中断：后端中途重启了，这一趟停在清掉旧数据之前（重启之后后端报的还是之前那一趟的回执），库里原有的房间数据没有动。要重建就再运行一次 stack rooms-rebuild。' $message '说了被中断、旧数据没动'
    Assert-Equal 0 $script:RoomQueue.Count '模型装好之后又连看了三眼才下的结论'
    Assert-NotMatch (Get-RoomSaid) '已就绪' '没有报完成'

    # 以前一次都没做过：重启后干脆没有回执。多半是清理没提交，可后端启动时没读出回执也是这个样子——话不说死，直接让再做一次
    Reset-Room
    Set-RoomBefore (New-ReinitHealth 'ready' $reinitIdle '' 215 230 'g1')
    Add-Http 202 $reinitAccepted
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'clear') (New-Receipt 'running' 'clear' 'B') 215 230 'g1')
    foreach ($i in 1..3) { Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle '' 215 230 'g1') }
    $message = Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '' '重启后没有回执'
    Assert-Equal 0 $script:RoomQueue.Count '连着三眼都没有才下的结论'
    Assert-Equal '房间模型重建被中断：后端中途重启了，重启之后查不到这一趟的回执。回执是和清理旧数据一起写进库的，查不到通常说明清理没有提交、库里原有的房间数据没有动；后端启动时没读出回执也会这样，所以请再运行一次 stack rooms-rebuild 把它做完。' $message '两种可能都说了，下一步是再做一次'
    Assert-NotMatch (Get-RoomSaid) '已就绪' '没有报完成'

    # 最后一次读到这一趟时它已经清过库，重启后却报不出它的回执：不能说「没有动」
    $clearedLost = '房间模型重建被中断：后端中途重启了。这一趟已经清掉了旧的房间数据、还没有重建完，重启之后后端却报不出它的回执，补没补齐没法确认。请再运行一次 stack rooms-rebuild 把它做完。'
    Reset-Room
    Set-RoomBefore $reinitBeforeA
    Add-Http 202 $reinitAccepted
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'source-snapshot') (New-Receipt 'running' 'source-snapshot' 'B' ',"clear_committed":true') 0 0 '')
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'spatial-tree') '' 0 0 '' $reinitRestarting)
    foreach ($i in 1..3) { Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle '' 215 230 'g1') }
    $message = Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '' '清过库之后回执没了'
    Assert-Equal $clearedLost $message '说了数据已清、要再做一次'
    Assert-Equal 0 $script:RoomQueue.Count '等模型装好才下的结论'
    Assert-NotMatch (Get-RoomSaid) '已就绪' '没有报完成'
    # 清过库之后报回了上一趟的回执（按理不会有，比如库被还原过）：同样不说「没有动」
    Reset-Room
    Set-RoomBefore $reinitBeforeA
    Add-Http 202 $reinitAccepted
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'source-snapshot') (New-Receipt 'running' 'source-snapshot' 'B' ',"clear_committed":true') 0 0 '')
    foreach ($i in 1..3) { Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'succeeded' 'done' 'A' $reinitDone) 215 230 'g1') }
    $message = Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '' '清过库之后报回了上一趟'
    Assert-Equal $clearedLost $message '清过库就不说旧数据没动'

    # 报的是没见过的另一趟（别处又触发了一次）：这一趟的结局说不准，不说「没有动」
    Reset-Room
    Set-RoomBefore $reinitBeforeA
    Add-Http 202 $reinitAccepted
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'clear') (New-Receipt 'running' 'clear' 'B') 215 230 'g1')
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'panel-generate' $false 0 0 50 230) (New-Receipt 'running' 'panel-generate' 'C' ',"clear_committed":true') 0 0 '')
    foreach ($i in 1..3) { Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'succeeded' 'done' 'C' $reinitDone)) }
    $message = Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '房间模型重建的结局没法确认' '被另一趟顶掉'
    Assert-NotMatch $message '没有动' '说不准的时候不说旧数据没动'
    Assert-Equal 0 $script:RoomQueue.Count '等那一趟落定才下的结论'
    Assert-NotMatch (Get-RoomSaid) '已就绪' '没有报完成'

    # 这一趟已经做完（旗还没放下）才被另一趟顶掉：结局不会再变，照做完报
    Reset-Room
    Set-RoomBefore $reinitBeforeA
    Add-Http 202 $reinitAccepted
    Add-Http 200 (New-ReinitHealth 'ready' (New-Progress 'edge-recompute' $true 29 29) (New-Receipt 'succeeded' 'done' 'B' $reinitDone))
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'clear') (New-Receipt 'running' 'clear' 'C') 215 230 'g2')
    Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'succeeded' 'done' 'C' $reinitDone) 215 230 'g3')
    $code = Invoke-RoomsRebuild $roomCfg @{}
    Assert-Equal 0 $code '这一趟是做成了的'
    Assert-Match (Get-RoomSaid) '这一趟：215 间房、230 块面板、重算 29 个库、用时 2 分 46 秒' '照这一趟最后读到的回执报'
}

Test 'rooms-rebuild（带回执）：后端答应了这一趟，却一眼都没见到它的回执，也不当成做完；老后端照原来的判据' {
    # 刚答应完就重启了：头一眼就是重启后的样子，报的还是上一趟的回执。只看状态会当成做完了
    Reset-Room
    Set-RoomBefore $reinitBeforeA
    Add-Http 202 $reinitAccepted
    Add-Http 0 ''
    Add-Http 200 '{"status":"ok"}'
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'spatial-tree') (New-Receipt 'succeeded' 'done' 'A' $reinitDone) 0 0 '' $reinitRestarting)
    foreach ($i in 1..3) { Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'succeeded' 'done' 'A' $reinitDone) 215 230 'g1') }
    $message = Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '' '一眼都没见到，报的还是上一趟'
    Assert-Equal '房间模型重建被中断：后端中途重启了，这一趟停在清掉旧数据之前（重启之后后端报的还是之前那一趟的回执），库里原有的房间数据没有动。要重建就再运行一次 stack rooms-rebuild。' $message '按被中断报'
    Assert-Equal 0 $script:RoomQueue.Count '等模型装好才下的结论'
    Assert-RoomSaid @(
        '重建房间参照模型'
        '  已请求重建房间模型（阶段 clear）'
        '  房间重建：spatial-tree'
    ) '没有报完成'

    # 以前一次都没做过的后端：重启后没有回执
    Reset-Room
    Set-RoomBefore (New-ReinitHealth 'ready' $reinitIdle '' 215 230 'g1')
    Add-Http 202 $reinitAccepted
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'spatial-tree') '' 0 0 '' $reinitRestarting)
    foreach ($i in 1..3) { Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle '' 215 230 'g1') }
    $message = Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '重启之后查不到这一趟的回执' '一眼都没见到，也没有回执'
    Assert-Match $message '请再运行一次 stack rooms-rebuild 把它做完' '下一步是再做一次'
    Assert-NotMatch (Get-RoomSaid) '已就绪' '没有报完成'

    # 头两眼还是上一趟的样子，这一趟的回执第三眼才出现：不误报被中断，照常跟到做完
    Reset-Room
    Set-RoomBefore $reinitBeforeA
    Add-Http 202 $reinitAccepted
    foreach ($i in 1..2) { Add-Http 200 $reinitBeforeA }
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'panel-generate' $false 0 0 107 230) (New-Receipt 'running' 'panel-generate' 'B' ',"clear_committed":true') 0 0 '')
    Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'succeeded' 'done' 'B' $reinitDone))
    $code = Invoke-RoomsRebuild $roomCfg @{}
    Assert-Equal 0 $code '晚出现的回执照常认'
    Assert-Match (Get-RoomSaid) '这一趟：215 间房、230 块面板、重算 29 个库、用时 2 分 46 秒' '按这一趟的回执报完成'

    # 老后端（健康接口里没有回执那一格）：照原来的判据，状态落定就是做完
    Reset-Room
    Set-RoomBefore (New-ReinitHealth 'ready' $reinitIdle '-' 215 230 'g1')
    Add-Http 202 '{"status":"accepted","phase":"source-snapshot"}'
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'source-snapshot') '-' 0 0 '')
    Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle '-' 215 230 'g2')
    $code = Invoke-RoomsRebuild $roomCfg @{}
    Assert-Equal 0 $code '老后端按状态判，退出码 0'
    Assert-RoomSaid @(
        '重建房间参照模型'
        '  已请求重建房间模型（阶段 source-snapshot）'
        '  房间重建：source-snapshot'
        '  ✓ 房间模型已就绪（房间数 215，面板 230/230，代号 g2）'
    ) '报了就绪，没有「这一趟」那一句'
}

Test 'rooms-rebuild（带回执）：做成了但一间房都没有，报完成并提醒；等到时限报停在哪一步' {
    Reset-Room
    Set-RoomBefore (New-ReinitHealth 'ready' $reinitIdle '' 215 230 'g1')
    Add-Http 202 $reinitAccepted
    Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'succeeded' 'done' 'B' ',"duration_ms":412,"persisted":true,"clear_committed":true,"cleared_before":false,"generate":{"rooms":0,"panels":0,"funnel":{"candidates":7339,"keyword_hits":0,"compliant":0}},"recompute":{"targets":29,"succeeded":29,"failed":0,"libraries":[]}') 0 0 'g3')
    $code = Invoke-RoomsRebuild $roomCfg @{}
    Assert-Equal 0 $code '做成了，退出码 0'
    Assert-RoomSaid @(
        '重建房间参照模型'
        '  已请求重建房间模型（阶段 clear）'
        '  ✓ 房间模型已就绪（房间数 0，面板 0/0，代号 g3）'
        '    这一趟：0 间房、0 块面板、重算 29 个库、用时不到 1 秒'
        '  注意：没有符合规则的房间（候选节点 7,339 个 → 名称含关键字 0 个 → 房间号合规 0 个）。'
    ) '一间房都没有时提醒，并带上筛选的三个数'

    # 等到时限：阶段按回执写，带进度
    Reset-Room
    Set-RoomBefore $reinitBeforeA
    Add-Http 202 $reinitAccepted
    Add-Http 200 (New-ReinitHealth 'loading' (New-Progress 'panel-generate' $false 0 0 107 230) (New-Receipt 'running' 'panel-generate' 'B' ',"clear_committed":true') 0 0 '')
    $shortCfg = @{ Name = 'Sample'; Backend = @{ Port = 51022 }; Timeouts = @{ InitSec = 0 } }
    $message = Assert-StackError { Invoke-RoomsRebuild $shortCfg @{ backend = @{ log = 'backend.log' } } } 4 '' '到时限'
    Assert-Equal '等了 0 秒，房间模型还没重建完（阶段 panel-generate 面板 107/230）。 日志：backend.log。' $message '说了停在哪一步、日志在哪'
}

Test 'Format-RoomStage：阶段用原词，报数的两步带进度；启动自检留下的 complete 不冒充重建的一步' {
    $room = @{ Status = 'loading'; Phase = 'complete'; ProgressPhase = ''; EdgeRecomputeInFlight = $false; DbnumsDone = 24; DbnumsTotal = 29; PanelsGenerated = 107; PanelsToGenerate = 230 }
    Assert-Equal 'clear' (Format-RoomStage $room 'clear') '清理'
    Assert-Equal 'source-snapshot' (Format-RoomStage $room 'source-snapshot') '读设计文件'
    Assert-Equal 'panel-generate 面板 107/230' (Format-RoomStage $room 'panel-generate') '面板生成带块数'
    Assert-Equal 'mesh-warm' (Format-RoomStage $room 'mesh-warm') '网格预热'
    Assert-Equal 'edge-recompute 24/29' (Format-RoomStage $room 'edge-recompute') '逐库重算带库数'
    Assert-Equal '' (Format-RoomStage $room 'done') '做完不算一步'
    $room.PanelsToGenerate = 0
    Assert-Equal 'panel-generate' (Format-RoomStage $room 'panel-generate') '块数还没报时只写阶段'
    # 回执没说阶段：按房间状态
    Assert-Equal 'complete' (Format-RoomStage $room) '装载进度没报时用 Phase 那一格'
    $room.ProgressPhase = 'mesh-warm'
    Assert-Equal 'mesh-warm' (Format-RoomStage $room) '模型在重新装载：看装载进度那一格，不写 complete'
    $room.Status = 'ready'
    Assert-Equal 'complete' (Format-RoomStage $room) '不在装载就不看装载进度'
    $room.EdgeRecomputeInFlight = $true
    Assert-Equal 'edge-recompute 24/29' (Format-RoomStage $room) '逐库重算在飞：写 edge-recompute，不写 complete'
}

Test 'Get-RoomInitState：读出重新初始化的回执；没有回执（老后端）是 $null' {
    $state = Get-RoomInitState (ConvertFrom-JsonSafe (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'succeeded' 'done' 'B' $reinitDone)))
    $got = $state.Reinit
    Assert-Equal 'succeeded' $got.State '结果'
    Assert-Equal 'done' $got.Stage '阶段'
    Assert-Equal 'B' $got.StartedAt '开始时刻'
    Assert-Equal 215 $got.Rooms '房间数'
    Assert-Equal 230 $got.Panels '面板数'
    Assert-Equal 29 $got.Libraries '重算的库数'
    Assert-Equal 0 $got.LibrariesFailed '没算成的库数'
    Assert-Equal 166660 $got.DurationMs '用时'
    Assert-Equal $true $got.Cleared '清理提交过'
    Assert-Equal $false $got.Completing '不在补齐'
    Assert-Equal '候选节点 7,339 个 → 名称含关键字 215 个 → 房间号合规 215 个' $got.Funnel '筛选三步'
    Assert-Equal '215 间房、230 块面板、重算 29 个库、用时 2 分 46 秒' (Format-RoomReinitResult $got) '做成后的一句'
    Assert-Equal 'complete' $state.Phase 'Phase 的口径没变：启动自检那一格在前'
    Assert-Equal 'edge-recompute' $state.ProgressPhase '装载进度那一格单独带出来'
    Assert-Equal 29 $state.DbnumsDone '原有的字段照旧'
    Assert-Equal $true $state.ReinitKnown '有回执，自然有回执那一格'

    # 刚开张的回执：数还没有，是「没记」不是 0
    $bare = (Get-RoomInitState (ConvertFrom-JsonSafe (New-ReinitHealth 'loading' (New-Progress 'clear') (New-Receipt 'running' 'clear' 'B')))).Reinit
    Assert-True ($null -eq $bare.Rooms) '房间数没记'
    Assert-True ($null -eq $bare.Panels) '面板数没记'
    Assert-True ($null -eq $bare.Libraries) '库数没记'
    Assert-True ($null -eq $bare.DurationMs) '用时没记'
    Assert-Equal $false $bare.Cleared '还没清'
    Assert-Equal '' (Format-RoomReinitResult $bare) '一项都没有就是空的'

    # 逐库重算其实已经做完、只差收尾的那种补齐
    $finishOnly = Get-RoomReinitReceipt (ConvertFrom-JsonSafe (New-Receipt 'completed_at_startup' 'done' 'B' ',"generate":{"rooms":215,"panels":230},"recompute":{"targets":29,"failed":0,"libraries":[]},"startup":{"at":"x","action":"finish-only","duration_ms":800,"error":null}'))
    Assert-Equal '215 间房、230 块面板、逐库重算在中断前已做完、重启后补齐用时不到 1 秒' (Format-RoomReinitResult $finishOnly) '只补收尾时不说重算了几个库'

    # 没有回执：一次都没做过的（那一格在、值是 null）和老后端（没有那一格）要分得开
    $never = Get-RoomInitState (ConvertFrom-JsonSafe (New-ReinitHealth 'ready' $reinitIdle))
    Assert-True ($null -eq $never.Reinit) '后端没做过重新初始化'
    Assert-Equal $true $never.ReinitKnown '那一格在：是会写回执的后端'
    $old = Get-RoomInitState (ConvertFrom-JsonSafe (New-Resident 'ready' 'idle' $false 0 0 'g1' 4 8 ''))
    Assert-True ($null -eq $old.Reinit) '老后端不报回执'
    Assert-Equal $false $old.ReinitKnown '老后端没有那一格'
    Assert-Equal $false (Get-RoomInitState (ConvertFrom-JsonSafe (New-ReinitHealth 'ready' $reinitIdle '-'))).ReinitKnown '省掉那一格的写法'
    $nullReceipt = Get-RoomInitState (ConvertFrom-JsonSafe '{"room_build":{"resident":{"status":"ready"},"reinit":null}}')
    Assert-True ($null -eq $nullReceipt.Reinit) 'reinit 是 null'
    Assert-Equal $true $nullReceipt.ReinitKnown 'reinit 是 null 也算有那一格'
    Assert-True ($null -eq (Get-RoomInitState $null).Reinit) '没有应答'
    Assert-Equal $false (Get-RoomInitState $null).ReinitKnown '没有应答时不算有那一格'
}

Test '回执的开始时刻：同一秒里的两趟也分得开' {
    # 后端给的时刻，秒的小数有 3、6、9 位三种写法（看当时的纳秒数）。PowerShell 7 解析 JSON 时会把 7 位以内的
    # 变成日期，直接转回文字只剩到秒；9 位的和 Windows PowerShell 5.1 下的都留着原文。哪种都得分得开。
    $first = '2026-11-18T18:11:26.495123+08:00'
    $second = '2026-11-18T18:11:26.812+08:00'
    $a = (Get-RoomReinitReceipt (ConvertFrom-JsonSafe (New-Receipt 'succeeded' 'done' $first))).StartedAt
    $b = (Get-RoomReinitReceipt (ConvertFrom-JsonSafe (New-Receipt 'running' 'clear' $second))).StartedAt
    Assert-True ($a -is [string] -and $a) '标识是一段文字'
    Assert-True ($a -ne $b) '两趟的标识不同'
    Assert-Equal $a (Get-RoomReinitReceipt (ConvertFrom-JsonSafe (New-Receipt 'failed' 'clear' $first))).StartedAt '同一趟读几次都是同一个标识'
    $nine = '2026-11-18T18:11:26.495123400+08:00'
    Assert-Equal $nine (Get-RoomReinitReceipt (ConvertFrom-JsonSafe (New-Receipt 'running' 'clear' $nine))).StartedAt '9 位小数的留着原文'
    Assert-Equal 'B' (ConvertTo-RoomStamp 'B') '不是时刻的原样留着'
    Assert-Equal '' (ConvertTo-RoomStamp $null) '没有就是空的'

    # 整条路走一遍：上一趟和这一趟只差零点几秒，这一趟失败了——认错的话会把它当成上一趟、按状态报完成
    Reset-Room
    Set-RoomBefore (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'succeeded' 'done' $first $reinitDone) 215 230 'g1')
    Add-Http 202 $reinitAccepted
    Add-Http 200 (New-ReinitHealth 'ready' $reinitIdle (New-Receipt 'failed' 'clear' $second ',"error":"清理库里的房间数据失败：事务超时","persisted":true,"clear_committed":false,"cleared_before":false') 215 230 'g1')
    Assert-StackError { Invoke-RoomsRebuild $roomCfg @{} } 4 '房间模型重建失败：清理库里的房间数据失败：事务超时' '认出了这一趟，按它的回执报失败' | Out-Null
}
