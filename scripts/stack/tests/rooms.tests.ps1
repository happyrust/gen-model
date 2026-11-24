# 房间参照模型：重建命令的轮询、失败出口，以及 status 的 JSON 里多出来的 rooms 字段。
# 全用假的应答，一个请求都不真发。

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
