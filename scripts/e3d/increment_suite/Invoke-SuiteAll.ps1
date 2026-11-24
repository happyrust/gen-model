#requires -Version 7
<#
.SYNOPSIS
    一条命令：把套件的各层跑一遍（或者只收现成的证据），逐用例逐层给出 过 / 不过 / 已知缺口 / 没跑，写总报告，按结果给退出码。

.DESCRIPTION
    它只做编排，不自己判。各层交给各自的入口：
      宏      Invoke-SuiteRun.ps1：清单里的用例在 E3D 私有副本上逐步跑（排 E3D 的会话锁，一步一个会话）。
      回放    Invoke-SuiteReplay.ps1：知道的回放用例目录里每一条回放用例各跑一趟（排回放道）。一条用例一趟，
              所以一条红了不挡后面的。标了 known_red 的缺省不跑（它们按用例里写的原因记已知缺口）。
      L3      要隔离后端，现在没有入口：点了它也只是在报告里记一句没跑和原因。
    跑完（或者 -CollectOnly 一层都不跑）之后调 Get-SuiteCoverage.ps1 重出覆盖表和它那份给机器读的结果，
    再从那一份写总报告：结论在前，然后是「情况 × 用例 × 各层结果」。怎么判在 Get-SuiteCoverage.ps1 里，这里不重复。

    每个用例（和片段里登记的窗）每层一个词：过 / 不过 / 已知缺口 / 没跑；这一层对它不适用的记「—」。
    「宏」「回放」两层看证据（流水账、回放结果），没有证据时取负责人写在片段里的话，报告里带「°」；
    其余几层都是负责人的话。

    回放用例目录：仓里的 tests/increment_replay/cases，加上本机配置 replay.cases_dirs 里登记的
    （[{ "owner": "T2", "dir": "…" }]，相对路径从 workspace 起算）。

    -Who              谁在跑（证据目录按它分）。
    -Layers           跑哪几层：macro、replay、l3，可多个。缺省 macro,replay。
    -CollectOnly      一层都不跑，只收现成的证据，重出覆盖表和总报告。
    -PlanOnly         只说会跑什么、估多久；不跑，不动覆盖表和总报告。
    -Owner            只要这几位的：宏按用例的负责人筛，回放按回放用例目录登记的 owner 筛（suite = 主清单和仓里的回放用例）。
    -Source、-Status  宏这一层的筛选，原样交给 Invoke-SuiteRun.ps1。
    -Case             只要这几个用例：宏只跑它们，回放只跑它们点到的回放用例。
    -ReplayCase       回放这一层只跑这几条（回放用例的名字）。
    -Backend          回放的被测后端，可多个：main（本地主线，缺省）或本机配置 replay.backends 里登记的名字。
    -OnlyMissing      回放只跑「这一版后端上还没有结果」的；-OnlyRed 只重跑最近一趟红的。
    -IncludeKnownRed  连标了 known_red 的回放用例也跑。
    -Parallel         回放同时排几趟（不超过回放道数，缺省 1）。每一趟自己等道、等内存。
    -FailOnNotRun     宏、回放两层里还有「没跑」的也给非零退出码。
    -Report           总报告写到哪。缺省：本机配置 workspace 下 SUITE-REPORT.md。

    退出码：0  没有不过；
            1  有不过——用例或窗有一层不过，或者有回放用例在这次点的后端上最近一趟是红的、
               既没有声明「本来就红」也没有哪个用例认领它；
            2  参数或输入不对；
            3  没有不过，但宏、回放两层里还有没跑的（只在 -FailOnNotRun 时）；
            4  没有不过，但这次点的某一层没有跑成（排不上队、前置缺失……）。

.EXAMPLE
    # 不跑，只看现在的结论
    pwsh -NoProfile -File scripts/e3d/increment_suite/Invoke-SuiteAll.ps1 -Who T0 -CollectOnly
.EXAMPLE
    # 会跑什么、要多久
    pwsh -NoProfile -File scripts/e3d/increment_suite/Invoke-SuiteAll.ps1 -Who T0 -PlanOnly
.EXAMPLE
    # 只跑回放，两条道一起，只补还没有结果的
    pwsh -NoProfile -File scripts/e3d/increment_suite/Invoke-SuiteAll.ps1 -Who T0 -Layers replay -Parallel 2 -OnlyMissing
.EXAMPLE
    # 全部：宏加回放
    pwsh -NoProfile -File scripts/e3d/increment_suite/Invoke-SuiteAll.ps1 -Who T0
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Who,
    [string[]]$Layers = @('macro', 'replay'),
    [switch]$CollectOnly,
    [switch]$PlanOnly,
    [string[]]$Owner = @(),
    [string[]]$Source = @(),
    [string[]]$Status = @(),
    [string[]]$Case = @(),
    [string[]]$ReplayCase = @(),
    [string[]]$Backend = @(),
    [switch]$OnlyMissing,
    [switch]$OnlyRed,
    [switch]$IncludeKnownRed,
    [int]$Parallel = 1,
    [switch]$FailOnNotRun,
    [int]$WaitMinutes = 60,
    [string]$Report = '',
    [string]$LocalConfig = ''
)
$ErrorActionPreference = 'Stop'
$suiteDir = $PSScriptRoot
$repo = (Resolve-Path -LiteralPath (Join-Path $suiteDir '..\..\..')).Path
function Stop-With([int]$code, [string]$message) { Write-Host $message; exit $code }
function Split-List([string[]]$items) { @($items | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ }) }
function Say([string]$message) { Write-Host ('[{0}] {1}' -f (Get-Date -Format 'HH:mm:ss'), $message) }
function Format-Span([double]$seconds) {
    if ($seconds -lt 90) { return ('{0} 秒' -f [int][math]::Round($seconds)) }
    if ($seconds -lt 5400) { return ('{0} 分钟' -f [int][math]::Round($seconds / 60)) }
    return ('{0:0.0} 小时' -f ($seconds / 3600))
}

