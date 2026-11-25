#requires -Version 7
<#
把旧页面跑两遍的走查结果录成基线（规范 048）：第一遍存进基线，第二遍只用来核对、量截图的波动。

用法：
  pwsh tests\walk-all.ps1 -Rounds overview -Out <目录A>                     旧页面先跑两遍
  pwsh tests\walk-all.ps1 -Rounds overview -Out <目录B>
  pwsh tests\walk-baseline.ps1 -A <目录A> -B <目录B> -Rounds overview          只核对
  pwsh tests\walk-baseline.ps1 -A <目录A> -B <目录B> -Rounds overview -Write   核对通过以后写进基线

两遍要一致才写：
  1. 每份场景的断言（名字和过没过）、做不下去的步骤，两遍相同；
  2. 请求记录按 reqlog-diff.js 的规则一致；
  3. 页面结构记录（这一轮有的话）按 dom-diff.js 逐行相同。
截图不要求相同：shot-diff.js --write-noise 量出每张图两遍之间的差异占比，就是对拍新页面时允许的波动。

写进基线（walk-plan.json 的 baseline 目录）的：logs\<场景>.txt（走查输出。仓库忽略 *.log，所以换扩展名）、
reqlog\<场景>.reqlog.jsonl、shots\<轮>\、dom\<轮>\、shot-noise\<轮>.json，再按基线里全部场景的走查输出重写 summary.txt。
两遍跑的必须是同一个页面（summary.txt 里页面的 sha256 相同）。

