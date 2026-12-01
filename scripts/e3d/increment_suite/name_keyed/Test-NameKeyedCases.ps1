#requires -Version 7
<#
.SYNOPSIS
    名称口径（ADR-098）真机用例的核对：拿一份「会话链记录」（每条检查：基准会话、目标会话、期望），向后端发
    显式两会话入口的只读请求，逐条判符不符合。会话链是按 manifest.d/T6-name-keyed.json 跑宏时记下来的（每跑一轮会话号都不同）。

.DESCRIPTION
    只调 GET /api/v1/name-diff，不开 E3D、不写库。库文件里要还留着这些会话（副本还没还原回起点）。

    会话链记录（JSON）：
      { "dbnum": 8000, "zone": "/AIOS-SUITE-8000-Z",
        "checks": [ { "id": "...", "plan_case": "4", "a": 1182, "b": 1184, "expect": { ... } } ] }
    expect 里认这些键（都可缺省）：
      rows            [ { name, category, renumbered, renamed_to, renamed_from, same_refno, change_contains } ]  指名的行要是这个样子
      changed         [ 名称… ]   不是未修改的行正好是这些名称（顺序不论）；给空数组 = 没有任何一行变
      renumbered      [ 名称… ]   换了号的行正好是这些名称
      units           [ { name, category, renumbered } ]  指名的单元汇总要是这个样子；category = "absent" 表示结果里不该有这个单元
      absent          [ 通配符… ]  不该有名称匹配的行，也不该有这样的单元
      skipped_delta   { unnamed, auto_named, unnamed_units }  目标会话的跳过数减去基准会话的跳过数
      units_delta     整数：单元汇总的条数减去基准会话上的条数
      pure_metadata   应答 rules.pure_metadata 的值
    另外每条检查都判：结果里没有库元数据元素（类型 DBMETA）的行；只含 ZONE 的成员表变化（有名成员增删、改名、换位置）
    不算在 changed 里——记录顶上的 zone 给出这个 ZONE 的名称，它的那一行单独打印。

    退出码：0 全部符合；1 有不符合的；2 参数不对或后端答不上来。

.EXAMPLE
    pwsh -NoProfile -File Test-NameKeyedCases.ps1 -Base http://127.0.0.1:9223 -Chain chain.json -Out result.json