if ($Who -notmatch '^[A-Za-z0-9_-]+$') { Stop-With 2 '-Who 只用字母、数字、下划线、短横' }
$Layers = @(Split-List $Layers | ForEach-Object { $_.ToLowerInvariant() } | Select-Object -Unique)
foreach ($layer in $Layers) { if ($layer -notin @('macro', 'replay', 'l3')) { Stop-With 2 "不认识的层 '$layer'（macro / replay / l3）" } }
if ($CollectOnly -and $PlanOnly) { Stop-With 2 '-CollectOnly 和 -PlanOnly 只能给一个' }
if ($OnlyMissing -and $OnlyRed) { Stop-With 2 '-OnlyMissing 和 -OnlyRed 只能给一个' }
if ($CollectOnly) { $Layers = @() }
$Owner = @(Split-List $Owner); $Source = @(Split-List $Source); $Status = @(Split-List $Status); $Case = @(Split-List $Case); $ReplayCase = @(Split-List $ReplayCase)

if (-not $LocalConfig) { $LocalConfig = Join-Path $repo 'output\increment-suite\local.json' }
if (-not (Test-Path -LiteralPath $LocalConfig)) { Stop-With 2 "没有本机配置 $LocalConfig" }
$cfg = Get-Content -LiteralPath $LocalConfig -Raw -Encoding UTF8 | ConvertFrom-Json
$runsDir = [string]$cfg.runs_dir
if (-not $runsDir -or -not (Test-Path -LiteralPath $runsDir)) { Stop-With 2 "本机配置的 runs_dir 不在：$runsDir" }
$workspace = if ($cfg.PSObject.Properties['workspace'] -and $cfg.workspace) { [string]$cfg.workspace } else { '' }
if (-not $Report) { $Report = if ($workspace) { Join-Path $workspace 'SUITE-REPORT.md' } else { Join-Path $repo 'output\increment-suite\SUITE-REPORT.md' } }
$lanes = if ($cfg.PSObject.Properties['replay'] -and $cfg.replay.PSObject.Properties['lanes'] -and [int]$cfg.replay.lanes -ge 1) { [int]$cfg.replay.lanes } else { 1 }
if ($Parallel -lt 1) { $Parallel = 1 }
if ($Parallel -gt $lanes) { Write-Host "回放只有 $lanes 条道，-Parallel 按 $lanes 算"; $Parallel = $lanes }

# 被测后端：main（本地主线）在结果里叫「主线」；别的是本机配置 replay.backends 里登记的名字
$knownBackends = if ($cfg.PSObject.Properties['replay'] -and $cfg.replay.PSObject.Properties['backends']) { @($cfg.replay.backends.PSObject.Properties.Name) } else { @() }
$targets = [System.Collections.Generic.List[object]]::new()
foreach ($name in @(Split-List $Backend)) {
    if ($name -in @('main', '主线', 'local-debug')) { $target = [pscustomobject]@{ arg = ''; label = '主线' } }
    elseif ($knownBackends -contains $name) { $target = [pscustomobject]@{ arg = $name; label = $name } }
    else { Stop-With 2 "本机配置的 replay.backends 里没有 '$name'（有：main$(if ($knownBackends.Count) { '、' + ($knownBackends -join '、') })）" }
    if (-not @($targets | Where-Object { $_.label -eq $target.label }).Count) { $targets.Add($target) }
}
if (-not $targets.Count) { $targets.Add([pscustomobject]@{ arg = ''; label = '主线' }) }
$labels = @($targets | ForEach-Object { $_.label })

$coverageScript = Join-Path $suiteDir 'Get-SuiteCoverage.ps1'
$runScript = Join-Path $suiteDir 'Invoke-SuiteRun.ps1'
$replayScript = Join-Path $suiteDir 'Invoke-SuiteReplay.ps1'
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$outDir = Join-Path $runsDir "$Who\suite-all-$stamp"
[void](New-Item -ItemType Directory -Force -Path $outDir)
$steps = [System.Collections.Generic.List[object]]::new()   # 这一次做了什么：层、说明、结果、用时、退出码

function Read-Coverage([string]$out, [string]$json) {
    $coverageArgs = @('-NoProfile', '-File', $coverageScript, '-Quiet', '-LocalConfig', $LocalConfig)
    if ($out) { $coverageArgs += @('-Out', $out, '-Json', $json) }
    & pwsh @coverageArgs | Out-Host
    $code = $LASTEXITCODE
    if ($code -notin 0, 1) { Stop-With 2 "覆盖表没出成（Get-SuiteCoverage.ps1 退出码 $code）" }
    if (-not $json) { $json = [IO.Path]::ChangeExtension($(if ($workspace) { Join-Path $workspace 'COVERAGE.md' } else { Join-Path $repo 'output\increment-suite\COVERAGE.md' }), '.json') }
    return (Get-Content -LiteralPath $json -Raw -Encoding UTF8 | ConvertFrom-Json)
}

# ── 0. 先收一遍现成的证据：要跑哪些回放用例、上一次各用了多久，都从这里来（写在本次的证据目录里，不动正式的表）──
$before = Read-Coverage (Join-Path $outDir 'coverage-before.md') (Join-Path $outDir 'coverage-before.json')

# ── 1. 排计划 ──
# （PowerShell 的变量名不分大小写：这里的局部变量不能叫 $owner、$case，会和参数 -Owner、-Case 是同一个）
$ownerHit = { param([string]$name) (-not $Owner.Count) -or ($Owner -contains $name) -or ($name -eq '仓里' -and $Owner -contains 'suite') }
# 宏
$macroCases = @($before.cases | Where-Object {
        $c = $_
        $c.kind -eq 'case' -and (& $ownerHit $c.owner) -and
        ((-not $Source.Count) -or @($Source | Where-Object { $c.source -like "*$_*" }).Count) -and
        ((-not $Case.Count) -or ($Case -ccontains $c.id)) -and
        ((-not $Status.Count) -or ($Status -contains $c.status))
    })
