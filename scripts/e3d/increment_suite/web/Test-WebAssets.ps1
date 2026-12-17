#requires -Version 7
<#
.SYNOPSIS
    静态检查 web/ 下的文件，守三条线（词表在 _lib/DenyList.psd1，那个文件自己不查）：
      copy-project      不复制工程目录：只有一份起始数据包。整目录复制的命令和函数都算；复制单个文件不算。
      official-project  不出现正式工程的路径。
      live-port         不出现别的工作线正在用的服务端口。
    PowerShell 脚本（.ps1 .psm1）用语言自带的解析器取词，注释里的字不算；解析不过的脚本本身算一条违反（parse-error）。
    别的文本文件按行查，注释里出现也算（宁可多报）。带 NUL 字节的文件当二进制跳过，并报出跳过了哪几个。

    这是防手滑的网，不是证明：运行时拼出来的命令和路径它看不见。真正的保证在别处——
    入口脚本只认带标记的私有副本，后端启动前核对端口和工程路径。

    另查用例表（web-cases.json；-Path 只点了个别文件时不查，-CaseTable 可以指另一份）：表的格式；每条引用的套件用例在套件的主清单里、
    正好 apply / restore 两条腿、宏文件在；表里写的节点名字是 setup 宏会建的（apply 之后才有的名字要在 apply 宏里找得到）。
    只读清单和宏的字面，不要 E3D、不要后端。判断在 _lib/WebCases.ps1，编排脚本（Invoke-SuiteWeb.ps1）用的是同一套。

    -SelfTest：在内存里检查后端监听配置和用例表的反例（引用不存在的套件用例、少一个必填项、写一个 setup 不会建的名字……），
    逐个看是不是判红、红在该红的那一条上；没改过的表要一条问题都没有。

    退出码：0 干净；1 有违反（逐条列出 文件:行号 [规则] 原文；用例表的问题列成 [case-table/代号]），或 -SelfTest 有一项没过；2 参数不对。

.EXAMPLE
    pwsh -NoProfile -File scripts/e3d/increment_suite/web/Test-WebAssets.ps1
    pwsh -NoProfile -File scripts/e3d/increment_suite/web/Test-WebAssets.ps1 -Path some\file.ps1,some\dir
    pwsh -NoProfile -File scripts/e3d/increment_suite/web/Test-WebAssets.ps1 -SelfTest
