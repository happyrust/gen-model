#requires -Version 7
<#
.SYNOPSIS
    名称口径（ADR-098）的几何对照：同一个名称的交付单元在两个会话下各生成一遍几何，去掉参考号以后逐行比。
    名称口径判「未修改」的单元（哪怕整个换了号）两侧几何应当全等，判「修改」且改的是形状的应当不等。

.DESCRIPTION
    只读：只调后端的两条读接口——
        GET /api/v1/model/versions           单元的版本表，用来把「某个会话」换成不晚于它的最近一版
        GET /api/v1/model/history/geometry   单元在某一版下的实时几何（不建任务、不落库）
    不开 E3D、不写任何文件（除非给 -Out）。库文件里要有这两个会话（先按 manifest.d/T6-name-keyed.json 跑过宏）。

    比什么：每个几何实例取网格的内容键（mesh_id、primitive_key）、世界变换、世界包围盒、局部变换与包围盒、是否布尔后；
    管身取序号、网格、世界变换、世界包围盒。参考号、祖先链、会话号这些随换号而变的格子不比。两侧各排序后逐行比。

    -Pair '<名字>=<旧参考号>@<会话>,<新参考号>@<会话>,<same|differ>'，一个或多个（也可以写在一个字符串里用分号隔开）。
    退出码：0 每一对都符合期望；1 有不符合的；2 参数不对或后端答不上来。

.EXAMPLE
    pwsh -NoProfile -File Test-NameKeyedGeometry.ps1 -Base http://127.0.0.1:9223 -Dbnum 8000 `
        -Pair 'bran-recreated=24384/26855@1177,24384/33557@1181,same;box-resized=24384/26722@1182,24384/26722@1184,differ'