退出码：0 两遍一致（带 -Write 时已写入），1 两遍不一致，2 用法或目录不对。
#>
param(
    [Parameter(Mandatory)][string]$A,
    [Parameter(Mandatory)][string]$B,
    # 哪几轮，逗号分开；不写就是 walk-plan.json 里的全部
    [string[]]$Rounds = @(),
    [switch]$Write
)
$ErrorActionPreference = 'Stop'
$oldEncoding = [Console]::OutputEncoding
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$plan = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'walk-plan.json') -Encoding utf8 | ConvertFrom-Json -AsHashtable
$baseline = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot $plan.baseline))
$A = [IO.Path]::GetFullPath($A)
$B = [IO.Path]::GetFullPath($B)
$Rounds = @($Rounds | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
if ($Rounds.Count -eq 0) { $Rounds = @($plan.rounds.Keys) }

function Exit-With([int]$code, [string]$msg) {
    if ($msg) { Write-Output $msg }
    [Console]::OutputEncoding = $oldEncoding
    exit $code
}
$unknown = @($Rounds | Where-Object { -not $plan.rounds.ContainsKey($_) })
if ($unknown.Count -gt 0) { Exit-With 2 "不认识的轮：$($unknown -join '、')" }
foreach ($d in $A, $B) {
    if (-not (Test-Path -LiteralPath (Join-Path $d 'summary.txt'))) { Exit-With 2 "$d 不是 walk-all.ps1 的结果目录（没有 summary.txt）" }
}
function Get-PageSha([string]$dir) {
    [regex]::Match((Get-Content -Raw -LiteralPath (Join-Path $dir 'summary.txt') -Encoding utf8), 'sha256 开头 ([0-9a-f]*)').Groups[1].Value
}
$sha = Get-PageSha $A
if (-not $sha -or $sha -ne (Get-PageSha $B)) { Exit-With 2 "两遍跑的不是同一个页面（$sha / $(Get-PageSha $B)）" }

# 走查输出里的断言和做不下去的步骤，读法和 walk-verdict.js 的 parseLog 一样：括号里的细节不算，同名的按出现次序区分
function Read-Outcomes([string]$file) {
    $seen = @{}
    $out = [System.Collections.Generic.List[string]]::new()
    foreach ($line in Get-Content -LiteralPath $file -Encoding utf8) {
        if ($line -match '^(OK {3}|FAIL )(.*)$') {
            $ok = $Matches[1].StartsWith('OK')
            $rest = $Matches[2]
            $cut = if ($rest.EndsWith(')')) { $rest.IndexOf('  (') } else { -1 }
            $label = if ($cut -ge 0) { $rest.Substring(0, $cut) } else { $rest }
            $seen[$label] = 1 + [int]$seen[$label]
            $out.Add("$(if ($ok) { 'OK  ' } else { 'FAIL' }) $label$(if ($seen[$label] -gt 1) { " #$($seen[$label])" })")
        } elseif ($line.StartsWith('STEP-FAIL ')) {
            $text = $line.Substring('STEP-FAIL '.Length)
            $colon = $text.LastIndexOf(': ')
            $out.Add('STEP-FAIL ' + $(if ($colon -ge 0) { $text.Substring(0, $colon) } else { $text }))
        }
    }
    , $out
}

$node = (Get-Command node).Source
$tool = { param($name) Join-Path $PSScriptRoot $name }
$noiseTmp = Join-Path ([IO.Path]::GetTempPath()) "walk-baseline-$PID"
New-Item -ItemType Directory -Force -Path $noiseTmp | Out-Null
$bad = 0

foreach ($round in $Rounds) {
    Write-Output "===== $round"
    foreach ($scenario in $plan.rounds[$round]) {
        $name = [IO.Path]::GetFileNameWithoutExtension($scenario)
        $logA = Join-Path $A "$name.log"
        $logB = Join-Path $B "$name.log"
        if (-not (Test-Path -LiteralPath $logA) -or -not (Test-Path -LiteralPath $logB)) { Write-Output "  $scenario：缺走查输出"; $bad++; continue }
        $oa = Read-Outcomes $logA
        $ob = Read-Outcomes $logB
        $diff = @(Compare-Object -ReferenceObject @($oa) -DifferenceObject @($ob) -SyncWindow 0)
        $total = [string](Get-Content -LiteralPath $logA -Encoding utf8 | Where-Object { $_ -match '^== ' } | Select-Object -Last 1)
        if ($diff.Count -gt 0) {
            $bad++
            Write-Output "  $scenario：两遍的断言不一样（← 只在第一遍，→ 只在第二遍）"
            foreach ($d in $diff) { Write-Output "    $(if ($d.SideIndicator -eq '<=') { '←' } else { '→' }) $($d.InputObject)" }
        } else {
            Write-Output "  $scenario：两遍的断言相同（$($total -replace '^== ', '')）"
        }
        $reqArgs = @((& $tool 'reqlog-diff.js'), (Join-Path $A "$name.reqlog.jsonl"), (Join-Path $B "$name.reqlog.jsonl"))
        # 这份场景请求对拍的额外规则（只比键的字段、写请求按目标分串），登记在 walk-plan.json 的 reqlog 里
        $reqRule = if ($plan.ContainsKey('reqlog')) { $plan.reqlog[$scenario] } else { $null }
        if ($reqRule -and $reqRule.ignoreBody) { $reqArgs += @('--ignore-body', (@($reqRule.ignoreBody) -join ',')) }
        if ($reqRule -and $reqRule.writesByOrigin) { $reqArgs += '--writes-by-origin' }
        $req = & $node @reqArgs 2>&1 | ForEach-Object { "$_" }
        if ($LASTEXITCODE -ne 0) {
            $bad++
            Write-Output "  $scenario：两遍的请求记录不一致"
            $req | Select-Object -First 30 | ForEach-Object { Write-Output "    $_" }
        } else {
            Write-Output "  $scenario：两遍的请求记录一致（$(($req | Where-Object { $_ -match '^(旧页面|新页面)：' } | Select-Object -First 1) -replace '^旧页面：', '')）"
        }
    }
    $domA = Join-Path $A "dom\$round"
    if (Test-Path -LiteralPath $domA) {
        $dom = & $node (& $tool 'dom-diff.js') $domA (Join-Path $B "dom\$round") 2>&1 | ForEach-Object { "$_" }
        if ($LASTEXITCODE -ne 0) {
            $bad++
            Write-Output '  两遍的页面结构记录不一样'
            $dom | Where-Object { $_ -notmatch '^OK ' } | Select-Object -First 40 | ForEach-Object { Write-Output "    $_" }
        } else {
            Write-Output "  页面结构记录两遍逐行相同（$(@(Get-ChildItem -LiteralPath $domA -Filter '*.txt').Count) 份）"
        }
    }
    $shotsA = Join-Path $A "shots\$round"
    if (Test-Path -LiteralPath $shotsA) {
        $noise = Join-Path $noiseTmp "$round.json"
        $null = & $node (& $tool 'shot-diff.js') $shotsA (Join-Path $B "shots\$round") --write-noise $noise 2>&1
        if (-not (Test-Path -LiteralPath $noise)) { $bad++; Write-Output '  截图波动没量成'; continue }
        $vals = (Get-Content -Raw -LiteralPath $noise -Encoding utf8 | ConvertFrom-Json -AsHashtable)
        $over = @($vals.GetEnumerator() | Where-Object { $_.Value -gt 0.5 } | Sort-Object Value -Descending | ForEach-Object { "$($_.Key) $($_.Value)%" })
        Write-Output "  截图 $($vals.Count) 张，两遍差异超过 0.5% 的 $($over.Count) 张$(if ($over.Count) { '：' + ($over -join '，') })"
    }
}

if ($bad -gt 0) { Exit-With 1 "== 两遍不一致：$bad 处，没有写基线" }
if (-not $Write) { Exit-With 0 '== 两遍一致。加 -Write 写进基线' }

foreach ($sub in 'logs', 'reqlog', 'shots', 'dom', 'shot-noise') { New-Item -ItemType Directory -Force -Path (Join-Path $baseline $sub) | Out-Null }
foreach ($round in $Rounds) {
    foreach ($scenario in $plan.rounds[$round]) {
        $name = [IO.Path]::GetFileNameWithoutExtension($scenario)
        Copy-Item -LiteralPath (Join-Path $A "$name.log") -Destination (Join-Path $baseline "logs\$name.txt") -Force
        Copy-Item -LiteralPath (Join-Path $A "$name.reqlog.jsonl") -Destination (Join-Path $baseline "reqlog\$name.reqlog.jsonl") -Force
    }
    foreach ($kind in 'shots', 'dom') {
        $from = Join-Path $A "$kind\$round"
        $to = Join-Path $baseline "$kind\$round"
        if (Test-Path -LiteralPath $to) { Remove-Item -LiteralPath $to -Recurse -Force }
        if (Test-Path -LiteralPath $from) { Copy-Item -LiteralPath $from -Destination $to -Recurse }
    }
    $noise = Join-Path $noiseTmp "$round.json"
    if (Test-Path -LiteralPath $noise) { Copy-Item -LiteralPath $noise -Destination (Join-Path $baseline "shot-noise\$round.json") -Force }
}
Remove-Item -LiteralPath $noiseTmp -Recurse -Force

# summary.txt：基线里每份场景的结果行，按 walk-plan.json 的轮和场景排
function Get-Total([string]$file) { [string](Get-Content -LiteralPath $file -Encoding utf8 | Where-Object { $_ -match '^== ' } | Select-Object -Last 1) }
$lines = @("走查基线（walk-baseline.ps1 写于 $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')）", "页面：旧页面（这次写入的几轮 sha256 开头 $sha）；每轮的跑法见 walk-all.ps1", '')
foreach ($round in $plan.rounds.Keys) {
    foreach ($scenario in $plan.rounds[$round]) {
        $file = Join-Path $baseline "logs\$([IO.Path]::GetFileNameWithoutExtension($scenario)).txt"
        if (-not (Test-Path -LiteralPath $file)) { continue }
        $lines += ('{0,-10} {1,-22} {2}' -f $round, $scenario, (Get-Total $file))
        $lines += @(Get-Content -LiteralPath $file -Encoding utf8 | Where-Object { $_ -match '^(FAIL |STEP-FAIL )' } | ForEach-Object { '    ' + $_.Substring(0, [Math]::Min(300, $_.Length)) })
    }
}
$lines | Set-Content -LiteralPath (Join-Path $baseline 'summary.txt') -Encoding utf8
Exit-With 0 "== 已写进基线 $baseline（轮：$($Rounds -join '、')）"