#>
param(
    # 要查的文件或目录，多个用逗号分开；不给就查 web/ 整个目录
    [string]$Path = '',
    # 要查的用例表；不给就是 web/web-cases.json
    [string]$CaseTable = '',
    [switch]$SelfTest,
    [switch]$Quiet
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$caseTableFile = if ($CaseTable) { $CaseTable } else { Join-Path $PSScriptRoot 'web-cases.json' }
$suiteDir = Split-Path -Parent $PSScriptRoot

if ($SelfTest) {
    # 检查自己的反例：一张好表改坏一处，就该在那一处判红。检查要是写松了（改坏了也放过去），在这里先露出来。
    . (Join-Path $PSScriptRoot '_lib\WebCases.ps1')
    if (-not (Test-Path -LiteralPath $caseTableFile -PathType Leaf)) { Write-Host "没有用例表：$caseTableFile"; exit 2 }
    $read = Read-WebCaseTable -Path $caseTableFile
    $suite = Get-WebSuiteFacts -SuiteDir $suiteDir
    $json = $read.doc | ConvertTo-Json -Depth 30
    # 假的套件清单：多一条「宏文件不在」的用例（真清单里没有这种用例，只好造一条）
    $fakeCases = [Collections.Generic.Dictionary[string, object]]::new([StringComparer]::Ordinal)
    foreach ($key in $suite.cases.Keys) { $fakeCases[$key] = $suite.cases[$key] }
    $fakeCases['SELFTEST-NO-MACRO'] = [pscustomobject]@{
        id = 'SELFTEST-NO-MACRO'; copy = 'ams'; legs = @('selftest/none_apply.mac@8000', 'selftest/none_restore.mac@8000'); setup = @('common/setup_8000.mac@8000')
    }
    $fakeSuite = [pscustomobject]@{ dir = $suite.dir; cases = $fakeCases; problems = @() }
    $withAdded = { param($d) @($d.cases | Where-Object { $_.apply.tree -is [pscustomobject] -and $_.apply.tree.PSObject.Properties['added'] })[0] }
    # 写了加装（apply.then_load）的那条用例：加装的反例都改它（没改过的表里它是正例）
    $withThenLoad = { param($d) @($d.cases | Where-Object { $_.apply -is [pscustomobject] -and $_.apply.PSObject.Properties['then_load'] })[0] }
    $tests = @(
        @{ name = '没改过的表'; expect = ''; change = { param($d) } }
        @{ name = '表头的 schema 不对'; expect = 'schema-bad'; change = { param($d) $d.schema = 'increment-web-cases/0' } }
        @{ name = '引用一个不存在的套件用例'; expect = 'suite-case-missing'; change = { param($d) $d.cases[0].suite_case = 'NO-SUCH-SUITE-CASE' } }
        @{ name = '少必填项 apply.reload'; expect = 'required-missing'; change = { param($d) $d.cases[0].apply.PSObject.Properties.Remove('reload') } }
        @{ name = '少必填项 restore'; expect = 'required-missing'; change = { param($d) $d.cases[0].PSObject.Properties.Remove('restore') } }
        @{ name = '用例号重复'; expect = 'id-duplicate'; change = { param($d) $d.cases[1].id = [string]$d.cases[0].id } }
        @{ name = '装一个 setup 不会建的名字'; expect = 'name-not-in-setup'; change = { param($d) $d.cases[0] | Add-Member -NotePropertyName load -NotePropertyValue @('/AIOS-SUITE-EQ-A', '/AIOS-SUITE-NO-SUCH-NODE') -Force } }
        @{ name = '新增的名字在 apply 宏里找不到'; expect = 'name-not-in-apply'; change = { param($d) (& $withAdded $d).apply.tree.added = @('/AIOS-SUITE-NOT-CREATED') } }
        @{ name = '树的写法不认识'; expect = 'tree-bad'; change = { param($d) $d.cases[0].apply.tree = 'changed' } }
        @{ name = '平移只写了两个数'; expect = 'geometry-bad'; change = { param($d) $d.cases[0].apply.geometry = [pscustomobject]@{ kind = 'translate'; by_mm = @(500, 0) } } }
        @{ name = '要和 E3D 比的节点没装'; expect = 'not-loaded'; change = { param($d) $d.cases[0].apply.e3d_truth = '/AIOS-SUITE-EQ-B' } }
        @{ name = '要和 E3D 比的节点没写比法'; expect = 'truth-no-mode'; change = { param($d) $d.cases[0].apply.e3d_truth = '/AIOS-SUITE-PIPE-P' } }
        @{ name = '还原的比法不认识'; expect = 'restore-bad'; change = { param($d) $d.cases[0].restore = 'put-it-back' } }
        @{ name = '点之前等的秒数写成了字'; expect = 'hold-bad'; change = { param($d) $d.cases[0] | Add-Member -NotePropertyName hold_before_click_s -NotePropertyValue 'long' -Force } }
        @{ name = '点之前等的秒数太大'; expect = 'hold-bad'; change = { param($d) $d.cases[0] | Add-Member -NotePropertyName hold_before_click_s -NotePropertyValue 600 -Force } }
        @{ name = '点之前等的秒数写得对'; expect = ''; change = { param($d) $d.cases[0] | Add-Member -NotePropertyName hold_before_click_s -NotePropertyValue 30 -Force } }
        @{ name = '加装的节点开头就装着'; expect = 'then-load-bad'; change = { param($d) (& $withThenLoad $d).apply.then_load = @('/AIOS-SUITE-EQ-A') } }
        @{ name = '加装写成了空数组'; expect = 'then-load-bad'; change = { param($d) (& $withThenLoad $d).apply.then_load = @() } }
        @{ name = '加装重复写了同一个名字'; expect = 'then-load-bad'; change = { param($d) (& $withThenLoad $d).apply.then_load = @('/AIOS-SUITE-EQ-B', '/AIOS-SUITE-EQ-B') } }
        @{ name = '加装的用例不导出 E3D'; expect = 'then-load-bad'; change = { param($d) (& $withThenLoad $d).apply.e3d_truth = $null } }
        @{ name = '手动路径的用例写了加装'; expect = 'then-load-bad'; change = { param($d) (& $withThenLoad $d) | Add-Member -NotePropertyName mode -NotePropertyValue 'manual' -Force } }
        @{ name = '加装的节点没写比法'; expect = 'truth-no-mode'; change = { param($d) (& $withThenLoad $d).PSObject.Properties.Remove('truth_compare') } }
        @{ name = '加装一个 setup 不会建的名字'; expect = 'name-not-in-setup'; change = { param($d) (& $withThenLoad $d).apply.then_load = @('/AIOS-SUITE-NO-SUCH-NODE') } }
        @{ name = '套件用例的宏文件不在'; expect = 'macro-missing'; fake = $true; change = { param($d) $d.cases[0].suite_case = 'SELFTEST-NO-MACRO' } }
    )
    $failed = 0
    foreach ($t in $tests) {
        $doc = $json | ConvertFrom-Json
        & $t.change $doc
        $found = @(Test-WebCaseTable -Doc $doc -Suite $(if ($t.fake) { $fakeSuite } else { $suite }))
        $codes = @($found | ForEach-Object { $_.code } | Select-Object -Unique)
        $ok = if ($t.expect) { $codes -ccontains $t.expect } else { -not $found.Count }
        if (-not $ok) { $failed++ }
        $saw = if ($found.Count) { "判红 $($found.Count) 条（$($codes -join '、')）" } else { '一条问题都没有' }
        $want = if ($t.expect) { "该红在 $($t.expect)" } else { '该一条问题都没有' }
        Write-Host ("  [{0}] {1}：{2}；{3}" -f $(if ($ok) { '过' } else { '没过' }), $t.name, $saw, $want)
        if (-not $ok -and -not $Quiet) { foreach ($p in $found) { Write-Host "        [$($p.code)] $($p.where)：$($p.text)" } }
    }
    Write-Host "用例表检查的自测：$($tests.Count) 项，没过 $failed 项"
    # 只生成计划，不写运行配置，不启动服务。手动验收不能在页面点执行之前自动跟库。
    . (Join-Path $PSScriptRoot '_lib\WebStack.ps1')
    $settings = [pscustomobject]@{
        base_config = Join-Path $PSScriptRoot '..\..\..\..\DbOption.toml'
        run_dir = $PSScriptRoot
        schema_root = $PSScriptRoot
        api_port = 0
        db_port = 0
        watch = @(8000)
        extra_env = @{}
    }
    $default = New-WebStackPlan -Settings $settings -ProjectRoot $PSScriptRoot
    if ($default.server_env.Keys -match '^AIOS_WATCH_') { throw '普通模式须沿用产品监听策略' }
    $otherSources = 'AIOS_WATCH_NATIVE_EVENTS', 'AIOS_WATCH_HEADER_PROBE_SECS', 'AIOS_WATCH_RECONCILE_SECS'
    foreach ($key in $otherSources) { $settings.extra_env[$key] = '1' }
    foreach ($period in 5, 86400) {
        $plan = New-WebStackPlan -Settings $settings -ProjectRoot $PSScriptRoot -WatchPollSecs $period
        if ($plan.server_env.AIOS_WATCH_POLL_SECS -ne [string]$period) { throw "没有按指定间隔 $period 秒轮询" }
        foreach ($key in $otherSources) {
            if ($plan.server_env[$key] -ne '0') { throw "指定间隔 $period 秒时未关闭 $key" }
        }
    }
    Write-Host '默认监听、指定间隔和手动模式的配置检查通过'
    exit $(if ($failed) { 1 } else { 0 })
}

$denyFile = Join-Path $PSScriptRoot '_lib\DenyList.psd1'
$deny = Import-PowerShellDataFile -LiteralPath $denyFile
$denyFull = (Resolve-Path -LiteralPath $denyFile).Path
$targets = if ($Path) { @($Path -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ }) } else { @($PSScriptRoot) }