$macroArgs = @('-Who', $Who, '-WaitMinutes', "$WaitMinutes", '-LocalConfig', $LocalConfig)
if ($Source.Count) { $macroArgs += @('-Source', ($Source -join ',')) }
if ($Owner.Count) { $macroArgs += @('-Owner', ($Owner -join ',')) }
if ($Case.Count) { $macroArgs += @('-Case', ($Case -join ',')) }
if ($Status.Count) { $macroArgs += @('-Status', ($Status -join ',')) }
# 回放：目录里有文件的回放用例 × 这次点的后端
$replayPlan = [System.Collections.Generic.List[object]]::new()
$replaySkipped = [ordered]@{ known_red = 0; has_result = 0; not_red = 0 }
foreach ($replay in @($before.replay_cases | Where-Object { $_.dir })) {
    if (-not (& $ownerHit ([string]$replay.owner))) { continue }
    if ($ReplayCase.Count -and ($ReplayCase -cnotcontains $replay.name)) { continue }
    if ($Case.Count -and -not @(@($replay.linked_by) | Where-Object { $Case -ccontains $_ }).Count) { continue }   # -Case：只跑这几个用例点到的回放用例
    if ($replay.known_red -and -not $IncludeKnownRed) { $replaySkipped.known_red++; continue }
    $full = $null
    foreach ($base in @($workspace, $repo)) { if ($base -and (Test-Path -LiteralPath (Join-Path $base $replay.dir))) { $full = Join-Path $base $replay.dir; break } }
    if (-not $full -and (Test-Path -LiteralPath $replay.dir)) { $full = $replay.dir }
    if (-not $full) { continue }
    foreach ($target in $targets) {
        $last = if ($replay.latest.PSObject.Properties[$target.label]) { $replay.latest.PSObject.Properties[$target.label].Value } else { $null }
        if ($OnlyMissing -and $last) { $replaySkipped.has_result++; continue }
        if ($OnlyRed -and (-not $last -or $last.verdict -ne 'fail')) { $replaySkipped.not_red++; continue }
        # 估时间：这一版上次用了多久；没有就看别的后端；都没有按 4 分钟
        $guess = if ($last -and $last.seconds) { [int]$last.seconds } else { 0 }
        if (-not $guess) { $other = @($replay.latest.PSObject.Properties | ForEach-Object { [int]$_.Value.seconds } | Where-Object { $_ -gt 0 }); if ($other.Count) { $guess = [int]($other | Measure-Object -Average).Average } }
        if (-not $guess) { $guess = 240 }
        $replayPlan.Add([pscustomobject]@{ name = [string]$replay.name; dir = $full; short_dir = [string]$replay.dir; owner = [string]$replay.owner; backend_arg = $target.arg; label = $target.label; guess = $guess })
    }
}
foreach ($item in $replayPlan) { if ("$($item.dir)$($item.name)" -match "'") { Stop-With 2 "回放用例的路径或名字里有单引号，跑不了：$($item.dir)\$($item.name)" } }
$replayGuess = [double](($replayPlan | ForEach-Object { $_.guess } | Measure-Object -Sum).Sum)

Write-Host ''
Write-Host ('这一次：{0}' -f $(if ($CollectOnly) { '一层都不跑，只收现成的证据' } elseif ($PlanOnly) { '只排计划（' + ($Layers -join '、') + '）' } else { '跑 ' + ($Layers -join '、') }))
if ($Layers -contains 'macro') {
    Write-Host ('  宏：选中 {0} 个用例' -f $macroCases.Count)
    if ($macroCases.Count) {
        $planLog = Join-Path $outDir 'macro.plan.log'
        & pwsh -NoProfile -File $runScript @macroArgs -PlanOnly *> $planLog
        $planText = @(Get-Content -LiteralPath $planLog -Encoding UTF8)
        $total = ($planText | ForEach-Object { if ($_ -match '共 (\d+) 步') { [int]$Matches[1] } } | Select-Object -Last 1)
        foreach ($line in ($planText | Where-Object { $_ -match '副本 ' })) { Write-Host ('    ' + $line.TrimEnd()) }
        # 一步一次 E3D 会话，十来秒；setup、排队另算
        if ($total) { Write-Host ('    共 {0} 步，一步一次 E3D 会话（各十来秒），不排队的话约 {1}；和别人轮着用会话锁时更长' -f $total, (Format-Span ($total * 14))) }
    }
}
if ($Layers -contains 'replay') {
    if (-not $replayPlan.Count) { Write-Host '  回放：没有要跑的（照这次的筛选，一条回放用例都没选中）' }
    else { Write-Host ('  回放：{0} 趟（{1} 条回放用例 × 后端 {2}）；按上一次的用时估约 {3}{4}' -f $replayPlan.Count, @($replayPlan | ForEach-Object { $_.name } | Select-Object -Unique).Count, ($labels -join '、'), (Format-Span ($replayGuess / $Parallel)), $(if ($Parallel -gt 1) { "（$Parallel 趟一起）" } elseif ($lanes -gt 1) { "（一趟一趟来；$lanes 条道都空着时加 -Parallel $lanes 更快）" } else { '' })) }
    $notes = @()
    if ($replaySkipped.known_red) { $notes += "标了 known_red 的 $($replaySkipped.known_red) 条不跑（-IncludeKnownRed 才跑）" }
    if ($replaySkipped.has_result) { $notes += "已经有结果的 $($replaySkipped.has_result) 趟不跑（-OnlyMissing）" }
    if ($replaySkipped.not_red) { $notes += "最近一趟不是红的 $($replaySkipped.not_red) 趟不跑（-OnlyRed）" }
    if ($notes.Count) { Write-Host ('    ' + ($notes -join '；')) }
    foreach ($group in ($replayPlan | Group-Object short_dir, label)) { Write-Host ('    {0,-40} {1,-6} {2,3} 趟，约 {3}' -f $group.Group[0].short_dir, $group.Group[0].label, $group.Count, (Format-Span (($group.Group | ForEach-Object { $_.guess } | Measure-Object -Sum).Sum))) }
}
if ($Layers -contains 'l3') { Write-Host '  L3：要隔离后端，现在没有入口——这一层不跑，报告里各用例照负责人的话记。' }
if ($PlanOnly) {
    Remove-Item -LiteralPath $outDir -Recurse -Force -ErrorAction SilentlyContinue   # 只排不跑：不留证据目录
    Write-Host ''; Write-Host '只排不跑。'
    exit 0
}

