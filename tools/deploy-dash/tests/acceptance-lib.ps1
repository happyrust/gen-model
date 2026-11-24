# 验收总控的纯逻辑：读矩阵、校验矩阵、按模式排计划、把子套件结果汇总成每个验收编号的结论、出 Markdown、定退出码。
# 不起进程、不碰磁盘以外的东西（只有 Read-AcceptanceMatrix 读一个文件），acceptance.ps1 和 acceptance-selftest.ps1 都点源它。
#
# 子套件结果（$Results，按子套件 id 取）：status 是下面几种之一
#   passed   跑完、退出码 0
#   failed   跑完、退出码非 0，或者跑的过程中出了异常
#   blocked  前置条件不满足（没有编译产物、没有无头浏览器、测试端口被占），没开跑；照失败算，不能静默跳过
#   没有这一项  在计划里却没有结果：算没跑完（not_run），照失败算
#
# 验收编号的结论：
#   passed       计划里跑了它挂着的子套件，全部 passed
#   failed       它挂着的、计划里要跑的子套件有一个不是 passed
#   not_in_mode  它挂着的子套件这个模式一个都不跑（比如 fast 下只靠走查的项）
#   uncovered    基线项还没有自动用例（suites 为空）；缺省不挡门禁，-StrictCoverage 时挡
#   staged       分期扩展项（stage = staged），只登记，不看子套件结果，不挡门禁
# 退出码：0 计划里的子套件全过、基线项没有 failed（StrictCoverage 时也没有 uncovered）；否则 1。

$script:AcceptanceSeams = @('A', 'B', 'C')
$script:AcceptanceModeOrder = @('fast', 'full', 'real-sandbox')

function Read-AcceptanceMatrix([string]$Path) {
    Get-Content -Raw -LiteralPath $Path -Encoding utf8 | ConvertFrom-Json
}

function Get-OptionalProp($obj, [string]$name) {
    $p = $obj.PSObject.Properties[$name]
    if ($p) { $p.Value } else { $null }
}

# 校验矩阵，返回问题列表（字符串）；空列表是没问题。
function Test-AcceptanceMatrix($Matrix) {
    $problems = New-Object System.Collections.Generic.List[string]
    $suiteIds = @{}
    foreach ($s in @($Matrix.suites)) {
        if (-not $s.id) { $problems.Add('有子套件没写 id'); continue }
        if ($suiteIds.ContainsKey($s.id)) { $problems.Add("子套件 id 重复：$($s.id)") }
        $suiteIds[$s.id] = $s
        if ($s.seam -notin $script:AcceptanceSeams) { $problems.Add("子套件 $($s.id) 的接缝 $($s.seam) 不是 A/B/C") }
        $modes = @($s.modes)
        foreach ($md in $modes) { if ($md -notin $script:AcceptanceModeOrder) { $problems.Add("子套件 $($s.id) 的模式 $md 不认识") } }
        if ($modes.Count -eq 0) { $problems.Add("子套件 $($s.id) 一个模式都没有") }
        # 模式是逐级包含的：fast 跑的 full 也跑，full 跑的 real-sandbox 也跑
        for ($i = 0; $i -lt $script:AcceptanceModeOrder.Count - 1; $i++) {
            $lo = $script:AcceptanceModeOrder[$i]; $hi = $script:AcceptanceModeOrder[$i + 1]
            if ($lo -in $modes -and $hi -notin $modes) { $problems.Add("子套件 $($s.id) 在 $lo 里跑、$hi 里却不跑") }
        }
    }
    $seen = @{}
    foreach ($it in @($Matrix.items)) {
        $id = [string]$it.id
        if ($id -notmatch '^AC-(EXT-)?\d\d\.\d+$') { $problems.Add("验收编号格式不对：$id"); continue }
        if ($seen.ContainsKey($id)) { $problems.Add("验收编号重复：$id") }
        $seen[$id] = $true
        $isExt = $id -like 'AC-EXT-*'
        if ($it.stage -notin @('baseline', 'staged')) { $problems.Add("$id 的 stage 只能是 baseline 或 staged") }
        if (-not $isExt -and $it.stage -ne 'baseline') { $problems.Add("$id 是基线编号，stage 必须是 baseline") }
        if ($isExt -and $it.stage -eq 'baseline' -and -not (Get-OptionalProp $it 'enabled_by')) {
            $problems.Add("$id 是扩展项，转成 baseline 要写 enabled_by（哪一次合入让它转必绿）")
        }
        $seams = @($it.seams)
        if ($seams.Count -eq 0) { $problems.Add("$id 没写接缝") }
        foreach ($sm in $seams) { if ($sm -notin $script:AcceptanceSeams) { $problems.Add("$id 的接缝 $sm 不是 A/B/C") } }
        $suites = @($it.suites | Where-Object { $_ })
        foreach ($sid in $suites) { if (-not $suiteIds.ContainsKey($sid)) { $problems.Add("$id 引用了不存在的子套件 $sid") } }
        $cov = [string]$it.coverage
        if ($cov -notin @('full', 'partial', 'none')) { $problems.Add("$id 的 coverage 只能是 full / partial / none") }
        if ($suites.Count -eq 0 -and $cov -ne 'none') { $problems.Add("$id 没挂子套件，coverage 只能写 none") }
        if ($suites.Count -gt 0 -and $cov -eq 'none' -and -not $isExt) { $problems.Add("$id 挂了子套件，coverage 不能写 none") }
        if ($cov -in @('partial', 'none') -and -not (Get-OptionalProp $it 'gap')) { $problems.Add("$id 的 coverage 是 $cov，要在 gap 里写清楚缺什么") }
    }
    $problems.ToArray()
}