#>
param(
    [Parameter(Mandatory)][string]$Base,
    [Parameter(Mandatory)][string]$Chain,
    [string]$Out = '',
    [int]$TimeoutSec = 400
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$api = $Base.TrimEnd('/') + '/api/v1'
if ($api -notmatch '^http://(127\.0\.0\.1|localhost):\d+/api/v1$') { Write-Host "只对本机回环上的后端做：$Base"; exit 2 }
if (-not (Test-Path -LiteralPath $Chain)) { Write-Host "没有会话链记录：$Chain"; exit 2 }
$doc = Get-Content -LiteralPath $Chain -Raw -Encoding UTF8 | ConvertFrom-Json -Depth 30 -AsHashtable
$dbnum = [int]$doc['dbnum']
$zone = [string]$doc['zone']

$cache = @{}
function Get-Report([string]$query) {
    if ($cache.ContainsKey($query)) { return $cache[$query] }
    $response = Invoke-WebRequest -Uri "$api/name-diff?dbnum=$dbnum&$query" -TimeoutSec $TimeoutSec -SkipHttpErrorCheck -NoProxy
    $text = [Text.Encoding]::UTF8.GetString($response.RawContentStream.ToArray())
    if ([int]$response.StatusCode -ne 200) { throw "name-diff?$query 回 HTTP $($response.StatusCode)：$text" }
    $cache[$query] = $text | ConvertFrom-Json -Depth 50
    return $cache[$query]
}
function Get-SkippedAt([int]$sesno) {
    # 某个会话上的跳过数和单元数：拿「这一个会话的窗口」问（目标一侧就是它）
    $report = Get-Report "from=$sesno&b=$sesno&rows=0"
    return [pscustomobject]@{ skipped = $report.skipped; units = @($report.units).Count }
}

$results = [Collections.Generic.List[object]]::new()
$bad = 0
foreach ($check in @($doc['checks'])) {
    $id = [string]$check['id']; $a = [int]$check['a']; $b = [int]$check['b']
    $expect = if ($check.ContainsKey('expect') -and $check['expect']) { $check['expect'] } else { @{} }
    $problems = [Collections.Generic.List[string]]::new()
    try { $report = Get-Report "a=$a&b=$b&unchanged=renumbered&limit=5000" }
    catch { Write-Host "[$id] 答不上来：$($_.Exception.Message)"; exit 2 }
    $rows = @($report.rows)
    $units = @($report.units)
    if ($report.truncated) { $problems.Add('行被分页截断了（超过 5000 行），核对不全') }
    foreach ($row in $rows | Where-Object { $_.noun -eq 'DBMETA' }) { $problems.Add("结果里有库元数据元素的行：$($row.name)") }
    $zoneRow = $rows | Where-Object { $_.name -eq $zone -and $_.category -ne 'unchanged' } | Select-Object -First 1
    $changed = @($rows | Where-Object { $_.category -ne 'unchanged' -and $_.noun -ne 'DBMETA' -and $_.name -ne $zone } | ForEach-Object { [string]$_.name } | Sort-Object -Unique)
    $renumbered = @($rows | Where-Object { $_.renumbered } | ForEach-Object { [string]$_.name } | Sort-Object -Unique)

    foreach ($want in @($expect['rows'])) {
        if (-not $want) { continue }
        $name = [string]$want['name']
        $found = @($rows | Where-Object { $_.name -eq $name -and (-not $want.ContainsKey('category') -or $_.category -eq $want['category']) })
        if (-not $found.Count) {
            # 未修改、没换号的行缺省不出：期望是「未修改、不换号」时，没有行就是符合（前提是它也不在变了的行里）
            if ($want['category'] -eq 'unchanged' -and $want.ContainsKey('renumbered') -and -not $want['renumbered'] -and $changed -notcontains $name) { continue }
            $problems.Add("没有这一行：$name（期望 $($want['category'])）；实际同名的行：$((@($rows | Where-Object { $_.name -eq $name } | ForEach-Object { $_.category }) -join '、'))")
            continue
        }
        $row = $found[0]
        if ($want.ContainsKey('renumbered') -and [bool]$row.renumbered -ne [bool]$want['renumbered']) { $problems.Add("$name 的换号应当是 $($want['renumbered'])，实际 $($row.renumbered)（$($row.old_refno) → $($row.new_refno)）") }
        foreach ($key in 'renamed_to', 'renamed_from') {
            if (-not $want.ContainsKey($key)) { continue }
            $actual = if ($row.PSObject.Properties[$key]) { $row.$key } else { $null }
            if ("$actual" -ne "$($want[$key])") { $problems.Add("$name 的 $key 应当是 '$($want[$key])'，实际 '$actual'") }
        }
        if ($want.ContainsKey('same_refno') -and $want['same_refno'] -and $row.old_refno -ne $row.new_refno) { $problems.Add("$name 新旧参考号应当相同，实际 $($row.old_refno) / $($row.new_refno)") }
        if ($want.ContainsKey('change_contains')) {
            $texts = @($row.changes | ForEach-Object { [string]$_.text })
            if (-not @($texts | Where-Object { $_.Contains([string]$want['change_contains']) }).Count) { $problems.Add("$name 的摘要里应当有「$($want['change_contains'])」，实际：$($texts -join '；')") }
        }
    }
    if ($expect.ContainsKey('changed')) {
        $want = @($expect['changed'] | ForEach-Object { [string]$_ } | Sort-Object -Unique)
        if (($want -join '|') -cne ($changed -join '|')) { $problems.Add("变了的行应当正好是 [$($want -join '、')]，实际 [$($changed -join '、')]") }
    }
    if ($expect.ContainsKey('renumbered')) {
        $want = @($expect['renumbered'] | ForEach-Object { [string]$_ } | Sort-Object -Unique)
        if (($want -join '|') -cne ($renumbered -join '|')) { $problems.Add("换了号的行应当正好是 [$($want -join '、')]，实际 [$($renumbered -join '、')]") }
    }
    foreach ($want in @($expect['units'])) {
        if (-not $want) { continue }
        $name = [string]$want['name']
        $found = @($units | Where-Object { $_.name -eq $name })
        if ($want['category'] -eq 'absent') { if ($found.Count) { $problems.Add("结果里不该有单元 $name") }; continue }
        if (-not $found.Count) { $problems.Add("没有单元汇总：$name"); continue }
        $hit = @($found | Where-Object { $_.category -eq $want['category'] })
        if (-not $hit.Count) { $problems.Add("单元 $name 应当是 $($want['category'])，实际 $((@($found | ForEach-Object { $_.category }) -join '、'))"); continue }
        if ($want.ContainsKey('renumbered') -and [bool]$hit[0].renumbered -ne [bool]$want['renumbered']) { $problems.Add("单元 $name 的换号应当是 $($want['renumbered'])，实际 $($hit[0].renumbered)") }
    }
    foreach ($pattern in @($expect['absent'])) {
        if (-not $pattern) { continue }
        $hitRows = @($rows | Where-Object { $_.name -like $pattern })
        $hitUnits = @($units | Where-Object { $_.name -like $pattern })
        if ($hitRows.Count -or $hitUnits.Count) { $problems.Add("结果里不该有 $pattern：行 $($hitRows.Count) 条、单元 $($hitUnits.Count) 条") }
    }
    if ($expect.ContainsKey('skipped_delta') -or $expect.ContainsKey('units_delta')) {
        try { $before = Get-SkippedAt $a; $after = Get-SkippedAt $b }
        catch { Write-Host "[$id] 答不上来：$($_.Exception.Message)"; exit 2 }
        if ($expect.ContainsKey('skipped_delta')) {
            foreach ($key in 'unnamed', 'auto_named', 'unnamed_units') {
                $want = if ($expect['skipped_delta'].ContainsKey($key)) { [int]$expect['skipped_delta'][$key] } else { 0 }
                $actual = [int]$after.skipped.$key - [int]$before.skipped.$key
                if ($actual -ne $want) { $problems.Add("skipped.$key 应当变 $want，实际变 $actual（$($before.skipped.$key) → $($after.skipped.$key)）") }
            }
        }
        if ($expect.ContainsKey('units_delta')) {
            $actual = $after.units - $before.units
            if ($actual -ne [int]$expect['units_delta']) { $problems.Add("单元汇总的条数应当变 $($expect['units_delta'])，实际变 $actual（$($before.units) → $($after.units)）") }
        }
    }
    if ($expect.ContainsKey('pure_metadata') -and [string]$report.rules.pure_metadata -ne [string]$expect['pure_metadata']) { $problems.Add("rules.pure_metadata 应当是 $($expect['pure_metadata'])，实际 $($report.rules.pure_metadata)") }

    $ok = ($problems.Count -eq 0)
    if (-not $ok) { $bad++ }
    $c = $report.counts
    Write-Host ("[{0}] {1}（方案用例 {2}）：会话 {3} → {4}；新增 {5} 删除 {6} 修改 {7} 换号 {8}；变了的行：{9}{10}" -f `
            $id, $(if ($ok) { '符合' } else { '不符合' }), $check['plan_case'], $a, $b, $c.added, $c.deleted, $c.modified, $c.renumbered,
        $(if ($changed.Count) { $changed -join '、' } else { '无' }), $(if ($zoneRow) { "；$zone 的成员表：$((@($zoneRow.changes | Select-Object -First 1 | ForEach-Object { $_.text })) -join '')" } else { '' }))
    foreach ($problem in $problems) { Write-Host "      不符合：$problem" }
    $results.Add([ordered]@{ id = $id; plan_case = $check['plan_case']; a = $a; b = $b; ok = $ok; counts = $c; changed = $changed; renumbered = $renumbered; zone_row = [bool]$zoneRow; problems = @($problems) })
}
if ($Out) { [IO.File]::WriteAllText($Out, ((@($results) | ConvertTo-Json -Depth 8) + "`n"), [Text.UTF8Encoding]::new($false)) }
Write-Host "$($results.Count) 条检查，$($results.Count - $bad) 条符合$(if ($bad) { "，$bad 条不符合" })"
exit $(if ($bad) { 1 } else { 0 })