# ── 2. 跑宏 ──
if ($Layers -contains 'macro') {
    if (-not $macroCases.Count) { $steps.Add([pscustomobject]@{ layer = '宏'; what = '没有选中用例'; result = '没跑'; seconds = 0; code = $null; ok = $true }) }
    else {
        $log = Join-Path $outDir 'macro.console.log'
        $t0 = Get-Date
        Say "宏：开始（$($macroCases.Count) 个用例），逐批的输出也在 $log"
        & pwsh -NoProfile -File $runScript @macroArgs 2>&1 | Tee-Object -FilePath $log | Out-Host
        $code = $LASTEXITCODE
        $steps.Add([pscustomobject]@{
                layer = '宏'; what = "Invoke-SuiteRun.ps1，$($macroCases.Count) 个用例"; seconds = ((Get-Date) - $t0).TotalSeconds; code = $code
                result = $(switch ($code) { 0 { '全过' } 1 { '有不过或没轮到的' } 2 { '参数不对或清单核对不过' } default { "退出码 $code" } }); ok = ($code -in 0, 1)
            })
    }
}

# ── 3. 跑回放：一条用例一趟，同时最多 -Parallel 趟 ──
if ($Layers -contains 'replay') {
    if (-not $replayPlan.Count) { $steps.Add([pscustomobject]@{ layer = '回放'; what = '没有要跑的'; result = '没跑'; seconds = 0; code = $null; ok = $true }) }
    else {
        $replayLogs = Join-Path $outDir 'replay'
        [void](New-Item -ItemType Directory -Force -Path $replayLogs)
        $pwshExe = (Get-Process -Id $PID).Path
        $queue = [System.Collections.Generic.Queue[object]]::new()
        foreach ($item in $replayPlan) { $queue.Enqueue($item) }
        $running = [System.Collections.Generic.List[object]]::new()
        $finished = [System.Collections.Generic.List[object]]::new()
        $missed = 0; $stopped = $false
        $t0 = Get-Date
        Say "回放：开始，$($replayPlan.Count) 趟$(if ($Parallel -gt 1) { "，同时 $Parallel 趟" })；每一趟的输出在 $replayLogs"
        while ($queue.Count -or $running.Count) {
            while (-not $stopped -and $queue.Count -and $running.Count -lt $Parallel) {
                $item = $queue.Dequeue()
                $log = Join-Path $replayLogs ('{0}-{1}.console.log' -f $item.name, $(if ($item.backend_arg) { $item.backend_arg } else { 'main' }))
                # 子进程自己把输出收进日志：这边不用接管它的流
                $command = "& '$replayScript' -Who '$Who' -CasesDir '$($item.dir)' -Case '$($item.name)' -WaitMinutes $WaitMinutes -LocalConfig '$LocalConfig'" +
                $(if ($item.backend_arg) { " -Backend '$($item.backend_arg)'" } else { '' }) + $(if ($IncludeKnownRed) { ' -IncludeKnownRed' } else { '' }) + " *> '$log'; exit `$LASTEXITCODE"
                $psi = [Diagnostics.ProcessStartInfo]::new($pwshExe)
                foreach ($a in @('-NoProfile', '-Command', $command)) { $psi.ArgumentList.Add($a) }
                $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true; $psi.WorkingDirectory = $repo
                $running.Add([pscustomobject]@{ item = $item; proc = [Diagnostics.Process]::Start($psi); log = $log; started = Get-Date })
                Start-Sleep -Milliseconds 1200   # 两趟的排队票按提交时刻排，错开一点
            }
            Start-Sleep -Seconds 3
            foreach ($run in @($running)) {
                if (-not $run.proc.HasExited) { continue }
                $run.proc.WaitForExit()
                $code = $run.proc.ExitCode
                [void]$running.Remove($run)
                $word = switch ($code) { 0 { '过' } 1 { '不过' } 2 { '参数不对' } 6 { '没等到（排队或内存）' } 7 { '前置缺失或本机配置不对' } 8 { '同一趟已经在排或在跑，这次没排' } default { "入口退出码 $code" } }
                $finished.Add([pscustomobject]@{ name = $run.item.name; label = $run.item.label; code = $code; word = $word; seconds = ((Get-Date) - $run.started).TotalSeconds; log = $run.log })
                Say ('回放 {0}/{1} {2}（{3}）：{4}，{5}' -f $finished.Count, $replayPlan.Count, $run.item.name, $run.item.label, $word, (Format-Span ((Get-Date) - $run.started).TotalSeconds))
                if ($code -eq 6) { $missed++ } elseif ($code -in 0, 1) { $missed = 0 }
                if ($missed -ge 2 -and -not $stopped -and $queue.Count) { $stopped = $true; Say "连着两趟没等到，回放到此为止，剩下的 $($queue.Count) 趟不排了" }
            }
            if ($stopped -and -not $running.Count) { break }
        }
        $ranOk = @($finished | Where-Object { $_.code -in 0, 1 }).Count
        $odd = @($finished | Where-Object { $_.code -notin 0, 1 })
        $steps.Add([pscustomobject]@{
                layer = '回放'; what = "Invoke-SuiteReplay.ps1，$($replayPlan.Count) 趟（后端 $($labels -join '、')）"; seconds = ((Get-Date) - $t0).TotalSeconds; code = $null
                result = ("过 {0}、不过 {1}{2}{3}" -f @($finished | Where-Object { $_.code -eq 0 }).Count, @($finished | Where-Object { $_.code -eq 1 }).Count,
                    $(if ($odd.Count) { '、没跑成 ' + $odd.Count + '（' + ((@($odd | Group-Object word | ForEach-Object { "$($_.Name) $($_.Count)" })) -join '；') + '）' } else { '' }),
                    $(if ($queue.Count) { "、没排 $($queue.Count)" } else { '' }))
                ok = (-not $odd.Count -and -not $queue.Count); runs = @($finished)
            })
    }
}
if ($Layers -contains 'l3') { $steps.Add([pscustomobject]@{ layer = 'L3'; what = '要隔离后端，现在没有入口'; result = '没跑'; seconds = 0; code = $null; ok = $true }) }