#>
param(
    [Parameter(Mandatory)][string]$Base,
    [int]$Dbnum = 8000,
    [Parameter(Mandatory)][string[]]$Pair,
    [string]$Out = '',
    [int]$TimeoutSec = 300
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$api = $Base.TrimEnd('/') + '/api/v1'
if ($api -notmatch '^http://(127\.0\.0\.1|localhost):\d+/api/v1$') { Write-Host "只对本机回环上的后端做：$Base"; exit 2 }

function Get-Json([string]$path) {
    # 几何这条路由的体按字节取再解：不同版本的 PowerShell 对没带字符集的应答有时给字节数组
    for ($try = 1; $try -le 6; $try++) {
        $response = Invoke-WebRequest -Uri ($api + $path) -TimeoutSec $TimeoutSec -SkipHttpErrorCheck -NoProxy
        $text = [Text.Encoding]::UTF8.GetString($response.RawContentStream.ToArray())
        $status = [int]$response.StatusCode
        if ($status -eq 503 -and $text -match 'HISTORY_BUSY') { Start-Sleep -Seconds 2; continue }
        $body = $null
        try { $body = $text | ConvertFrom-Json -Depth 50 } catch { }
        return [pscustomobject]@{ status = $status; body = $body; text = $text }
    }
    return [pscustomobject]@{ status = 503; body = $null; text = 'HISTORY_BUSY' }
}

function Resolve-Version([string]$refno, [int]$sesno) {
    $answer = Get-Json "/model/versions?dbnum=$Dbnum&refno=$refno"
    if ($answer.status -ne 200 -or -not $answer.body) { throw "取不到 $refno 的版本表（HTTP $($answer.status)）：$($answer.text)" }
    $rows = @($answer.body.versions | Where-Object { [int]$_.sesno -le $sesno } | Sort-Object { [int]$_.sesno })
    if (-not $rows.Count) { throw "$refno 在会话 $sesno 之前没有版本" }
    $last = $rows[-1]
    if ([string]$last.impact_kind -eq 'tombstone') { throw "$refno 在会话 $sesno 上已经删掉了（第 $($last.sesno) 个会话）" }
    return [int]$last.sesno
}

function Get-Shape([string]$refno, [int]$sesno) {
    $version = Resolve-Version $refno $sesno
    $answer = Get-Json "/model/history/geometry?dbnum=$Dbnum&unit_refno=$refno&sesno=$version"
    if ($answer.status -ne 200 -or -not $answer.body) { throw "取不到 $refno 在会话 $version 的几何（HTTP $($answer.status)）：$($answer.text)" }
    $lines = [Collections.Generic.List[string]]::new()
    foreach ($row in @($answer.body.instances)) {
        if (-not $row) { continue }
        $keep = [ordered]@{
            kind            = 'instance'
            generic         = $row.generic
            solid           = $row.solid
            mesh_id         = $row.mesh_id
            format          = $row.direct_model.format
            booled          = $row.booled
            primitive_key   = $row.primitive_key
            world_transform = $row.world_transform
            world_bounds    = $row.world_bounds
            local_transform = $row.local_transform
            local_bounds    = $row.local_bounds
        }
        $lines.Add(($keep | ConvertTo-Json -Depth 12 -Compress))
    }
    foreach ($row in @($answer.body.tubes)) {
        if (-not $row) { continue }
        $keep = [ordered]@{
            kind            = 'tube'
            route_ordinal   = $row.route_ordinal
            mesh_id         = $row.mesh_id
            format          = $row.direct_model.format
            bore_size       = $row.bore_size
            invalid         = $row.invalid
            world_transform = $row.world_transform
            world_bounds    = $row.world_bounds
        }
        $lines.Add(($keep | ConvertTo-Json -Depth 12 -Compress))
    }
    $sorted = @($lines | Sort-Object)
    return [pscustomobject]@{
        refno = $refno; asked = $sesno; version = $version; geometry_key = [string]$answer.body.geometryKey
        instances = @($answer.body.instances).Count; tubes = @($answer.body.tubes).Count; stats = $answer.body.stats; lines = $sorted
    }
}

$pairs = @($Pair | ForEach-Object { $_ -split ';' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
if (-not $pairs.Count) { Write-Host '没有给 -Pair'; exit 2 }
$results = [Collections.Generic.List[object]]::new()
$bad = 0
foreach ($spec in $pairs) {
    if ($spec -notmatch '^([^=]+)=(\d+[/_]\d+)@(\d+),(\d+[/_]\d+)@(\d+),(same|differ)$') { Write-Host "写法不对：$spec"; exit 2 }
    $name = $Matches[1]; $expect = $Matches[6]
    $oldRef = $Matches[2] -replace '_', '/'; $oldSes = [int]$Matches[3]; $newRef = $Matches[4] -replace '_', '/'; $newSes = [int]$Matches[5]
    try {
        $before = Get-Shape $oldRef $oldSes
        $after = Get-Shape $newRef $newSes
    }
    catch { Write-Host "[$name] 答不上来：$($_.Exception.Message)"; exit 2 }
    $same = ($before.lines.Count -eq $after.lines.Count) -and -not (Compare-Object -ReferenceObject @($before.lines) -DifferenceObject @($after.lines) -CaseSensitive)
    $ok = ($same -and $expect -eq 'same') -or (-not $same -and $expect -eq 'differ')
    if (-not $ok) { $bad++ }
    $onlyBefore = @($before.lines | Where-Object { $after.lines -cnotcontains $_ }).Count
    $onlyAfter = @($after.lines | Where-Object { $before.lines -cnotcontains $_ }).Count
    Write-Host ("[{0}] {1}：{2}@{3}（第 {4} 版，实例 {5}、管身 {6}） 对 {7}@{8}（第 {9} 版，实例 {10}、管身 {11}）——去掉参考号后{12}（只在前一侧 {13} 行，只在后一侧 {14} 行），期望 {15}" -f `
            $name, $(if ($ok) { '符合' } else { '不符合' }), $oldRef, $oldSes, $before.version, $before.instances, $before.tubes,
        $newRef, $newSes, $after.version, $after.instances, $after.tubes, $(if ($same) { '逐行相同' } else { '不同' }), $onlyBefore, $onlyAfter, $(if ($expect -eq 'same') { '相同' } else { '不同' }))
    $results.Add([ordered]@{
            name = $name; expect = $expect; same = $same; ok = $ok
            before = [ordered]@{ refno = $oldRef; asked = $oldSes; version = $before.version; geometry_key = $before.geometry_key; instances = $before.instances; tubes = $before.tubes; lines = $before.lines }
            after  = [ordered]@{ refno = $newRef; asked = $newSes; version = $after.version; geometry_key = $after.geometry_key; instances = $after.instances; tubes = $after.tubes; lines = $after.lines }
        })
}
if ($Out) { [IO.File]::WriteAllText($Out, ((@($results) | ConvertTo-Json -Depth 8) + "`n"), [Text.UTF8Encoding]::new($false)) }
Write-Host "$($pairs.Count) 对，$($pairs.Count - $bad) 对符合期望$(if ($bad) { "，$bad 对不符合" })"
exit $(if ($bad) { 1 } else { 0 })