$files = [Collections.Generic.List[string]]::new()
foreach ($t in $targets) {
    if (-not (Test-Path -LiteralPath $t)) { Write-Host "没有这个路径：$t"; exit 2 }
    $item = Get-Item -LiteralPath $t -Force
    if ($item.PSIsContainer) { foreach ($f in Get-ChildItem -LiteralPath $item.FullName -Recurse -File -Force) { $files.Add($f.FullName) } }
    else { $files.Add($item.FullName) }
}

$portPattern = '(?<![0-9A-Za-z_])(?<!\d\.)(' + ((@($deny.LivePorts) | ForEach-Object { [string]$_ }) -join '|') + ')(?![0-9A-Za-z_])'
$roots = @($deny.OfficialProjectRoots | ForEach-Object { ([string]$_).TrimEnd('\').ToLowerInvariant() })
$copyNames = @($deny.CopyCommands.CommandNames)
$copyNamePattern = '(?i)\b(' + (($copyNames | ForEach-Object { [regex]::Escape($_) }) -join '|') + ')(\.exe)?\b'
$recurseCommands = @($deny.CopyCommands.RecurseCopyCommands)
$memberNames = @($deny.CopyCommands.MemberNames)
$linePatterns = @($deny.CopyCommands.LinePatterns | ForEach-Object { [regex]::new([string]$_, [Text.RegularExpressions.RegexOptions]::IgnoreCase) })

$violations = [Collections.Generic.List[object]]::new()
function Add-Violation([string]$File, [int]$Line, [string]$Rule, [string]$Text) {
    $t = $Text.Trim()
    if ($t.Length -gt 160) { $t = $t.Substring(0, 160) + '…' }
    # 这个目录不该有登录信息；万一查到的那一行带着，也不照抄出来
    if ($t -match '(?i)login|passw|-user|username') { $t = '（这一行带登录字样，不显示）' }
    $violations.Add([pscustomobject]@{ file = $File; line = $Line; rule = $Rule; text = $t })
}
function Test-HasOfficialRoot([string]$Text) {
    # 正反斜杠、写成两个反斜杠的转义，都归成一个反斜杠再比
    $n = (($Text -replace '/', '\') -replace '\\{2,}', '\').ToLowerInvariant()
    foreach ($r in $roots) { if ($n.Contains($r)) { return $true } }
    return $false
}
function Test-Text([string]$File, [int]$Line, [string]$Text, [bool]$CopyNamesToo = $false, [bool]$LinePatternsToo = $false) {
    if (Test-HasOfficialRoot $Text) { Add-Violation $File $Line 'official-project' $Text }
    if ($Text -match $portPattern) { Add-Violation $File $Line 'live-port' $Text }
    if ($CopyNamesToo -and $Text -match $copyNamePattern) { Add-Violation $File $Line 'copy-project' $Text }
    if ($LinePatternsToo) { foreach ($p in $linePatterns) { if ($p.IsMatch($Text)) { Add-Violation $File $Line 'copy-project' $Text; break } } }
}

$checked = 0
$skippedBinary = [Collections.Generic.List[string]]::new()
foreach ($file in ($files | Sort-Object -Unique)) {
    if ($file -ieq $denyFull) { continue }
    $ext = [IO.Path]::GetExtension($file).ToLowerInvariant()
    if ($ext -in '.ps1', '.psm1') {
        $tokens = $null; $errors = $null
        $ast = [System.Management.Automation.Language.Parser]::ParseFile($file, [ref]$tokens, [ref]$errors)
        $checked++
        foreach ($e in $errors) { Add-Violation $file $e.Extent.StartLineNumber 'parse-error' $e.Message }
        # 逐个词查路径和端口，注释不查；字符串里出现整目录复制的命令名也算（比如交给别的程序去跑）
        foreach ($tok in $tokens) {
            if ([string]$tok.Kind -in 'Comment', 'NewLine', 'EndOfInput', 'LineContinuation') { continue }
            $isString = $tok -is [System.Management.Automation.Language.StringToken]
            # 多行的字符串整个是一个词：拆开，按它自己的各行报行号
            $parts = $tok.Text -split "`r?`n"
            for ($i = 0; $i -lt $parts.Count; $i++) { Test-Text $file ($tok.Extent.StartLineNumber + $i) $parts[$i] $isString $false }
        }
        foreach ($cmd in $ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.CommandAst] }, $true)) {
            $name = $cmd.GetCommandName()
            if (-not $name) { continue }
            $leaf = [IO.Path]::GetFileNameWithoutExtension(($name -split '[\\/]')[-1])
            if ($copyNames -contains $leaf) { Add-Violation $file $cmd.Extent.StartLineNumber 'copy-project' $cmd.Extent.Text; continue }
            if ($recurseCommands -contains $name) {
                $recurse = @($cmd.CommandElements | Where-Object { $_ -is [System.Management.Automation.Language.CommandParameterAst] -and 'Recurse'.StartsWith($_.ParameterName, [StringComparison]::OrdinalIgnoreCase) })
                if ($recurse.Count) { Add-Violation $file $cmd.Extent.StartLineNumber 'copy-project' $cmd.Extent.Text }
            }
        }
        foreach ($call in $ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.InvokeMemberExpressionAst] }, $true)) {
            $member = $call.Member
            if ($member -is [System.Management.Automation.Language.StringConstantExpressionAst] -and $memberNames -contains $member.Value) {
                Add-Violation $file $call.Extent.StartLineNumber 'copy-project' $call.Extent.Text
            }
        }
        continue
    }
    $bytes = [IO.File]::ReadAllBytes($file)
    if ([Array]::IndexOf($bytes, [byte]0, 0, [Math]::Min($bytes.Length, 8192)) -ge 0) { $skippedBinary.Add($file); continue }
    $checked++
    $n = 0
    foreach ($line in ([Text.Encoding]::UTF8.GetString($bytes) -split "`r?`n")) { $n++; Test-Text $file $n $line $false $true }
}