# ── 4. 收：重出覆盖表（正式的那一份），读回给机器读的结果 ──
$doc = Read-Coverage '' ''
$rows = @($doc.cases)
$cases = @($rows | Where-Object { $_.kind -eq 'case' })
$windows = @($rows | Where-Object { $_.kind -eq 'window' })
$layerKeys = @($doc.layers.PSObject.Properties.Name)
$bad = @($rows | Where-Object { $_.overall -eq '不过' })
$gaps = @($rows | Where-Object { $_.overall -eq '已知缺口' })
$reds = @($doc.red_replays | Where-Object { $labels -contains $_.backend })
$looseReds = @($reds | Where-Object { $_.kind -eq 'unlinked' })
$notRunMeasured = @($rows | Where-Object { $_.four.macro -eq '没跑' -or $_.four.replay -eq '没跑' })
$layerTrouble = @($steps | Where-Object { -not $_.ok })
$exitCode = if ($bad.Count -or $looseReds.Count) { 1 } elseif ($layerTrouble.Count) { 4 } elseif ($FailOnNotRun -and $notRunMeasured.Count) { 3 } else { 0 }
$exitWord = switch ($exitCode) {
    0 { '没有不过' }
    1 { '有不过' }
    3 { '没有不过，但宏、回放两层里还有没跑的' }
    4 { '没有不过，但这次点的层里有没跑成的' }
}

# ── 5. 写总报告 ──
function Format-Cell([string]$text, [int]$max = 0) {
    $t = (($text -replace '\r?\n', ' ') -replace '\|', '｜').Trim()
    if ($max -gt 0 -and $t.Length -gt $max) { $t = $t.Substring(0, $max) + '…' }
    return $t
}
# 一格里写什么：过 / 不过 / 缺口 / 没跑 / —；宏、回放两层没有证据、取的是负责人的话时带 °
function Format-Four([string]$four, [bool]$measured = $true) {
    $word = switch ($four) { '过' { '过' } '不过' { '**不过**' } '已知缺口' { '缺口' } '不适用' { '—' } default { '没跑' } }
    if (-not $measured -and $four -in @('过', '不过', '已知缺口')) { $word += '°' }
    return $word
}
$ctNames = @{}
foreach ($ct in @($doc.change_types)) { $ctNames[[string]$ct.id] = [string]$ct.name }
$sb = [System.Text.StringBuilder]::new()
function Add-Line([string]$line = '') { [void]$sb.AppendLine($line) }
$now = Get-Date -Format 'yyyy-MM-dd HH:mm'
$ranWhat = if ($CollectOnly) { '这一次一层都没跑，只收现成的证据' } else { '这一次跑了：' + (($Layers | ForEach-Object { switch ($_) { 'macro' { '宏' } 'replay' { '回放' } 'l3' { 'L3（没有入口，等于没跑）' } } }) -join '、') }

