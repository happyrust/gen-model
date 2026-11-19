#requires -Version 7
<#
.SYNOPSIS
    网页验收的一条腿：经套件入口 Invoke-SuiteMacro.ps1 跑一批（写宏、只读导出，按给的次序），再把这一批的结果整理成一份 JSON，
    给页面这一侧的 runner 读。E3D 只经入口开：本脚本自己不碰 E3D，也不改入口和驱动的代码；只在调入口的这一次带上驱动认的一项设置
    （退出宽限，见 -QuitGraceSecs）。

      -Steps          一批的各步，写法同入口的 -Macro（如 xform/move_apply.mac@8000,export:/AIOS-SUITE-8000）
      -Label          入口证据目录的标签（只用字母、数字、下划线、短横）
      -ResultFile     结果 JSON 写到哪。已经有就不跑（退出 2）：一条腿一份，不覆盖
      -FromEvidence   不跑入口，拿一个现成的入口证据目录整理结果（核对这份脚本自己、事后补一份结果用）
      -CheckOnly      只让入口做静态审（不开 E3D、不存盘），核对调用这一段通不通；结果里 ok 为假
      -QuitGraceSecs  入口的驱动见到宏跑完的标记之后，再等 E3D 自己退出多久（秒），缺省 20。驱动自己的缺省是 5 秒，压在 E3D 平常
                      退出用时（4–6 秒）的中间，到时没退完的 E3D 会被它结束掉（存盘已经落了，少的是 E3D 退出时自己记的那一笔）。
                      这个数经驱动认的环境变量 E3D_MCP_DONE_GRACE_SECS 带过去，只管这一次调用；外面已经设了这个环境变量就用外面的。
                      E3D 自己退出时驱动立刻返回，放长了平常不多花时间

    入口的输出在进程里先把像登录的行滤掉再留用，不原样落盘。

    结果里有什么：
      ok / verdict / exit   入口整批过没过
      evidence              入口的证据目录（报告按路径引用，不复制）
      quit_grace_secs       这一批带给驱动的退出宽限（秒）；quit_grace_from 说它是谁定的：leg = 本脚本的 -QuitGraceSecs，
                            environment = 外面的环境变量。没跑入口（-FromEvidence）时两项都是空的
      saved_at_ms           存盘完成的时刻（毫秒）：写步的宏日志最后一次修改的时间。宏在 SAVEWORK 之后紧接着写结束标记、关日志，
                            所以它不早于存盘完成，也晚不出多少。一批里有几个写步时取最后一个
      steps[]               每步：写法、种类、过没过、用时、前后各库的会话号、宏日志里回读的「名字 → 参考号」、
                            结束标记写下的时刻、QUIT 走没走完；导出步另有快照文件和成员数
      libraries[]           登记的各库在这一批前后的会话号，是不是写步点名的库
      truth                 这一批最后一个导出步：导的元素、快照文件、导出时各库的会话号（场景对 E3D 的真值就是它）

    退出码：0 入口整批通过，结果写好了（-CheckOnly：静态审过了）；1 入口有步没过（结果照写，ok 为假）；
            2 参数不对、结果文件已经在、入口的静态审不过；6 / 7 / 8 照入口的（没等到能开会话、本机配置或私有副本不对、
            同一批已经在排队或在跑）；9 入口说过了，但它的证据读不全（结果照写，ok 为假）。