# ── 用例表 ──
# -Path 只点了个别文件时不查（那是在问「这几个文件干不干净」）；查整个目录或者点明了 -CaseTable 才查。
$tableProblems = @()
$tableNote = ''
if ($CaseTable -or -not $Path) {
    try {
        . (Join-Path $PSScriptRoot '_lib\WebCases.ps1')
        $read = Read-WebCaseTable -Path $caseTableFile
        $tableProblems = @(Test-WebCaseTable -Doc $read.doc -Suite (Get-WebSuiteFacts -SuiteDir $suiteDir))
        $tableNote = "；用例表 $(@($read.doc.cases).Count) 条"
    }
    catch {
        # 读不出来（没有这个文件、不是合法的 JSON、套件清单读不了）也是一条问题，不让它变成一屏堆栈
        $tableProblems = @([pscustomobject]@{ code = 'unreadable'; where = '用例表'; text = $_.Exception.Message })
        $tableNote = '；用例表读不出来'
    }
}

$base = $PSScriptRoot.TrimEnd('\') + '\'
function Get-ShortPath([string]$Full) { if ($Full.StartsWith($base, [StringComparison]::OrdinalIgnoreCase)) { return $Full.Substring($base.Length) } return $Full }
$unique = @($violations | Sort-Object file, line, rule -Unique)
if (-not $Quiet) {
    foreach ($v in $unique) { Write-Host ('{0}:{1}  [{2}]  {3}' -f (Get-ShortPath $v.file), $v.line, $v.rule, $v.text) }
    foreach ($p in $tableProblems) { Write-Host ('{0}  [case-table/{1}]  {2}：{3}' -f (Split-Path -Leaf $caseTableFile), $p.code, $p.where, $p.text) }
    foreach ($s in $skippedBinary) { Write-Host "跳过（二进制）：$(Get-ShortPath $s)" }
}
$summary = "查了 $checked 个文件" + $(if ($skippedBinary.Count) { "，跳过二进制 $($skippedBinary.Count) 个" } else { '' }) + $tableNote
if ($unique.Count -or $tableProblems.Count) {
    $byRule = @($unique | Group-Object rule | Sort-Object Name | ForEach-Object { "$($_.Name) $($_.Count)" })
    if ($tableProblems.Count) { $byRule += "case-table $($tableProblems.Count)" }
    Write-Host "$summary；违反 $($unique.Count + $tableProblems.Count) 条（$($byRule -join '，')）"
    exit 1
}
Write-Host "$summary；干净"
exit 0