Add-Line '# 增量套件总报告：情况 × 用例 × 各层结果'
Add-Line
Add-Line ('> 生成的，别手改。生成时刻 {0}；命令 `scripts/e3d/increment_suite/Invoke-SuiteAll.ps1`；{1}。' -f $now, $ranWhat)
Add-Line '> 这里按用例看；按变更类型看的那一张是同时重出的 `COVERAGE.md`（判法也写在那边第五节）。'
Add-Line
Add-Line '## 一、结论'
Add-Line
Add-Line ('- **退出码 {0}：{1}。**' -f $exitCode, $exitWord)
Add-Line ('- 清单 {0} 个用例、片段里登记的窗 {1} 个，共 {2} 条：过 {3}、不过 {4}、已知缺口 {5}、没跑 {6}。' -f $cases.Count, $windows.Count, $rows.Count, @($rows | Where-Object { $_.overall -eq '过' }).Count, $bad.Count, $gaps.Count, @($rows | Where-Object { $_.overall -eq '没跑' }).Count)
$replayFiles = @($doc.replay_cases | Where-Object { $_.dir })
foreach ($label in $labels) {
    $latest = @($replayFiles | Where-Object { $_.latest.PSObject.Properties[$label] } | ForEach-Object { $_.latest.PSObject.Properties[$label].Value })
    $mine = @($reds | Where-Object { $_.backend -eq $label })
    Add-Line ('- 回放用例 {0} 条，在 {1} 上：最近一趟过 {2}、红 {3}（自己声明本来就红 {4}、点到它的用例声明了缺口 {5}、连累用例不过 {6}、**没声明也没人认领 {7}**）、一趟都没跑过 {8}。' -f $replayFiles.Count, $label,
        @($latest | Where-Object { $_.verdict -eq 'pass' }).Count, @($latest | Where-Object { $_.verdict -eq 'fail' }).Count,
        @($mine | Where-Object { $_.kind -eq 'declared_red' }).Count, @($mine | Where-Object { $_.kind -eq 'known_gap' }).Count, @($mine | Where-Object { $_.kind -eq 'red' }).Count, @($mine | Where-Object { $_.kind -eq 'unlinked' }).Count,
        ($replayFiles.Count - $latest.Count))
}
$standalone = @($replayFiles | Where-Object { -not @($_.linked_by).Count })
# 只在回放层的用例在某个后端上算什么：过 / 不过 / 已知缺口（红了，但用例自己声明了本来就红）/ 没跑
function Get-ReplayFour($replay, [string]$label) {
    $last = if ($replay.latest.PSObject.Properties[$label]) { $replay.latest.PSObject.Properties[$label].Value } else { $null }
    if (-not $last) { return '没跑' }
    if ($last.verdict -eq 'pass') { return '过' }
    if ($replay.declared_red) { return '已知缺口' }
    return '不过'
}
if ($standalone.Count) {
    $first = $labels[0]
    $fours = @($standalone | ForEach-Object { Get-ReplayFour $_ $first })
    Add-Line ('- 这 {0} 条回放用例里有 {1} 条不挂在任何用例或窗上——只在回放层的情况（管线行为、会话机制这一类造不出宏的），逐条见第三节；在 {2} 上：过 {3}、不过 {4}、已知缺口 {5}、没跑 {6}。' -f $replayFiles.Count, $standalone.Count, $first,
        @($fours | Where-Object { $_ -eq '过' }).Count, @($fours | Where-Object { $_ -eq '不过' }).Count, @($fours | Where-Object { $_ -eq '已知缺口' }).Count, @($fours | Where-Object { $_ -eq '没跑' }).Count)
}
$reach = @($doc.change_types | Group-Object reach | Sort-Object Count -Descending | ForEach-Object { "$($_.Name) $($_.Count)" }) -join '；'
$empty = @($doc.change_types | Where-Object { $_.cases -eq 0 -and $_.windows -eq 0 -and $_.reach -ne '不适用' })
Add-Line ('- 变更类型 {0} 类，各类走到哪：{1}。用例和窗都没有的 {2} 类{3}。' -f @($doc.change_types).Count, $reach, $empty.Count, $(if ($empty.Count) { '：' + (($empty | ForEach-Object { '{0}（{1}）' -f $_.id, (Format-Cell ([string]$_.name) 14) }) -join '、') } else { '' }))
Add-Line
Add-Line '各层（每个用例、每个窗在每一层一个词）：'
Add-Line
Add-Line '| 层 | 过 | 不过 | 已知缺口 | 没跑 | 不适用 | 这一层的结论从哪来 |'
Add-Line '|---|---|---|---|---|---|---|'
$layerSource = @{
    macro  = '实测：跑宏入口的流水账，每条腿最近一次写步'
    export = '负责人写在片段里的话'
    plan   = '负责人写在片段里的话'
    replay = '实测：回放入口每一趟的结果，按片段里点到名字的回放用例挂；没点到的取负责人的话'
    gen    = '负责人写在片段里的话'
    l3     = '负责人写在片段里的话（这一层没有入口）'
}
foreach ($key in $layerKeys) {
    $count = $doc.counts.by_layer.PSObject.Properties[$key].Value
    Add-Line ('| {0} | {1} | {2} | {3} | {4} | {5} | {6} |' -f $doc.layers.PSObject.Properties[$key].Value, $count.'过', $count.'不过', $count.'已知缺口', $count.'没跑', $count.'不适用', $layerSource[$key])
}
Add-Line
Add-Line '### 不过的'
Add-Line
if (-not $bad.Count -and -not $looseReds.Count) { Add-Line '没有。' }
foreach ($row in $bad) {
    $where = @($layerKeys | Where-Object { $row.four.PSObject.Properties[$_].Value -eq '不过' } | ForEach-Object { '{0}（{1}）' -f $doc.layers.PSObject.Properties[$_].Value, (Format-Cell ([string]$row.said.PSObject.Properties[$_].Value) 80) })
    Add-Line ('- `{0}`（{1}{2}）：{3}。{4}' -f $row.id, $row.owner, $(if ($row.kind -eq 'window') { '，窗' } else { '' }), ($where -join '；'), $(if (@($row.replay_cases).Count) { '回放用例：' + ((@($row.replay_cases) | Select-Object -First 6) -join '、') } else { '' }))
}
foreach ($red in $looseReds) { Add-Line ('- 回放用例 `{0}`（{1}，{2} 那一趟，`{3}`）：红，用例里没有声明本来就红，也没有哪个套件用例认领它。' -f $red.case, $red.backend, ($red.time -replace '^\d{4}-\d{2}-\d{2} ', '' -replace ':\d{2}$', ''), $red.where) }
Add-Line
Add-Line '### 这一次做了什么'
Add-Line
if (-not $steps.Count) { Add-Line '一层都没跑，只收了现成的证据（流水账、各人的回放结果、片段里的话）。' }
else {
    Add-Line '| 层 | 做了什么 | 结果 | 用时 |'
    Add-Line '|---|---|---|---|'
    foreach ($step in $steps) { Add-Line ('| {0} | {1} | {2} | {3} |' -f $step.layer, $step.what, $step.result, $(if ($step.seconds) { Format-Span $step.seconds } else { '—' })) }
    $replayStep = $steps | Where-Object { $_.layer -eq '回放' -and $_.PSObject.Properties['runs'] } | Select-Object -First 1
    if ($replayStep) {
        $notGreen = @($replayStep.runs | Where-Object { $_.code -ne 0 })
        if ($notGreen.Count) { Add-Line; Add-Line ('这一次回放里不是过的 {0} 趟：{1}。' -f $notGreen.Count, (($notGreen | ForEach-Object { '`{0}`（{1}，{2}）' -f $_.name, $_.label, $_.word }) -join '、')) }
    }
}
Add-Line
Add-Line '## 二、情况 × 用例 × 各层结果'
Add-Line
Add-Line '一格一个词：过 / **不过** / 缺口（已知缺口）/ 没跑 / —（这一层对它不适用）。「宏」「回放」带 ° 的是没有证据、取的负责人的话；「导出」「规划」「对导出」「L3」四栏都是负责人的话。「结论」：有一层不过就是不过；没有不过、但声明了已知缺口或有一层落在缺口上是缺口；再不然有一层过就是过。主清单的用例自己不带情况说明，这一栏写的是它归到的变更类型。'
foreach ($group in ($rows | Group-Object source)) {
    $first = $group.Group[0]
    $windowsHere = @($group.Group | Where-Object { $_.kind -eq 'window' }).Count
    Add-Line
    Add-Line ('### {0}（{1}，{2} 个用例{3}）' -f $group.Name, $(if ($first.owner -eq 'suite') { '主清单' } else { $first.owner }), ($group.Count - $windowsHere), $(if ($windowsHere) { "、$windowsHere 个窗" } else { '' }))
    Add-Line
    Add-Line '| 用例 | 情况 | 格 | 宏 | 导出 | 规划 | 回放 | 对导出 | L3 | 结论 |'
    Add-Line '|---|---|---|---|---|---|---|---|---|---|'
    foreach ($row in $group.Group) {
        $situation = if ($row.situation) { [string]$row.situation } else { (@($row.change_types | ForEach-Object { $ctNames[[string]$_] } | Where-Object { $_ }) -join '；') }
        Add-Line ('| `{0}`{1} | {2} | {3} | {4} | {5} | {6} | {7} | {8} | {9} | {10} |' -f $row.id, $(if ($row.kind -eq 'window') { '（窗）' } else { '' }), (Format-Cell $situation 56),
            ((@($row.change_types) | ForEach-Object { $_ -replace '^CT-', '' }) -join ' '),
            (Format-Four $row.four.macro ([bool]$row.macro_measured)), (Format-Four $row.four.export), (Format-Four $row.four.plan),
            (Format-Four $row.four.replay ([bool]$row.replay_measured)), (Format-Four $row.four.gen), (Format-Four $row.four.l3), (Format-Four $row.overall))
    }
}
Add-Line
Add-Line '## 三、只在回放层的用例'
Add-Line
if (-not $standalone.Count) { Add-Line '没有：每一条回放用例都挂在某个用例或窗上。' }
else {
    $otherLabels = @($doc.backends | Where-Object { $labels -notcontains $_ })
    Add-Line ('没有宏、也不挂在哪个用例或窗上的回放用例 {0} 条：会话机制、后端管线行为这一类只能在回放里造的情况，一条就是一个用例。结论只有回放这一层：过 / **不过** / 缺口（红了，但用例自己声明了本来就红）/ 没跑。「情况」取自用例文件里的 `_doc`。' -f $standalone.Count)
    Add-Line
    Add-Line ('| 回放用例 | 谁 | 情况 | 登记号 | ' + ($labels -join ' | ') + ' | 别的后端 |')
    Add-Line ('|---|---|---|---|' + (($labels | ForEach-Object { '---' }) -join '|') + '|---|')
    foreach ($replay in ($standalone | Sort-Object dir, name)) {
        $cells = @($labels | ForEach-Object { Format-Four (Get-ReplayFour $replay $_) })
        $others = @($otherLabels | Where-Object { $replay.latest.PSObject.Properties[$_] } | ForEach-Object { '{0} {1}' -f $_, $(if ($replay.latest.PSObject.Properties[$_].Value.verdict -eq 'pass') { '过' } else { '红' }) }) -join '；'
        Add-Line ('| `{0}` | {1} | {2} | {3} | {4} | {5} |' -f $replay.name, $replay.owner, (Format-Cell ([string]$replay.doc) 110), ((@($replay.registry) | Select-Object -First 4) -join ' '), ($cells -join ' | '), $others)
    }
}
Add-Line
Add-Line '## 四、已知缺口'
Add-Line
if (-not $gaps.Count) { Add-Line '没有。' }
else {
    Add-Line '负责人声明了缺口的用例和窗，以及虽然没声明、但它点到的回放用例自己标了「本来就红」的。「落在缺口上的层」空着 = 各层照现在的行为都过（缺口被写成了期望，或者只在片段里记了一笔）。只在回放层的用例里声明了本来就红的，在第六节。'
    Add-Line
    Add-Line '| 用例 | 谁 | 落在缺口上的层 | 现在的表现（片段原文，截短） | 票 |'
    Add-Line '|---|---|---|---|---|'
    foreach ($row in $gaps) {
        $onGap = @($layerKeys | Where-Object { $row.four.PSObject.Properties[$_].Value -eq '已知缺口' } | ForEach-Object { $doc.layers.PSObject.Properties[$_].Value }) -join '、'
        $text = [string]$row.known_gap
        if (-not $text) {
            # 片段里没写：它是因为点到的回放用例自己标了本来就红才落在缺口上的
            $via = @($doc.red_replays | Where-Object { $_.kind -eq 'declared_red' -and @($_.cases) -contains $row.id } | ForEach-Object { $_.case } | Select-Object -Unique)
            if ($via.Count) { $text = '片段里没写；它点到的回放用例自己标了本来就红：' + ($via -join '、') }
        }
        Add-Line ('| `{0}`{1} | {2} | {3} | {4} | {5} |' -f $row.id, $(if ($row.kind -eq 'window') { '（窗）' } else { '' }), $row.owner, $onGap, (Format-Cell $text 170), (Format-Cell ((@($row.tickets)) -join '、') 60))
    }
}
Add-Line
Add-Line '## 五、没跑的在哪'
Add-Line
Add-Line '每一层还没有结论的用例和窗，按负责人数。'
Add-Line
$owners = @($rows | ForEach-Object { $_.owner } | Select-Object -Unique)
Add-Line ('| 层 | ' + (($owners | ForEach-Object { if ($_ -eq 'suite') { '主清单' } else { $_ } }) -join ' | ') + ' | 合计 |')
Add-Line ('|---|' + (($owners | ForEach-Object { '---' }) -join '|') + '|---|')
foreach ($key in $layerKeys) {
    $cells = @($owners | ForEach-Object { $o = $_; @($rows | Where-Object { $_.owner -eq $o -and $_.four.PSObject.Properties[$key].Value -eq '没跑' }).Count })
    Add-Line ('| {0} | {1} | {2} |' -f $doc.layers.PSObject.Properties[$key].Value, ($cells -join ' | '), ($cells | Measure-Object -Sum).Sum)
}
Add-Line
Add-Line '- L3 这一层现在没有入口（要一台不连线上库的隔离后端），所以全是没跑。'
Add-Line '- 「回放」没跑 = 片段里没有点到任何回放用例，负责人也没写结论；这些用例只走到了宏（和负责人自述的导出、规划）。'
Add-Line
Add-Line '## 六、回放用例里红的、没跑过的'
Add-Line
if (-not $reds.Count) { Add-Line ('在 {0} 上没有最近一趟是红的回放用例。' -f ($labels -join '、')) }
else {
    Add-Line ('在 {0} 上最近一趟是红的 {1} 条：' -f ($labels -join '、'), $reds.Count)
    Add-Line
    Add-Line '| 回放用例 | 后端 | 哪一趟 | 算哪一种 | 说明 |'
    Add-Line '|---|---|---|---|---|'
    $kindWord = @{ declared_red = '自己声明本来就红'; known_gap = '点到它的用例声明了缺口'; red = '连累用例不过'; unlinked = '**没声明也没人认领**'; stale = '旧结果，用例文件已经不在' }
    foreach ($red in ($reds | Sort-Object { @('unlinked', 'red', 'known_gap', 'declared_red', 'stale').IndexOf([string]$_.kind) }, case)) {
        Add-Line ('| `{0}` | {1} | {2} `{3}` | {4} | {5} |' -f $red.case, $red.backend, ($red.time -replace '^\d{4}-\d{2}-\d{2} ', '' -replace ':\d{2}$', ''), $red.where, $kindWord[[string]$red.kind], (Format-Cell ([string]$red.note) 150))
    }
}
$otherReds = @($doc.red_replays | Where-Object { $labels -notcontains $_.backend })
if ($otherReds.Count) { Add-Line; Add-Line ('别的后端上最近一趟是红的另有 {0} 条（{1}），不进这一次的退出码，明细在 `COVERAGE.md` 第一节。' -f $otherReds.Count, ((@($otherReds | Group-Object backend | ForEach-Object { "$($_.Name) $($_.Count)" })) -join '、')) }
$never = @($replayFiles | Where-Object { $replay = $_; -not @($labels | Where-Object { $replay.latest.PSObject.Properties[$_] }).Count })
if ($never.Count) {
    Add-Line
    Add-Line ('在 {0} 上一趟都没跑过的回放用例 {1} 条：{2}。' -f ($labels -join '、'), $never.Count, ((@($never | Group-Object dir | ForEach-Object { '`' + $_.Name + '` ' + (($_.Group | ForEach-Object { '`' + $_.name + '`' + $(if ($_.known_red) { '（known_red）' } else { '' }) }) -join '、') })) -join '；'))
}
if (@($doc.catalogs).Count) {
    Add-Line
    Add-Line '## 七、各人的目录和清单对不对得上'
    Add-Line
    Add-Line '只对名字（各人的目录是手写的）。「清单里没有的名字」= 目录里出现过、长得像用例号、但哪一份清单里都没有：计划了没做的、改了名的、写了宏还没登记的。'
    Add-Line
    Add-Line '| 谁 | 清单里的用例 + 窗 | 目录里没提到的 | 目录里有、清单里没有的名字 |'
    Add-Line '|---|---|---|---|'
    foreach ($row in @($doc.catalogs)) {
        $missing = if (-not $row.file) { '（没有目录文件）' } elseif (@($row.missing).Count) { "$(@($row.missing).Count) 个：" + ((@($row.missing) | Select-Object -First 8 | ForEach-Object { '`' + $_ + '`' }) -join '、') } else { '0' }
        $extra = if (@($row.extra).Count) { "$(@($row.extra).Count) 个，如 " + ((@($row.extra) | Select-Object -First 6 | ForEach-Object { '`' + $_ + '`' }) -join '、') + '（全部名字在 `COVERAGE.md` 第六节）' } else { '0' }
        Add-Line ('| {0} | {1} + {2} | {3} | {4} |' -f $row.owner, $row.cases, $row.windows, $missing, $extra)
    }
}
Add-Line
Add-Line '## 怎么重出、怎么跑'
Add-Line
Add-Line '```powershell'
Add-Line '# 不跑，只按现成的证据重出覆盖表和这份报告'
Add-Line 'pwsh -NoProfile -File scripts/e3d/increment_suite/Invoke-SuiteAll.ps1 -Who <你> -CollectOnly'
Add-Line '# 会跑什么、估多久'
Add-Line 'pwsh -NoProfile -File scripts/e3d/increment_suite/Invoke-SuiteAll.ps1 -Who <你> -PlanOnly'
Add-Line '# 全部：宏（E3D 私有副本）加回放（自己起后端）'
Add-Line 'pwsh -NoProfile -File scripts/e3d/increment_suite/Invoke-SuiteAll.ps1 -Who <你>'
Add-Line '```'
Add-Line
Add-Line '退出码：0 没有不过；1 有不过（用例或窗有一层不过，或者有回放用例在这次点的后端上红着、没声明也没人认领）；2 参数或输入不对；3 没有不过但宏、回放里还有没跑的（只在 `-FailOnNotRun` 时）；4 没有不过但这次点的层里有没跑成的。'