.EXAMPLE
    pwsh -NoProfile -File scripts/e3d/increment_suite/web/Invoke-WebLeg.ps1 -Copy ams -Label K16-apply `
        -Steps xform/move_apply.mac@8000,export:/AIOS-SUITE-8000 -ResultFile <证据目录>\K16-apply.leg.json -LocalConfig <本机配置>
#>
param(
    [string[]]$Steps = @(),
    [string]$Label = '',
    [string]$ResultFile = '',
    [string]$Copy = 'ams',
    [string]$Who = 'WEB',
    [string]$FromEvidence = '',
    [switch]$CheckOnly,
    [int]$WaitMinutes = 30,
    [int]$TimeoutSecs = 900,
    [int]$QuitGraceSecs = 20,
    [string]$LocalConfig = '',
    [string]$Repo = ''
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
if (-not $Repo) { $Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path }
if (-not $LocalConfig -and $env:INCR_SUITE_WEB_LOCAL_CONFIG) { $LocalConfig = $env:INCR_SUITE_WEB_LOCAL_CONFIG }
$entry = (Resolve-Path (Join-Path $PSScriptRoot '..\Invoke-SuiteMacro.ps1')).Path
$loginWords = '(?i)login|passw|-user|username'

function Get-UnixMs([datetime]$utc) { return [DateTimeOffset]::new([DateTime]::SpecifyKind($utc, [DateTimeKind]::Utc)).ToUnixTimeMilliseconds() }
function Get-FileMs([string]$path) {
    if (-not $path -or -not (Test-Path -LiteralPath $path)) { return $null }
    return Get-UnixMs (Get-Item -LiteralPath $path).LastWriteTimeUtc
}
function ConvertTo-Sesno($map) {
    $out = [ordered]@{}
    if ($map) { foreach ($p in ($map.PSObject.Properties | Sort-Object { [int]$_.Name })) { $out[[string]$p.Name] = [int]$p.Value } }
    return $out
}

$stepList = @($Steps | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
if (-not $ResultFile) { Write-Host '要给 -ResultFile（结果 JSON 写到哪）。'; exit 2 }
if (Test-Path -LiteralPath $ResultFile) { Write-Host "结果文件已经在了，不覆盖，也不再跑一遍：$ResultFile"; exit 2 }
$resultDir = Split-Path -Parent $ResultFile
if (-not $resultDir -or -not (Test-Path -LiteralPath $resultDir)) { Write-Host "结果文件所在的目录不存在：$resultDir"; exit 2 }
if ($FromEvidence) {
    if ($CheckOnly) { Write-Host '-FromEvidence 和 -CheckOnly 不能一起用。'; exit 2 }
    if (-not (Test-Path -LiteralPath (Join-Path $FromEvidence 'result.json'))) { Write-Host "这个目录里没有入口的 result.json：$FromEvidence"; exit 2 }
}
else {
    if (-not $stepList.Count) { Write-Host '要给 -Steps（一批的各步）。'; exit 2 }
    if ($Label -notmatch '^[A-Za-z0-9_-]+$') { Write-Host '-Label 只用字母、数字、下划线、短横。'; exit 2 }
    if ($Who -notmatch '^[A-Za-z0-9_-]+$') { Write-Host '-Who 只用字母、数字、下划线、短横。'; exit 2 }
    if ($QuitGraceSecs -lt 1 -or $QuitGraceSecs -gt 300) { Write-Host '-QuitGraceSecs 要在 1 到 300 秒之间。'; exit 2 }
}

# ── 跑入口（或者拿现成的证据） ────────────────────────────────────────────────────────────
$started = [DateTime]::UtcNow
$kept = @()
$code = 0
$evidence = ''
$graceSecs = $null
$graceFrom = $null
if ($FromEvidence) {
    $evidence = (Resolve-Path -LiteralPath $FromEvidence).Path
}
else {
    $more = @('-Copy', $Copy, '-Who', $Who, '-Label', $Label, '-Macro', ($stepList -join ','), '-WaitMinutes', "$WaitMinutes", '-TimeoutSecs', "$TimeoutSecs")
    if ($LocalConfig) { $more += @('-LocalConfig', $LocalConfig) }
    if ($CheckOnly) { $more += '-CheckOnly' }
    # 驱动等 E3D 自己退出的宽限：只在这一次调用里带上（入口和它起的驱动是子进程，环境变量跟着过去），不改入口和驱动。
    # 外面已经设了就用外面的；跑完把环境变量放回原样。
    $graceOutside = $env:E3D_MCP_DONE_GRACE_SECS
    if ("$graceOutside" -match '^[0-9]+$') { $graceSecs = [int]$graceOutside; $graceFrom = 'environment' }
    else { $graceSecs = $QuitGraceSecs; $graceFrom = 'leg'; $env:E3D_MCP_DONE_GRACE_SECS = "$QuitGraceSecs" }
    Write-Host "  带给驱动的退出宽限：$graceSecs 秒（$(if ($graceFrom -ceq 'leg') { '本脚本定的' } else { '外面的环境变量定的' })）"
    try {
        $raw = @(& pwsh -NoProfile -File $entry @more 2>&1 | ForEach-Object { "$_" })
        $code = $LASTEXITCODE
    }
    finally { $env:E3D_MCP_DONE_GRACE_SECS = $graceOutside }
    # 证据目录从入口的输出里认（只认 ASCII 的那一段路径，输出的汉字编码不对也不碍事）；然后才滤行留用
    $pattern = '([A-Za-z]:\\[^\s"]*\\' + [regex]::Escape($Who) + '\\\d{8}-\d{6}-' + [regex]::Escape($Label) + ')(?![A-Za-z0-9_-])'
    foreach ($line in $raw) {
        $m = [regex]::Match($line, $pattern)
        if ($m.Success) { $evidence = $m.Groups[1].Value }
    }
    $kept = @($raw | Where-Object { $_ -notmatch $loginWords })
    $raw = $null
    foreach ($line in $kept) { Write-Host "  | $line" }
}
$finished = [DateTime]::UtcNow

# ── 整理结果 ────────────────────────────────────────────────────────────────────────────
$problems = [Collections.Generic.List[string]]::new()
$result = $null
$resultPath = if ($evidence) { Join-Path $evidence 'result.json' } else { '' }
if ($resultPath -and (Test-Path -LiteralPath $resultPath)) {
    try { $result = Get-Content -LiteralPath $resultPath -Raw -Encoding UTF8 | ConvertFrom-Json }
    catch { $problems.Add("入口的 result.json 读不出来：$($_.Exception.Message)") }
}
elseif (-not $CheckOnly -and $code -in 0, 1) {
    $problems.Add($(if ($evidence) { "入口的证据目录里没有 result.json：$evidence" } else { '没从入口的输出里认出证据目录' }))
}

$stepsOut = @()
$libraries = @()
$truth = $null
$savedAt = $null
if ($result) {
    $run = @($result.steps)
    foreach ($s in $run) {
        $kind = [string]$s.kind
        $driverDir = $null
        if ($s.driver -and (Test-Path -LiteralPath ([string]$s.driver))) {
            $driverDir = Get-ChildItem -LiteralPath (Join-Path ([string]$s.driver) 'output\l3-suite') -Directory -Filter 'driver-*' -ErrorAction SilentlyContinue | Sort-Object Name | Select-Object -Last 1
        }
        $doneAt = if ($driverDir) { Get-FileMs (Join-Path $driverDir.FullName 'driver-done.log') } else { $null }
        $quitFinished = if ($driverDir) { Test-Path -LiteralPath (Join-Path $driverDir.FullName 'driver-after-quit.log') } else { $null }
        $stepSaved = $null
        if ($kind -eq 'write') {
            $stepSaved = Get-FileMs ([string]$s.log)
            if ($null -eq $stepSaved) { $problems.Add("第 $($s.index) 步是写步，但它的宏日志不在，定不了存盘完成的时刻：$($s.log)") }
            elseif ([string]$s.verdict -eq 'pass') { $savedAt = $stepSaved }
        }
        $snapshot = $null
        if ($s.snapshot) {
            $snapshot = [ordered]@{
                file = [string]$s.snapshot.file; root_refno = [string]$s.snapshot.root_refno; dbnum = [int]$s.snapshot.dbnum
                members = $s.snapshot.members; geometries = $s.snapshot.geometries; resolved = $s.snapshot.resolved; unresolved = $s.snapshot.unresolved
                att_rows = $s.snapshot.att_rows
            }
            if (-not (Test-Path -LiteralPath $snapshot.file)) { $problems.Add("第 $($s.index) 步的快照文件不在：$($snapshot.file)") }
        }
        elseif ($kind -eq 'export' -and [string]$s.verdict -eq 'pass') { $problems.Add("第 $($s.index) 步是导出步，入口判过了，但没有快照") }
        $stepOut = [ordered]@{
            index = [int]$s.index; spec = [string]$s.spec; kind = $kind; dbs = @(@($s.dbs) | Where-Object { $_ } | ForEach-Object { [int]$_ })
            verdict = [string]$s.verdict; reasons = @($s.reasons); warnings = @($s.warnings)
            seconds = $s.seconds; error_lines = $s.error_lines; done_marker = $s.done_marker; timed_out = $s.timed_out
            sesno_before = (ConvertTo-Sesno $s.sesno_before); sesno_after = (ConvertTo-Sesno $s.sesno_after); refs = $s.refs
            saved_at_ms = $stepSaved; done_at_ms = $doneAt; quit_finished = $quitFinished
            element = $s.element; snapshot = $snapshot; log = [string]$s.log
        }
        $stepsOut += $stepOut
        if ($snapshot -and [string]$s.verdict -eq 'pass') {
            $truth = [ordered]@{
                step = [int]$s.index; element = [string]$s.element; dbnum = $snapshot.dbnum; root_refno = $snapshot.root_refno; snapshot = $snapshot.file
                members = $snapshot.members; geometries = $snapshot.geometries; unresolved = $snapshot.unresolved
                sesno_at_export = $stepOut.sesno_before; sesno_after_export = $stepOut.sesno_after
            }
        }
    }
    if ($stepsOut.Count) {
        $first = $stepsOut[0]
        $last = $stepsOut[-1]
        $written = @($stepsOut | Where-Object { $_.kind -eq 'write' } | ForEach-Object { $_.dbs } | Sort-Object -Unique)
        foreach ($name in $first.sesno_before.Keys) {
            $libraries += [ordered]@{
                dbnum = [int]$name; before = $first.sesno_before[$name]; after = $(if ($last.sesno_after.Contains($name)) { $last.sesno_after[$name] } else { $null })
                written = ($written -contains [int]$name)
            }
        }
    }
    if ([int]$result.steps_run -ne [int]$result.steps_planned) { $problems.Add("计划 $($result.steps_planned) 步，只跑了 $($result.steps_run) 步") }
    if ($result.lock_released -ne $true) { $problems.Add('入口没有把会话锁放掉') }
    $stillThere = @($result.leftover_e3d | Where-Object { $_ })
    if ($stillThere.Count) { $problems.Add("还有 E3D 进程没退：$($stillThere -join '、')") }
}

$verdict = if ($result) { [string]$result.verdict } else { $null }
$leftover = @()
$resized = @()
if ($result) {
    $leftover = @($result.leftover_e3d | Where-Object { $_ })
    $resized = @($result.copy_files_resized | Where-Object { $_ })
}
$entryPass = ($code -eq 0 -and $verdict -eq 'pass')
$ok = ($entryPass -and -not $CheckOnly -and $problems.Count -eq 0)
$doc = [ordered]@{
    schema = 'increment-web-leg/1'
    ok = $ok
    check_only = [bool]$CheckOnly
    from_evidence = [bool]$FromEvidence
    label = $(if ($result) { [string]$result.label } else { $Label })
    copy = $(if ($result) { [string]$result.copy } else { $Copy })
    steps_asked = $stepList
    exit = $code
    verdict = $verdict
    problems = @($problems)
    evidence = $evidence
    quit_grace_secs = $graceSecs
    quit_grace_from = $graceFrom
    entry = [ordered]@{ script = $entry; sha256 = (Get-FileHash -LiteralPath $entry -Algorithm SHA256).Hash.ToLowerInvariant() }
    started_at_ms = (Get-UnixMs $started)
    finished_at_ms = (Get-UnixMs $finished)
    saved_at_ms = $savedAt
    saved_at_from = '写步的宏日志最后一次修改的时间（宏在 SAVEWORK 之后紧接着写结束标记、关日志）'
    entry_seconds = $(if ($result) { $result.seconds } else { $null })
    waited_minutes = $(if ($result) { $result.waited_minutes } else { $null })
    steps = @($stepsOut)
    libraries = @($libraries)
    truth = $truth
    lock_released = $(if ($result) { $result.lock_released } else { $null })
    leftover_e3d = $leftover
    copy_files_resized = $resized
    origin_listing_changes = $(if ($result) { $result.origin_listing_changes } else { $null })
    output = @($kept)
}
[IO.File]::WriteAllText($ResultFile, (($doc | ConvertTo-Json -Depth 10) + "`n"), [Text.UTF8Encoding]::new($false))

$sesText = (@($libraries) | ForEach-Object { "库 $($_.dbnum) $($_.before) → $($_.after)" }) -join '；'
Write-Host "腿 $($doc.label)：入口退出 $code，结论 $(if ($verdict) { $verdict } else { '（没有）' })$(if ($sesText) { "；$sesText" })$(if ($truth) { "；导出快照 $($truth.snapshot)" })"
foreach ($problem in $problems) { Write-Host "  问题：$problem" }
Write-Host "结果写在 $ResultFile"
if ($CheckOnly) { exit $code }
if ($code -ne 0) { exit $code }
if (-not $entryPass) { exit 1 }
if ($problems.Count) { exit 9 }
exit 0