# 这个模式要跑的子套件 id，顺序照矩阵；$Only 不空时只留点名的。
function Get-AcceptancePlan($Matrix, [string]$Mode, [string[]]$Only = @()) {
    $all = @($Matrix.suites | ForEach-Object { $_.id })
    $Only = @($Only | Where-Object { $_ })
    foreach ($o in $Only) { if ($o -notin $all) { throw "矩阵里没有子套件 $o（有：$($all -join ', ')）" } }
    @($Matrix.suites | Where-Object { $Mode -in @($_.modes) -and ($Only.Count -eq 0 -or $_.id -in $Only) } | ForEach-Object { $_.id })
}

function Get-ResultOf($Results, [string]$id) {
    if ($Results -is [System.Collections.IDictionary]) { if ($Results.Contains($id)) { return $Results[$id] } else { return $null } }
    Get-OptionalProp $Results $id
}

function Get-AcceptanceSummary {
    param(
        [Parameter(Mandatory)] $Matrix,
        [Parameter(Mandatory)] [string]$Mode,
        [Parameter(Mandatory)] $Results,
        [string[]]$Only = @(),
        [switch]$StrictCoverage,
        [string]$StartedAt = '',
        [double]$ElapsedSecs = 0
    )
    $plan = @(Get-AcceptancePlan $Matrix $Mode $Only)
    $suiteRows = @()
    $failures = New-Object System.Collections.Generic.List[object]
    $suiteOk = @{}
    foreach ($s in @($Matrix.suites)) {
        $planned = $s.id -in $plan
        $r = Get-ResultOf $Results $s.id
        $status = if (-not $planned) { 'not_in_mode' } elseif ($null -eq $r) { 'not_run' } else { [string]$r.status }
        $suiteOk[$s.id] = ($status -eq 'passed')
        $row = [ordered]@{
            id           = $s.id
            seam         = $s.seam
            title        = [string]$s.title
            planned      = $planned
            status       = $status
            exit_code    = if ($r) { $r.exit_code } else { $null }
            elapsed_secs = if ($r) { $r.elapsed_secs } else { $null }
            log          = if ($r) { [string]$r.log } else { '' }
            detail       = if ($r) { [string]$r.detail } else { '' }
        }
        $suiteRows += [pscustomobject]$row
        if ($planned -and $status -ne 'passed') {
            $failures.Add([pscustomobject][ordered]@{ suite = $s.id; status = $status; exit_code = $row.exit_code; detail = $row.detail; log = $row.log })
        }
    }

    $items = @()
    foreach ($it in @($Matrix.items)) {
        $suites = @($it.suites | Where-Object { $_ })
        $inPlan = @($suites | Where-Object { $_ -in $plan })
        $notRun = @($suites | Where-Object { $_ -notin $plan })
        $status = if ($it.stage -eq 'staged') { 'staged' }
        elseif ($suites.Count -eq 0) { 'uncovered' }
        elseif ($inPlan.Count -eq 0) { 'not_in_mode' }
        elseif (@($inPlan | Where-Object { -not $suiteOk[$_] }).Count -gt 0) { 'failed' }
        else { 'passed' }
        $items += [pscustomobject][ordered]@{
            id             = [string]$it.id
            title          = [string](Get-OptionalProp $it 'title')
            stage          = [string]$it.stage
            seams          = @($it.seams)
            suites         = $suites
            not_run_suites = $notRun
            coverage       = [string]$it.coverage
            gap            = [string](Get-OptionalProp $it 'gap')
            status         = $status
        }
    }
    $count = { param($st) @($items | Where-Object { $_.status -eq $st }).Count }
    $counts = [ordered]@{
        passed           = (& $count 'passed')
        failed           = (& $count 'failed')
        uncovered        = (& $count 'uncovered')
        not_in_mode      = (& $count 'not_in_mode')
        staged_extension = (& $count 'staged')
        suites_failed    = $failures.Count
    }
    $seams = foreach ($sm in $script:AcceptanceSeams) {
        $mine = @($items | Where-Object { $_.stage -ne 'staged' -and $sm -in $_.seams })
        $mySuites = @($suiteRows | Where-Object { $_.seam -eq $sm -and $_.planned })
        [pscustomobject][ordered]@{
            id           = $sm
            ok           = (@($mine | Where-Object status -eq 'failed').Count -eq 0 -and @($mySuites | Where-Object status -ne 'passed').Count -eq 0)
            suites       = @($mySuites | ForEach-Object id)
            items_passed = @($mine | Where-Object status -eq 'passed').Count
            items_failed = @($mine | Where-Object status -eq 'failed').Count
        }
    }
    $bad = $failures.Count -gt 0 -or $counts.failed -gt 0 -or ($StrictCoverage -and $counts.uncovered -gt 0)
    [pscustomobject][ordered]@{
        suite           = 'deploy-dash-acceptance'
        mode            = $Mode
        only            = @($Only | Where-Object { $_ })
        strict_coverage = [bool]$StrictCoverage
        started_at      = $StartedAt
        elapsed_secs    = $ElapsedSecs
        overall         = if ($bad) { 'failed' } else { 'passed' }
        counts          = [pscustomobject]$counts
        seams           = @($seams)
        suites          = $suiteRows
        items           = $items
        failures        = $failures.ToArray()
    }
}