$reportDir = Split-Path -Parent $Report
if ($reportDir -and -not (Test-Path -LiteralPath $reportDir)) { [void](New-Item -ItemType Directory -Force -Path $reportDir) }
[IO.File]::WriteAllText($Report, $sb.ToString(), (New-Object Text.UTF8Encoding($false)))

# 这一次的记录（机器读）
$summary = [ordered]@{
    who = $Who; started = $stamp; finished = (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'); layers = @($Layers); collect_only = [bool]$CollectOnly; backends = @($labels)
    exit_code = $exitCode; verdict = $exitWord
    counts = [ordered]@{ cases = $cases.Count; windows = $windows.Count; pass = @($rows | Where-Object { $_.overall -eq '过' }).Count; fail = $bad.Count; known_gap = $gaps.Count; not_run = @($rows | Where-Object { $_.overall -eq '没跑' }).Count; loose_red_replays = $looseReds.Count }
    steps = @($steps); report = $Report
}
if ($steps.Count) { [IO.File]::WriteAllText((Join-Path $outDir 'suite-all.json'), ((ConvertTo-Json -InputObject $summary -Depth 6) + "`n"), (New-Object Text.UTF8Encoding($false))) }
else { Remove-Item -LiteralPath $outDir -Recurse -Force -ErrorAction SilentlyContinue }   # 一层都没跑：这一次没有自己的证据，目录不留

# ── 6. 说结果 ──
Write-Host ''
Write-Host ('{0} 个用例、{1} 个窗：过 {2}、不过 {3}、已知缺口 {4}、没跑 {5}' -f $cases.Count, $windows.Count, $summary.counts.pass, $bad.Count, $gaps.Count, $summary.counts.not_run)
foreach ($key in $layerKeys) {
    $count = $doc.counts.by_layer.PSObject.Properties[$key].Value
    Write-Host ('  {0,-4} 过 {1,3}  不过 {2,2}  已知缺口 {3,2}  没跑 {4,3}  不适用 {5,3}' -f $doc.layers.PSObject.Properties[$key].Value, $count.'过', $count.'不过', $count.'已知缺口', $count.'没跑', $count.'不适用')
}
foreach ($row in $bad) { Write-Host ('  不过：{0}（{1}{2}）' -f $row.id, $row.owner, $(if ($row.kind -eq 'window') { '，窗' } else { '' })) }
foreach ($red in $looseReds) { Write-Host ('  不过：回放用例 {0}（{1}，{2}）红着，没声明也没人认领' -f $red.case, $red.backend, $red.where) }
foreach ($step in $layerTrouble) { Write-Host ('  没跑成：{0}——{1}' -f $step.layer, $step.result) }
Write-Host ("总报告 → $Report")
Write-Host ("退出码 {0}：{1}" -f $exitCode, $exitWord)
exit $exitCode