function Get-AcceptanceExitCode($Summary) {
    if ($Summary.overall -eq 'passed') { 0 } else { 1 }
}

function ConvertTo-AcceptanceMarkdown($Summary) {
    $sb = New-Object System.Text.StringBuilder
    $line = { param($t) [void]$sb.AppendLine($t) }
    & $line '# 部署面板验收汇总'
    & $line ''
    & $line ("- 结论：**{0}**（模式 {1}{2}{3}）" -f $Summary.overall, $Summary.mode, $(if (@($Summary.only).Count) { '，只跑 ' + (@($Summary.only) -join ', ') } else { '' }), $(if ($Summary.strict_coverage) { '，StrictCoverage' } else { '' }))
    if ($Summary.started_at) { & $line ("- 开始：{0}，用时 {1:N1} 秒" -f $Summary.started_at, $Summary.elapsed_secs) }
    $c = $Summary.counts
    & $line ("- 基线：通过 {0} · 失败 {1} · 无自动用例 {2} · 本模式不跑 {3}；分期扩展登记 {4}；子套件失败 {5}" -f $c.passed, $c.failed, $c.uncovered, $c.not_in_mode, $c.staged_extension, $c.suites_failed)
    & $line ''
    & $line '## 子套件'
    & $line ''
    & $line '| 子套件 | 接缝 | 结果 | 退出码 | 用时(秒) | 说明 |'
    & $line '| --- | --- | --- | --- | --- | --- |'
    foreach ($s in $Summary.suites) {
        if (-not $s.planned) { continue }
        $el = if ($null -ne $s.elapsed_secs) { '{0:N1}' -f $s.elapsed_secs } else { '' }
        & $line ("| {0} | {1} | {2} | {3} | {4} | {5} |" -f $s.id, $s.seam, $s.status, $s.exit_code, $el, ($s.detail -replace '\|', '/' -replace '\r?\n', ' '))
    }
    & $line ''
    & $line '## 必过基线（AC-01 ～ AC-11）'
    & $line ''
    & $line '| 编号 | 结论 | 接缝 | 子套件 | 覆盖 | 缺口 |'
    & $line '| --- | --- | --- | --- | --- | --- |'
    foreach ($it in @($Summary.items | Where-Object stage -ne 'staged')) {
        & $line ("| {0} | {1} | {2} | {3} | {4} | {5} |" -f $it.id, $it.status, (@($it.seams) -join ','), (@($it.suites) -join ', '), $it.coverage, ($it.gap -replace '\|', '/'))
    }
    & $line ''
    & $line '## 分期扩展（AC-EXT，staged，不挡门禁）'
    & $line ''
    & $line '| 编号 | 结论 | 接缝 | 子套件 | 覆盖 | 说明 |'
    & $line '| --- | --- | --- | --- | --- | --- |'
    foreach ($it in @($Summary.items | Where-Object stage -eq 'staged')) {
        & $line ("| {0} | {1} | {2} | {3} | {4} | {5} |" -f $it.id, $it.status, (@($it.seams) -join ','), (@($it.suites) -join ', '), $it.coverage, ($it.gap -replace '\|', '/'))
    }
    if (@($Summary.failures).Count) {
        & $line ''
        & $line '## 失败明细'
        & $line ''
        foreach ($f in $Summary.failures) { & $line ("- {0}：{1}（退出码 {2}）{3}{4}" -f $f.suite, $f.status, $f.exit_code, $(if ($f.detail) { ' ' + $f.detail } else { '' }), $(if ($f.log) { ' 日志 ' + $f.log } else { '' })) }
    }
    $sb.ToString()
}

# 规格文档里清单表格的编号：表格行第一格是 AC-xx.y 或 AC-EXT-xx.y 的才算。
function Get-SpecAcceptanceIds([string]$Text) {
    @([regex]::Matches($Text, '(?m)^\|\s*(AC-(?:EXT-)?\d\d\.\d+)\s*\|') | ForEach-Object { $_.Groups[1].Value } | Select-Object -Unique)
}
