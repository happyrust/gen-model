#requires -Version 7
<#
.SYNOPSIS
    网页验收的一条命令：按用例表（web-cases.json）从起点跑到报告。

      资产检查（Test-WebAssets.ps1：禁用项 + 用例表；没过就什么都不动）
      → 逐条用例：
           该回起点的时候回到起点并把后端起起来（Reset-StartPackage.ps1 -Start）
           页面服务没起就起（_lib\PageService.ps1）
           在隔离后端的模型树上把表里的名字对到参考号，写出这条用例的运行配置
           调页面那一侧的 runner（<页面代码的工作树>\e2e\increment-pml\run.mjs）：它装模型、调腿命令
           （Invoke-WebLeg.ps1 → 套件入口 → E3D）、等行上的信号、点取最新、逐项判
      → 核对副本现状（Reset-StartPackage.ps1 -CheckOnly，只看不动）
      → 汇总成 report.json / report.md：用例 × 腿 × 看点 = 过 / 不过 / 已知缺口 / 不适用 / 没跑（没跑的写原因）
        报告里另有三样只记不判的：每条腿点取最新前后相机动没动；每条腿经入口开的各次 E3D 会话是怎么收尾的
        （E3D 自己退出，还是宏走完后驱动的宽限先到、把会话收掉了——读入口证据目录里的 result.json，不改入口）；
        每条腿里隔离后端回的失败响应（哪个接口、后端自己说的错误码和原因、等了多久——读页面那一侧这条腿的请求记录）

    什么时候回起点：这一趟的开头；上一条用例红了或者没跑完；上一条用例的还原是「删掉重建」（起点的 E3D 导出是按参考号记的，
    重建之后参考号换了，下一条再拿起点的导出当「改动之前」就对不上）；这一条走的路径（自动 / 手动）和后端现在的起法对不上
    （见下面「手动路径的用例」）；带 -ResetEach 时每条之前都回。
    别的时候不回：一条用例 apply 再 restore 之后，副本的内容回到了原样（只是多了几个会话），接着跑下一条，省一次重置。

    每条用例单独一份运行配置、单独调一次 runner（证据在 <运行目录>\part-<序号>-<用例号>\）：runner 一趟里有一条没跑完就整趟停下，
    一条一调才做得到「这一条没跑完 → 回起点 → 接着跑下一条」；参考号也要在每条之前现取（前一条可能删掉重建过）。

    这个脚本自己不开 E3D、不改副本：E3D 只经腿命令走套件入口；副本只由重置脚本动；它自己只向隔离后端读模型树。
    跑 runner 时 TEMP / TMP 指到运行目录下的 _tmp（浏览器的临时目录不往系统盘写）。

      -PlanOnly   只做到「写出运行配置」：不回起点、不起页面服务、不跑用例。要隔离后端开着（读模型树）。用来看按表会生成什么；
                  写出来的每一份都拿 runner 自己开头的那一套核对过一遍（run.mjs --check-config：不开浏览器、不问后端、不建目录），
                  runner 不认的记成「没跑」并写明它怎么说的。
      -ResetEach  每条用例之前都回起点。
      -Headed     浏览器开着窗口跑（缺省不开窗口）。

    手动路径的用例（表里 mode 是 manual）：这条之前回起点时后端按「不自动跟库」起（Reset-StartPackage.ps1 -Start -NoFollow）。
    页面那一侧每条腿先等行上出「更新」，在一个受影响的节点的行上点一次「更新」（让后端把这个库更新到最新——整条轨道里页面
    唯一发给隔离后端的写请求），等后端追上、行上出「重载」，再点「取最新」；这一段过没过记在 W2 里。
    后端的起法是整台的：跑完手动路径的用例，下一条自动路径的用例之前要再回一次起点把后端换回自动跟库；手动路径的用例排在
    最后时，这一趟的末尾也换回去（收尾时后端总是自动跟库的；三水位齐平由复位脚本自己核对，没换成按「回不到起点」算）。

    退出码：0 选中的用例都跑完了，没有「不过」（已知缺口不算不过）
            1 有「不过」
            2 有用例没跑或没跑完（跑完的用例里没有「不过」；没跑完的用例里判过的腿要是已经有「不过」，结论那一句会点出是哪条腿）；
              参数不对；另一趟编排正在跑
            3 资产检查没过（什么都没动）
            4 回不到起点，或者跑完之后副本还原不了
            5 页面服务起不来（或者端口上听着的不是能接着用的那个）
            7 配置不对
            9 这个脚本自己出了没料到的错（不是哪一步报的「不成」，是脚本自己抛出来的）：出错的那条用例记成没跑完，回起点接着跑下一条，
              连着两条都这样才不往下跑；收尾（后端换回自动跟库、核对副本现状）和报告照样做，哪一步、错误的原话、脚本的哪一行都写在报告里
            同时占了几样时取最前面的一样：4 → 9 → 5 → 1 → 2。

.EXAMPLE
    pwsh -NoProfile -File scripts/e3d/increment_suite/web/Invoke-SuiteWeb.ps1 -Copy ams -Case K16 -LocalConfig <本机配置>
.EXAMPLE
    pwsh -NoProfile -File scripts/e3d/increment_suite/web/Invoke-SuiteWeb.ps1 -Copy ams -Case K16,K17 -PlanOnly -LocalConfig <本机配置>
#>
param(
    [string]$Copy = 'ams',
    # 要跑的用例号，多个用逗号分开；不给就是表里的全部，按表里的次序
    [string[]]$Case = @(),
    [string]$LocalConfig = '',
    [string]$Repo = '',
    # 这一趟的运行目录；不给就是 <runs_dir>\web\run-<时间>（-PlanOnly 时是 plan-<时间>）
    [string]$OutDir = '',
    # 用例表；不给就是 web/web-cases.json
    [string]$CaseTable = '',
    [switch]$ResetEach,
    [switch]$PlanOnly,
    [switch]$Headed,
    # 回起点时要是有 E3D 进程或会话锁（别人正开着 E3D），最多等这么多分钟
    [int]$WaitMinutes = 30
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
if (-not $Repo) { $Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path }
. (Join-Path $PSScriptRoot '_lib\StartPackage.ps1')
. (Join-Path $PSScriptRoot '_lib\WebStack.ps1')
. (Join-Path $PSScriptRoot '_lib\BackendStart.ps1')
. (Join-Path $PSScriptRoot '_lib\WebCases.ps1')
. (Join-Path $PSScriptRoot '_lib\PageService.ps1')
if (-not $LocalConfig -and $env:INCR_SUITE_WEB_LOCAL_CONFIG) { $LocalConfig = $env:INCR_SUITE_WEB_LOCAL_CONFIG }
$clock = [Diagnostics.Stopwatch]::StartNew()
$startedAt = Get-Date
$utf8 = [Text.UTF8Encoding]::new($false)
# 子进程的输出里带这些字样的行不打印、不进日志（E3D 的登录命令行就是这样的行）
$mask = '(?i)login|passw|-user|username|secret|token'
$checkpoints = @('W1', 'W2', 'W3', 'W4', 'W5', 'W6', 'W7', 'X')
$suiteDir = Split-Path -Parent $PSScriptRoot
$tableFile = if ($CaseTable) { $CaseTable } else { Join-Path $PSScriptRoot 'web-cases.json' }
$resetScript = Join-Path $PSScriptRoot 'Reset-StartPackage.ps1'
$legScript = Join-Path $PSScriptRoot 'Invoke-WebLeg.ps1'
$assetScript = Join-Path $PSScriptRoot 'Test-WebAssets.ps1'
$pwsh = (Get-Process -Id $PID).Path

function Say([string]$Text) { Write-Host ('[{0:HH:mm:ss}] {1}' -f (Get-Date), $Text) }

function Invoke-Child {
    # 跑一个子进程，输出（标准输出和标准错误）逐行过滤后记进日志、按需打印。回 { code； lines }。
    param([Parameter(Mandatory)][string]$File, [string[]]$Arguments = @(), [string]$WorkDir = '', [string]$Log = '', [string]$Prefix = '    ', [switch]$Show)
    # 子进程往标准错误写字不算这个脚本出错：成没成只看它的退出码
    $ErrorActionPreference = 'Continue'
    $lines = [Collections.Generic.List[string]]::new()
    if ($WorkDir) { Push-Location -LiteralPath $WorkDir }
    try {
        & $File @Arguments 2>&1 | ForEach-Object {
            $line = [string]$_
            if ($line -match $mask) { return }
            $lines.Add($line)
            if ($Log) { [IO.File]::AppendAllText($Log, $line + "`n", $utf8) }
            if ($Show) { Write-Host "$Prefix$line" }
        }
        $code = $LASTEXITCODE
    }
    finally { if ($WorkDir) { Pop-Location } }
    return [pscustomobject]@{ code = $code; lines = $lines.ToArray() }
}

function Get-Text($Value) {
    # runner 报告里的「出了什么事」有时是一句话，有时是带 message 的对象：都变成一句话
    if ($null -eq $Value) { return '' }
    if ($Value -is [string]) { return $Value }
    if ($Value.PSObject.Properties['message']) { return [string]$Value.message }
    return ($Value | ConvertTo-Json -Depth 4 -Compress)
}

function New-LegRow([string]$LegId, [string[]]$Required, [string]$Reason) {
    # 一条没跑的腿：每个看点都是「没跑」
    $cells = [ordered]@{}
    foreach ($w in $checkpoints) { $cells[$w] = '没跑' }
    return [ordered]@{
        id = $LegId; title = ''; completed = $false; required = @($Required); cells = $cells; verdict = $null; reason = $Reason
        gaps = @(); problems = @(); evidence = $null; command_exit = $null; camera = $null; seconds = $null; e3d_sessions = @(); backend_failures = @()
        manual = $null; quit_grace_secs = $null
    }
}

function Get-LegSessions([string]$Evidence) {
    # 这条腿经入口开的各次 E3D 会话是怎么收尾的：读入口证据目录里的 result.json（只读）。读不出来就给空的，不挡报告。
    # 入口从驱动日志里认 E3D 自己的退出码。宏走完了（结束标记在）却没认到退出码 = E3D 还没自己退出、驱动的宽限先到，把会话收掉了：
    # 存盘那时已经落了，入口照旧判过；但 E3D 退出时自己记的那一笔不一定来得及写（11-18 被收掉的写宏见过三次：两次库的会话号比平常少加 1，
    # 下一次会话登录时去改了同一个 MDB 里别的库的文件头；一次照常加了 2）。只记不判，为的是结果有出入时对得上是哪一次。
    $out = [Collections.Generic.List[object]]::new()
    if (-not $Evidence) { return $out.ToArray() }
    $file = Join-Path $Evidence 'result.json'
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { return $out.ToArray() }
    try { $entry = Get-Content -LiteralPath $file -Raw -Encoding UTF8 | ConvertFrom-Json } catch { return $out.ToArray() }
    foreach ($s in @($entry.steps | Where-Object { $_ })) {
        $moved = [Collections.Generic.List[string]]::new()
        if ($s.sesno_before -and $s.sesno_after) {
            foreach ($p in @($s.sesno_before.PSObject.Properties | Sort-Object { [int]$_.Name })) {
                $after = $s.sesno_after.PSObject.Properties[$p.Name]
                if ($after -and $null -ne $p.Value -and $null -ne $after.Value -and [long]$after.Value -ne [long]$p.Value) { $moved.Add("$($p.Name)：$($p.Value) → $($after.Value)") }
            }
        }
        $exitKnown = $s.PSObject.Properties['e3d_exit']
        $ended = if (-not $exitKnown) { 'unknown' } elseif ($null -ne $s.e3d_exit) { 'self' } elseif ($s.done_marker -eq $true) { 'ended-by-driver' } else { 'unknown' }
        $out.Add([ordered]@{
                index = [int]$s.index; kind = [string]$s.kind; spec = [string]$s.spec; verdict = [string]$s.verdict; seconds = $s.seconds
                ended = $ended; e3d_exit = $(if ($exitKnown) { $s.e3d_exit } else { $null }); sesno_moved = $moved.ToArray()
            })
    }
    return $out.ToArray()
}

function Get-LegQuitGrace([string]$CaseDir, [string]$LegId) {
    # 这条腿带给入口驱动的退出宽限（秒）：读腿命令写的结果（<腿>.leg.json，只读）。读不出来就给空的，不挡报告。只记不判。
    if (-not $CaseDir -or -not $LegId) { return $null }
    $file = Join-Path $CaseDir "$LegId.leg.json"
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { return $null }
    try { $leg = Get-Content -LiteralPath $file -Raw -Encoding UTF8 | ConvertFrom-Json } catch { return $null }
    if ($leg -and $leg.PSObject.Properties['quit_grace_secs'] -and $null -ne $leg.quit_grace_secs) { return [int]$leg.quit_grace_secs }
    return $null
}

function Get-LegBackendFailures([string]$CaseDir, [string]$RequestsFile, [string]$BackendOrigin, [string]$CopyRoot = '') {
    # 这条腿里隔离后端回的失败响应（状态码 400 及以上）：读页面那一侧这条腿的请求记录（<腿>.requests.json，只读），
    # 按「状态码 + 方法 + 接口 + 后端的错误码」归拢。读不出来就给空的，不挡报告。只记不判：
    # W6 红的时候判定只说「页面有 N 条报错」，是哪个接口、后端自己怎么说的、这个请求等了多久，归类的时候要用。
    # 错误码和原因取自响应正文（页面那一侧的闸门只给隔离后端回的失败响应留正文，最多 600 个字）；老记录没有正文，就只有状态码和接口。
    $out = [Collections.Generic.List[object]]::new()
    if (-not $CaseDir -or -not $RequestsFile -or -not $BackendOrigin) { return $out.ToArray() }
    $file = if ([IO.Path]::IsPathRooted($RequestsFile)) { $RequestsFile } else { Join-Path $CaseDir $RequestsFile }
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { return $out.ToArray() }
    try { $doc = Get-Content -LiteralPath $file -Raw -Encoding UTF8 | ConvertFrom-Json } catch { return $out.ToArray() }
    if (-not $doc -or $doc -is [string] -or -not $doc.PSObject.Properties['httpFailures']) { return $out.ToArray() }
    $prefix = $BackendOrigin.TrimEnd('/') + '/'
    $groups = [ordered]@{}
    foreach ($f in @($doc.httpFailures | Where-Object { $_ -and $_ -isnot [string] })) {
        $url = [string]$f.url
        if (-not $url.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) { continue }
        $rest = $url.Substring($prefix.Length - 1)
        $q = $rest.IndexOf('?')
        $path = if ($q -ge 0) { $rest.Substring(0, $q) } else { $rest }
        $query = ''
        if ($q -ge 0) { $query = $rest.Substring($q + 1); try { $query = [Uri]::UnescapeDataString($query) } catch { } }
        $code = ''; $message = ''
        $body = if ($f.PSObject.Properties['body']) { [string]$f.body } else { '' }
        if ($body) {
            $parsed = $null
            try { $parsed = $body | ConvertFrom-Json -ErrorAction Stop } catch { $parsed = $null }
            if ($parsed -and $parsed -isnot [string] -and $parsed.PSObject.Properties['code']) {
                $code = [string]$parsed.code
                if ($parsed.PSObject.Properties['message']) { $message = [string]$parsed.message }
            }
            else {
                # 正文不是 JSON，或者被 600 个字截断了：错误码用正则认，原因就拿正文本身
                $m = [regex]::Match($body, '"code"\s*:\s*"([^"]+)"')
                if ($m.Success) { $code = $m.Groups[1].Value }
                $message = $body
            }
        }
        if ($message -and $CopyRoot) {
            # 原因里常带副本里某个库文件的整条路径，换成短的（没解开的正文里反斜杠是双写的，也认）
            $message = $message.Replace($CopyRoot, '<副本>', [StringComparison]::OrdinalIgnoreCase).Replace($CopyRoot.Replace('\', '\\'), '<副本>', [StringComparison]::OrdinalIgnoreCase)
        }
        if ($message.Length -gt 240) { $message = $message.Substring(0, 240) + '…' }
        $status = if ($null -ne $f.status) { [int]$f.status } else { 0 }
        $key = "$status $([string]$f.method) $path $code"
        if (-not $groups.Contains($key)) {
            $at = $null
            if ($null -ne $f.t) { try { $at = [DateTimeOffset]::FromUnixTimeMilliseconds([long]$f.t).ToLocalTime().ToString('HH:mm:ss.fff') } catch { $at = $null } }
            $groups[$key] = [ordered]@{ status = $status; method = [string]$f.method; path = $path; code = $code; count = 0; waited_ms_max = $null; message = $message; first_query = $query; first_at = $at }
        }
        $g = $groups[$key]
        $g.count++
        if ($f.PSObject.Properties['waitedMs'] -and $null -ne $f.waitedMs) {
            $waited = [double]$f.waitedMs
            if ($null -eq $g.waited_ms_max -or $waited -gt [double]$g.waited_ms_max) { $g.waited_ms_max = $waited }
        }
    }
    foreach ($g in $groups.Values) { $out.Add($g) }
    return $out.ToArray()
}

function Format-BackendFailure($Group) {
    # 报告里的一句：「404 GET /api/v1/node/versions ×2（后端说 SESSION_NOT_FOUND：…；最久的一条等了 9.5 秒；头一条的参数 …）」
    $many = [int]$Group.count -gt 1
    $more = [Collections.Generic.List[string]]::new()
    $more.Add($(if ($Group.code -and $Group.message) { "后端说 $($Group.code)：$($Group.message)" } elseif ($Group.code) { "后端说 $($Group.code)" } elseif ($Group.message) { "后端说：$($Group.message)" } else { '响应正文没记到' }))
    if ($null -ne $Group.waited_ms_max) {
        $ms = [double]$Group.waited_ms_max
        $more.Add("$(if ($many) { '最久的一条' } else { '这个请求' })等了 $(if ($ms -ge 1000) { '{0:0.0} 秒' -f ($ms / 1000) } else { '{0:0} 毫秒' -f $ms })")
    }
    if ($Group.first_query) { $more.Add("$(if ($many) { '头一条的参数' } else { '参数' }) $($Group.first_query)") }
    return "$($Group.status) $($Group.method) $($Group.path) ×$($Group.count)（$($more -join '；')）"
}

function Format-ManualLeg($Manual) {
    # 报告里的一句：手动路径这条腿的经过（数取自页面那一侧这条腿的记录）。过没过由 W2 判，这里只列经过。
    $levels = { param($l) if ($l -and $null -ne $l.file) { "文件 $($l.file) / 数据 $($l.applied) / 模型 $($l.model)" } else { '没采到' } }
    $secs = { param($ms) if ($null -eq $ms) { '（没有）' } else { '{0:0.0} 秒' -f ([double]$ms / 1000) } }
    $d = $Manual.durations
    $bits = [Collections.Generic.List[string]]::new()
    $bits.Add("库 $($Manual.dbnum) 在后端的水位：存盘之前 $(& $levels $Manual.libraryBefore)，点「更新」之前 $(& $levels $Manual.libraryAtClick)")
    if (-not $Manual.offered) { $bits.Add('行上没有出「更新」，没有点') }
    elseif (-not $Manual.clicked) { $bits.Add("行上出了「更新」，没点上$(if ($Manual.error) { "：$($Manual.error)" })") }
    else {
        $bits.Add("存盘 → 点「更新」 $(& $secs $d.saveToUpdateClickMs)")
        if (-not $Manual.confirmed) { $bits.Add('点了「更新」，没有等到确认框') }
        else {
            $bits.Add("后端的答复：$(if ($Manual.request -and $Manual.request.reason) { [string]$Manual.request.reason } else { '没有记到' })")
            if ($Manual.caughtUp) {
                $bits.Add("点「更新」→ 后端追上 $(if ($Manual.caughtUp.ok) { & $secs $d.updateClickToCaughtUpMs } else { "没追上（等了 $(& $secs $Manual.caughtUp.waitedMs)）" })")
                $bits.Add("点「更新」→ 行上出预期的信号 $(if ($null -ne $d.updateClickToSignalMs) { & $secs $d.updateClickToSignalMs } else { '没出' })")
            }
        }
        $bits.Add("点「更新」→ 点「取最新」 $(& $secs $d.updateClickToGetWorkMs)")
    }
    return ($bits -join '；')
}

# ── 配置 ──
try {
    $loaded = Read-WebLocalConfig -LocalConfig $LocalConfig -Repo $Repo
    $cfg = $loaded.cfg
    $ci = Resolve-WebCopy -Cfg $cfg -Copy $Copy
    $settings = Read-WebStackSettings -Cfg $cfg -Repo $Repo
    if (-not $settings) { throw '本机配置里没有 web 段（隔离后端）' }
    $page = Read-WebPageSettings -Cfg $cfg -Settings $settings
    if (-not $page) { throw '本机配置的 web 段里没有 page（页面代码的工作树、端口、缓存目录）' }
    $startTruth = Get-WebStartTruth -CopyRoot $ci.root
}
catch { Write-Host "配置不对：$($_.Exception.Message)"; exit 7 }
$pageProblems = @(Test-WebPageSettings -Page $page -Settings $settings)
if ($pageProblems.Count) {
    foreach ($p in $pageProblems) { Write-Host "  [$($p.code)] $($p.text)" }
    Write-Host '配置不对：页面服务的设置没过核对。'
    exit 7
}
$localConfigPath = [string]$loaded.path

# ── 资产检查：没过就什么都不动 ──
$assetArgs = @('-NoProfile', '-File', $assetScript)
if ($CaseTable) { $assetArgs += @('-CaseTable', $tableFile) }
$asset = Invoke-Child -File $pwsh -Arguments $assetArgs
if ($asset.code -ne 0) {
    foreach ($line in $asset.lines) { Write-Host "  $line" }
    Write-Host "资产检查没过（退出 $($asset.code)），什么都没动。"
    exit 3
}
Say "资产检查：$(@($asset.lines)[-1])"

# ── 用例表、选哪几条 ──
$read = Read-WebCaseTable -Path $tableFile
$doc = $read.doc
$suite = Get-WebSuiteFacts -SuiteDir $suiteDir
$known = @($doc.cases | ForEach-Object { [string]$_.id })
$asked = @($Case | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
$selected = if ($asked.Count) { @($asked | Select-Object -Unique) } else { $known }
$unknown = @($selected | Where-Object { $known -cnotcontains $_ })
if ($unknown.Count) { Write-Host "用例表里没有：$($unknown -join '、')。表里有：$($known -join '、')"; exit 2 }

# ── 运行目录 ──
$stamp = $startedAt.ToString('yyyyMMdd-HHmmss')
if (-not $OutDir) { $OutDir = Join-Path ([string]$cfg.runs_dir) ('web\{0}-{1}' -f $(if ($PlanOnly) { 'plan' } else { 'run' }), $stamp) }
$OutDir = [IO.Path]::GetFullPath($OutDir)
if ([IO.Path]::GetPathRoot($OutDir) -ieq [IO.Path]::GetPathRoot($env:SystemRoot)) { Write-Host "运行目录不能在系统盘上：$OutDir"; exit 2 }
if ((Test-Path -LiteralPath $OutDir) -and @(Get-ChildItem -LiteralPath $OutDir -Force).Count) { Write-Host "运行目录里已经有东西，换一个：$OutDir"; exit 2 }
$tempDir = Join-Path $OutDir '_tmp'

# 同一时刻只跑一趟：两趟会抢同一份副本、同一台后端、同一个页面服务。锁是一个独占打开的文件，进程没了锁就没了。
$lock = $null
if (-not $PlanOnly) {
    $lockFile = Join-Path ([string]$cfg.runs_dir) 'web\_suite-web.lock'
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $lockFile) | Out-Null
    try { $lock = [IO.File]::Open($lockFile, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None) }
    catch { Write-Host "另一趟编排正在跑（锁：$lockFile），这一趟没开始。"; exit 2 }
}
New-Item -ItemType Directory -Force -Path $OutDir, $tempDir | Out-Null
Say "运行目录：$OutDir"
Say "选中 $($selected.Count) 条：$($selected -join '、')$(if ($PlanOnly) { '（只写运行配置，不跑）' })"

function Invoke-Runner {
    # 调页面那一侧的 runner。TEMP / TMP 指到运行目录下的 _tmp：runner 不肯把临时文件放在系统盘上，浏览器的临时目录也跟着这两个变量走
    param([Parameter(Mandatory)][string[]]$NodeArgs, [string]$Log = '', [switch]$Show)
    $keep = @{ TEMP = $env:TEMP; TMP = $env:TMP }
    try {
        $env:TEMP = $tempDir; $env:TMP = $tempDir
        return Invoke-Child -File 'node' -Arguments $NodeArgs -WorkDir $page.tree -Log $Log -Show:$Show
    }
    finally { $env:TEMP = $keep.TEMP; $env:TMP = $keep.TMP }
}

function Invoke-StartReset([int]$Index, [string]$Why, [string]$Follow = 'auto', [switch]$AtEnd) {
    # 回到起点并把后端起起来。有 E3D 进程或会话锁时（重置脚本退出 2：那时不该动副本）等一等再试，最多 -WaitMinutes 分钟。
    # 重置脚本带 -Start 时退出 2 只有这两种来由；后端的端口被别的进程占着是退出 5（等不来的事，不等，直接按回不到起点算）。
    # -Follow manual：后端按「不自动跟库」起（手动路径的用例要的）；不给就是照常自动跟库。-AtEnd：这一趟末尾的那一次（不在哪条用例之前）。
    $log = Join-Path $OutDir $(if ($AtEnd) { 'reset-end.console.log' } else { 'reset-{0:00}.console.log' -f $Index })
    $resetArgs = @('-NoProfile', '-File', $resetScript, '-Copy', $Copy, '-Start', '-LocalConfig', $localConfigPath, '-Repo', $Repo)
    if ($Follow -ceq 'manual') { $resetArgs += '-NoFollow' }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $tries = 0
    while ($true) {
        $tries++
        $r = Invoke-Child -File $pwsh -Arguments $resetArgs -Log $log
        if ($r.code -ne 2 -or $sw.Elapsed.TotalMinutes -ge $WaitMinutes) { break }
        if ($tries -eq 1) { Say "现在回不了起点（有 E3D 进程或会话锁），等一等再试，最多等 $WaitMinutes 分钟" }
        Start-Sleep -Seconds 30
    }
    $tail = @($r.lines | Where-Object { $_ } | Select-Object -Last 4)
    foreach ($line in $tail) { Write-Host "    $line" }
    # 复位脚本自己核对过的三水位那一行，原样带进报告
    $levels = @($r.lines | Where-Object { $_ -match '^三水位：' } | Select-Object -Last 1)
    return [ordered]@{
        before = $(if ($AtEnd) { $null } else { $Index }); at_end = [bool]$AtEnd; why = $Why; follow = $Follow; ok = ($r.code -eq 0); exit = $r.code; tries = $tries
        seconds = [math]::Round($sw.Elapsed.TotalSeconds, 1); log = $log; levels = $(if ($levels.Count) { [string]$levels[0] } else { $null }); tail = $tail; error = $null
    }
}

# ── 这个脚本自己出的、没料到的错 ──
# 各步自己报的「不成」（回不到起点、页面服务用不了、runner 没写出报告……）各有各的记法；这里记的是脚本自己抛出来的错
# （哪个文件写不下去、哪份记录的样子和料想的不一样……）。记下来接着收尾、照样写报告，退出码 9：不让一趟跑到一半没有报告就没了。
$crashes = [Collections.Generic.List[object]]::new()
function Add-Crash([string]$Where, $ErrorRecord) {
    $info = $ErrorRecord.InvocationInfo
    $at = if ($info -and $info.ScriptName) { "$(Split-Path -Leaf $info.ScriptName) 第 $($info.ScriptLineNumber) 行" } else { '' }
    $message = [string]$ErrorRecord.Exception.Message
    # 和子进程的输出一个规矩：带账号口令字样的原话不记
    if ($message -match $mask) { $message = '（错误的原话里有像账号口令的字样，没记）' }
    $crash = [ordered]@{ where = $Where; message = $message; at = $at; time = (Get-Date).ToString('HH:mm:ss') }
    $crashes.Add($crash)
    return $crash
}

# ── 逐条用例 ──
$parts = [Collections.Generic.List[object]]::new()
$resets = [Collections.Generic.List[object]]::new()
$titles = [ordered]@{}
$environment = $null
$needReset = $true
$resetWhy = '这一趟的开头'
# 后端现在是按哪种方式起的：auto 自动跟库；manual 不自动跟库（手动路径的用例要的）；unknown 这一趟还没起过，或者上一次没起成
$backendFollow = 'unknown'
$followText = @{ auto = '自动跟库'; manual = '不自动跟库' }
$pathText = @{ auto = '自动'; manual = '手动' }
$stop = $null
# 上一次「脚本自己出错」是在第几条用例上（连着两条都出错就不往下跑了）
$lastCrashIndex = 0
$index = 0
foreach ($id in $selected) {
    $index++
    $caseDef = @($doc.cases | Where-Object { [string]$_.id -ceq $id })[0]
    $mode = if ((Test-WebCaseKey $caseDef 'mode') -and $caseDef.mode) { [string]$caseDef.mode } else { 'auto' }
    $part = [ordered]@{
        index = $index; id = $id; title = [string]$caseDef.title; suite_case = [string]$caseDef.suite_case; mode = $mode; restore = [string]$caseDef.restore
        status = 'not-run'; verdict = $null; reason = ''; reset = $null; config = $null; dir = $null; report = $null; console = $null
        runner_exit = $null; seconds = $null; table_notes = @(Get-WebCaseList $(if (Test-WebCaseKey $caseDef 'notes') { $caseDef.notes }))
        not_checked_by_x = @(); gaps = @(); legs = @()
    }
    $parts.Add($part)
    $defaultLegs = @((New-LegRow 'apply' @('W1', 'W2', 'W3', 'W4', 'W5', 'W6') ''), (New-LegRow 'restore' @('W7', 'W6') ''))
    $part.legs = $defaultLegs
    if ($stop) { $part.reason = $stop.text; continue }
    # 从这里到这条用例结束都包在 try 里：哪一步要是脚本自己抛了错（不是它报的「不成」），这条记成没跑完，回起点接着跑下一条（见下面的 catch）
    try {
        $partName = 'part-{0:00}-{1}' -f $index, $id

        if (-not $PlanOnly) {
            # 后端的起法要和这条用例走的路径对上（手动路径要「不自动跟库」，自动路径要「自动跟库」）：对不上就回一次起点换过来
            $switchFollow = (-not $needReset) -and ($backendFollow -cne $mode)
            if ($needReset -or $switchFollow -or $ResetEach) {
                $why = if ($needReset) { $resetWhy } elseif ($switchFollow) { "这条走$($pathText[$mode])路径，后端要换成$($followText[$mode])的起法" } else { '带了 -ResetEach' }
                Say "回到起点并起后端（$why$(if ($mode -ceq 'manual') { '；后端按不自动跟库起' })）…"
                $reset = Invoke-StartReset $index $why -Follow $mode
                $resets.Add($reset)
                $part.reset = $reset
                if (-not $reset.ok) {
                    $backendFollow = 'unknown'
                    $part.reason = "回不到起点（Reset-StartPackage.ps1 -Start$(if ($mode -ceq 'manual') { ' -NoFollow' }) 退出 $($reset.exit)；输出在 $($reset.log)）"
                    $stop = @{ code = 4; text = "前面（$id 之前）回不到起点，后面的都没有往下跑" }
                    Say "$id 没跑：$($part.reason)"
                    continue
                }
                $needReset = $false
                $backendFollow = $mode
            }
            $service = Start-WebPage -Page $page
            if (-not $service.ok) {
                foreach ($line in $service.log_head) { Write-Host "    | $line" }
                $part.reason = "页面服务用不了：$($service.text)"
                $stop = @{ code = 5; text = "页面服务用不了，后面的都没有往下跑：$($service.text)" }
                Say "$id 没跑：$($part.reason)"
                continue
            }
            if ($service.started) { Say $service.text }
        }

        # 表里的名字 → 参考号：每条之前现取
        try { $tree = Get-WebSuiteNodes -Settings $settings }
        catch {
            $part.reason = "读不到隔离后端的模型树：$($_.Exception.Message)"
            Say "$id 没跑：$($part.reason)"
            $needReset = $true; $resetWhy = "上一条（$id）读不到后端的模型树"
            continue
        }
        $made = New-WebRunConfig -Doc $doc -CaseIds @($id) -Suite $suite -Tree $tree -StartTruth $startTruth -PageOrigin $page.origin -BackendOrigin $page.backend `
            -Project ([string]$ci.project_name) -LegScript $legScript -Copy $Copy -LocalConfig $localConfigPath -BrowserChannel $page.browser_channel `
            -What "增量网页验收：$id $([string]$caseDef.title)（按用例表生成，表的校验值前 12 位 $($read.sha256.Substring(0, 12))）"
        if ($made.problems.Count) {
            $part.reason = '按表生成不出运行配置：' + ($made.problems -join '；')
            Say "$id 没跑：$($part.reason)"
            continue
        }
        $configFile = Join-Path $OutDir "$partName.config.json"
        [IO.File]::WriteAllText($configFile, (($made.config | ConvertTo-Json -Depth 14) + "`n"), $utf8)
        $part.config = $configFile
        $part.not_checked_by_x = @(if ($made.notes.Contains($id)) { $made.notes[$id] })
        $legPlan = @($made.config.cases[0].legs)
        $part.legs = @(foreach ($leg in $legPlan) { New-LegRow ([string]$leg.id) @($leg.required) '' })
        $partDir = Join-Path $OutDir $partName
        if ($PlanOnly) {
            # 这份运行配置页面那一侧认不认：拿 runner 自己开头的那一套核对过一遍（只核对，什么都不开、不建）
            $checked = Invoke-Runner -NodeArgs @($page.run_script, '--config', $configFile, '--out', $partDir, '--check-config')
            $part.runner_exit = $checked.code
            if ($checked.code -ne 0) {
                $said = @($checked.lines | Where-Object { $_ } | Select-Object -First 6) -join '；'
                $part.reason = "运行配置写出来了，但页面那一侧的 runner 不认（--check-config 退出 $($checked.code)）：$said"
                Say "$id 没跑：$($part.reason)"
                continue
            }
            $part.status = 'planned'
            Say "$id：运行配置写好了，runner 的核对也过了 $configFile"
            continue
        }

        # 调页面那一侧的 runner
        $consoleLog = Join-Path $OutDir "$partName.console.log"
        $part.dir = $partDir; $part.console = $consoleLog
        Say "跑 $id：$([string]$caseDef.title)$(if ($mode -ceq 'manual') { '（手动路径）' })"
        $nodeArgs = @($page.run_script, '--config', $configFile, '--out', $partDir)
        if ($Headed) { $nodeArgs += '--headed' }
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $run = Invoke-Runner -NodeArgs $nodeArgs -Log $consoleLog -Show
        $part.runner_exit = $run.code
        $part.seconds = [math]::Round($sw.Elapsed.TotalSeconds, 1)

        $reportFile = Join-Path $partDir 'report.json'
        $rep = $null
        if (Test-Path -LiteralPath $reportFile -PathType Leaf) {
            try { $rep = Get-Content -LiteralPath $reportFile -Raw -Encoding UTF8 | ConvertFrom-Json } catch { $rep = $null }
        }
        $ranCase = if ($rep) { @($rep.cases | Where-Object { [string]$_.id -ceq $id })[0] } else { $null }
        if (-not $ranCase) {
            # runner 没跑到这条用例（比如浏览器的网络锁没验过、预热页面没成），或者根本没写出报告
            $part.status = 'incomplete'
            $part.report = $(if ($rep) { $reportFile } else { $null })
            $part.reason = if ($rep) { "runner 没跑到这条用例（退出 $($run.code)）：$(Get-Text $rep.error)" } else { "runner 没写出报告（退出 $($run.code)）；输出在 $consoleLog" }
            foreach ($leg in $part.legs) { $leg.reason = '这条用例没开始' }
            Say "$id 没跑完：$($part.reason)"
            $needReset = $true; $resetWhy = "上一条（$id）没跑完"
            continue
        }
        $part.report = $reportFile
        if (-not $environment -and $rep.environment) { $environment = $rep.environment }
        $part.status = if ($ranCase.completed) { 'ran' } else { 'incomplete' }
        $part.verdict = [string]$ranCase.verdict
        $caseError = Get-Text $ranCase.error

        $rows = [Collections.Generic.List[object]]::new()
        $gapSeen = [ordered]@{}
        $brokenAt = ''
        foreach ($planned in $legPlan) {
            $legId = [string]$planned.id
            $ran = @($ranCase.legs | Where-Object { [string]$_.id -ceq $legId })[0]
            if (-not $ran) {
                $rows.Add((New-LegRow $legId @($planned.required) $(if ($brokenAt) { "前一条腿（$brokenAt）没跑完，这条腿没开始" } elseif ($caseError) { "这条腿没开始：$caseError" } else { '这条腿没开始' })))
                continue
            }
            $commandExit = if ($ran.command -and $null -ne $ran.command.code) { [int]$ran.command.code } else { $null }
            $evidence = if ($ran.command -and $ran.command.evidence) { [string]$ran.command.evidence } elseif ($ran.legResult -and $ran.legResult.evidence) { [string]$ran.legResult.evidence } else { $null }
            if (-not $ran.completed) {
                $brokenAt = $legId
                # 入口的退出码经腿命令原样带出来：6 / 7 / 8 都是「这一批根本没跑」，和「跑了但没过」不是一回事，写清楚
                $entry = switch ($commandExit) {
                    6 { '入口没等到能开 E3D 会话，这一批没跑，副本没动' }
                    7 { '入口说配置或副本不对，这一批没跑' }
                    8 { '同名的一批已经在排队或在跑，这一批没跑' }
                    default { '' }
                }
                $why = @(@($entry, (Get-Text $ran.error)) | Where-Object { $_ }) -join '；'
                $row = New-LegRow $legId @($planned.required) $(if ($why) { $why } else { "腿命令没跑完（退出 $commandExit）" })
                $row.title = [string]$ran.title; $row.command_exit = $commandExit; $row.evidence = $evidence; $row.e3d_sessions = @(Get-LegSessions $evidence)
                $row.quit_grace_secs = Get-LegQuitGrace ([string]$ranCase.dir) $legId
                $row.backend_failures = @(Get-LegBackendFailures -CaseDir ([string]$ranCase.dir) -RequestsFile $(if ($ran.files) { [string]$ran.files.requests } else { '' }) -BackendOrigin $page.backend -CopyRoot ([string]$ci.root))
                $rows.Add($row)
                continue
            }
            $cells = [ordered]@{}
            $problems = [Collections.Generic.List[string]]::new()
            foreach ($w in $checkpoints) {
                $j = if ($ran.judgements) { $ran.judgements.PSObject.Properties[$w] } else { $null }
                if (-not $j) { $cells[$w] = '不适用'; continue }
                $j = $j.Value
                $cells[$w] = [string]$j.label
                if (-not $titles.Contains($w) -and $j.title) { $titles[$w] = [string]$j.title }
                if ([string]$j.verdict -ceq 'fail') { foreach ($p in @($j.problems | Select-Object -First 5)) { $problems.Add("${w}：$(Get-Text $p)") } }
                foreach ($g in @($j.gaps)) {
                    $key = if ($g -is [string]) { $g } else { [string]$g.gap }
                    if (-not $key) { continue }
                    if (-not $gapSeen.Contains($key)) { $gapSeen[$key] = [ordered]@{ gap = $key; count = 0; first = "$legId ${w}：$(Get-Text $g)" } }
                    $gapSeen[$key].count++
                }
            }
            $rows.Add([ordered]@{
                    id = $legId; title = [string]$ran.title; completed = $true; required = @($ran.required); cells = $cells
                    verdict = $(if ($ran.summary) { [string]$ran.summary.verdict } else { $null }); reason = ''
                    gaps = @(if ($ran.summary) { $ran.summary.gaps }); problems = $problems.ToArray(); evidence = $evidence; command_exit = $commandExit
                    camera = $ran.camera; seconds = $(if ($ran.durations -and $ran.durations.legMs) { [math]::Round([double]$ran.durations.legMs / 1000, 1) } else { $null })
                    e3d_sessions = @(Get-LegSessions $evidence)
                    backend_failures = @(Get-LegBackendFailures -CaseDir ([string]$ranCase.dir) -RequestsFile $(if ($ran.files) { [string]$ran.files.requests } else { '' }) -BackendOrigin $page.backend -CopyRoot ([string]$ci.root))
                    manual = $(if ($ran.PSObject.Properties['manual']) { $ran.manual } else { $null })
                    quit_grace_secs = (Get-LegQuitGrace ([string]$ranCase.dir) $legId)
                })
        }
        $part.legs = $rows.ToArray()
        $part.gaps = @($gapSeen.Values)
        if ($part.status -cne 'ran') {
            $part.reason = if ($caseError) { $caseError } else { @($part.legs | Where-Object { $_.reason } | ForEach-Object { "$($_.id)：$($_.reason)" }) -join '；' }
            $needReset = $true; $resetWhy = "上一条（$id）没跑完"
            Say "$id 没跑完：$($part.reason)"
        }
        elseif ($part.verdict -cnotin 'pass', 'known-gap') { $needReset = $true; $resetWhy = "上一条（$id）有「不过」"; Say "$id 跑完：有「不过」" }
        else {
            Say "$id 跑完：$(if ($part.verdict -ceq 'pass') { '全过' } else { '没有「不过」，有已知缺口' })"
            # 删掉重建之后参考号换了，起点的 E3D 导出（按参考号记）对下一条不再适用
            if ([string]$caseDef.restore -ceq 'rebuild') { $needReset = $true; $resetWhy = "上一条（$id）的还原是删掉重建，参考号换了" }
        }
    }
    catch {
        # 没料到的错：这一条记成没跑完（还没调 runner 的记成没跑），回起点接着跑下一条；连着两条都这样就不往下跑了。报告照样写，退出码 9
        $crash = Add-Crash "跑 $id" $_
        if ($part.console) { $part.status = 'incomplete' }
        $part.reason = "编排脚本自己出错：$($crash.message)$(if ($crash.at) { "（$($crash.at)）" })"
        $needReset = $true; $resetWhy = "上一条（$id）跑的时候编排脚本自己出错"
        # 这条走的是手动路径：出错的时候后端可能已经按「不自动跟库」起了。按「是」算，后面回起点或收尾的时候会换回自动跟库
        if (-not $PlanOnly -and $mode -ceq 'manual') { $backendFollow = 'manual' }
        Say "$id 出错：$($part.reason)"
        if ($lastCrashIndex -and $lastCrashIndex -eq $index - 1) { $stop = @{ code = 9; text = "连着两条用例（$id 和它前面那一条）编排脚本都自己出错，后面的都没有往下跑" } }
        $lastCrashIndex = $index
    }
}

# ── 后端换回自动跟库 ──
# 后端的起法是整台的：最后起的那一次是「不自动跟库」（手动路径的用例排在最后，或者它后面的都没往下跑）时，收尾前再回一次起点换回来，
# 免得这一趟之后接着用这台后端时它不跟库。三水位齐平由复位脚本自己核对；没换成按「回不到起点」算（退出 4）。
$followBack = $null
if (-not $PlanOnly -and $backendFollow -ceq 'manual') {
    Say '回到起点并起后端（这一趟最后起的后端是不自动跟库的，换回自动跟库）…'
    $followWhy = '这一趟最后起的后端是不自动跟库的（手动路径的用例），换回自动跟库'
    try { $followBack = Invoke-StartReset $index $followWhy -AtEnd }
    catch {
        $crash = Add-Crash '跑完把后端换回自动跟库' $_
        $followBack = [ordered]@{
            before = $null; at_end = $true; why = $followWhy; follow = 'auto'; ok = $false; exit = $null; tries = 0
            seconds = $null; log = $null; levels = $null; tail = @(); error = "编排脚本自己出错：$($crash.message)$(if ($crash.at) { "（$($crash.at)）" })"
        }
    }
    $resets.Add($followBack)
    if ($followBack.ok) { $backendFollow = 'auto' }
    elseif ($followBack.error) { $backendFollow = 'unknown'; Say "后端没换回自动跟库（$($followBack.error)）" }
    else { $backendFollow = 'unknown'; Say "后端没换回自动跟库（Reset-StartPackage.ps1 -Start 退出 $($followBack.exit)；输出在 $($followBack.log)）" }
}

# ── 跑完之后副本的现状（只看不动） ──
$endState = $null
if (-not $PlanOnly) {
    Say '核对副本现状（只看不动）…'
    $endLog = Join-Path $OutDir 'end-check.console.log'
    try {
        $check = Invoke-Child -File $pwsh -Arguments @('-NoProfile', '-File', $resetScript, '-Copy', $Copy, '-CheckOnly', '-LocalConfig', $localConfigPath, '-Repo', $Repo) -Log $endLog
        $endText = switch ($check.code) {
            0 { '在起点' }
            2 { '现在核对不了（有 E3D 进程或会话锁）' }
            3 { '和起点不一样，还原得了（下一趟的开头会回到起点）' }
            4 { '和起点不一样，而且还原不了' }
            6 { '副本在起点；留的后端起点数据现在不能用' }
            7 { '副本在起点；后端启动前检查没过（或配置不对）' }
            default { "没核成（退出 $($check.code)）" }
        }
        $endState = [ordered]@{ exit = $check.code; text = $endText; log = $endLog }
    }
    catch {
        $crash = Add-Crash '跑完之后核对副本现状' $_
        $endState = [ordered]@{ exit = $null; text = "没核成（编排脚本自己出错：$($crash.message)）"; log = $endLog }
    }
    Say "副本现状：$($endState.text)"
}

# ── 结论和退出码 ──
# 这一段（定结论、拼两份报告、写出来）要是自己出了错，留一份最简的报告再退出（见下面的 catch）：不让一趟跑完了却没有报告
try {
    $failed = @($parts | Where-Object { $_.status -ceq 'ran' -and $_.verdict -cnotin 'pass', 'known-gap' })
    $notDone = @($parts | Where-Object { $_.status -cin 'not-run', 'incomplete' })
    $withGaps = @($parts | Where-Object { $_.status -ceq 'ran' -and $_.verdict -ceq 'known-gap' })
    # 没跑完的用例不算进「不过」（算「没跑完」，口径和退出码都不变），但它判过的腿里可能已经有「不过」的格子：结论那一句要点出来，
    # 不然表里明明有「不过」，结论却写着没有
    $notDoneFailedLegs = @(foreach ($part in $notDone) { foreach ($leg in @($part.legs)) { if ($leg.completed -and [string]$leg.verdict -ceq 'fail') { "$($part.id) $($leg.id)" } } })
    $notDoneFailedText = if ($notDoneFailedLegs.Count) { "（其中判过的腿里已经有「不过」：$($notDoneFailedLegs -join '、')）" } else { '' }
    $verdict = if ($failed.Count) { 'fail' } elseif ($notDone.Count) { 'incomplete' } elseif ($PlanOnly) { 'planned' } elseif ($withGaps.Count) { 'known-gap' } else { 'pass' }
    $exitCode = if ($stop -and $stop.code -eq 4) { 4 } elseif ($followBack -and -not $followBack.ok) { 4 } elseif ($endState -and $endState.exit -eq 4) { 4 } elseif ($crashes.Count) { 9 } elseif ($stop -and $stop.code -eq 5) { 5 } elseif ($failed.Count) { 1 } elseif ($notDone.Count) { 2 } else { 0 }
    $verdictText = switch ($verdict) {
        'fail' { "有「不过」：$(@($failed | ForEach-Object { $_.id }) -join '、')$(if ($notDone.Count) { "；另有 $($notDone.Count) 条没跑或没跑完$notDoneFailedText" })" }
        'incomplete' { "$(if ($notDoneFailedLegs.Count) { '跑完的用例里没有「不过」' } else { '没有「不过」' })，但有 $($notDone.Count) 条没跑或没跑完：$(@($notDone | ForEach-Object { $_.id }) -join '、')$notDoneFailedText" }
        'planned' { '只写了运行配置，没有跑' }
        'known-gap' { "选中的都跑完了，没有「不过」；有已知缺口：$(@($withGaps | ForEach-Object { $_.id }) -join '、')" }
        default { '选中的都跑完了，全过' }
    }
    if ($crashes.Count) { $verdictText += "；编排脚本自己出了 $($crashes.Count) 处没料到的错（见报告里「编排脚本自己出的错」）" }

    # 看点的说明是边跑边收的（哪条腿先判到哪一项就先记哪一项），写报告时按固定的次序排
    $titlesInOrder = [ordered]@{}
    foreach ($w in $checkpoints) { if ($titles.Contains($w)) { $titlesInOrder[$w] = $titles[$w] } }

    # 这一趟里隔离后端回的失败响应（逐条腿的在各自的记录里；只记不判）：按「状态码 + 方法 + 接口 + 错误码」合起来数
    $failureKinds = [ordered]@{}
    $failureLegs = [Collections.Generic.List[string]]::new()
    $failureTotal = 0
    $legsJudged = 0
    foreach ($part in $parts) {
        foreach ($leg in @($part.legs)) {
            if ($leg.completed) { $legsJudged++ }
            $found = @($leg.backend_failures | Where-Object { $_ })
            if (-not $found.Count) { continue }
            $failureLegs.Add("$($part.id) $($leg.id)")
            foreach ($g in $found) {
                $key = "$($g.status) $($g.method) $($g.path)$(if ($g.code) { " $($g.code)" })"
                if (-not $failureKinds.Contains($key)) { $failureKinds[$key] = 0 }
                $failureKinds[$key] += [int]$g.count
                $failureTotal += [int]$g.count
            }
        }
    }

    # 这一趟经入口开的 E3D 会话各是怎么收尾的（逐条腿的在各自的记录里；只记不判）
    $sessionKinds = @{ 'write' = '写宏'; 'export' = '导出'; 'probe' = '只读查询' }
    $sessionList = @(foreach ($part in $parts) { foreach ($leg in @($part.legs)) { foreach ($s in @($leg.e3d_sessions | Where-Object { $_ })) {
                    [ordered]@{ ended = [string]$s.ended; where = "$($part.id) $($leg.id) 的$(if ($sessionKinds.ContainsKey([string]$s.kind)) { $sessionKinds[[string]$s.kind] } else { [string]$s.kind })" }
                } } })
    $sessionsCut = @($sessionList | Where-Object { $_.ended -ceq 'ended-by-driver' } | ForEach-Object { $_.where })
    $sessionsUnknown = @($sessionList | Where-Object { $_.ended -ceq 'unknown' } | ForEach-Object { $_.where })
    # 各条腿带给驱动的退出宽限（秒），去重；平常只有一个数
    $sessionGraces = @(@(foreach ($part in $parts) { foreach ($leg in @($part.legs)) { if ($null -ne $leg.quit_grace_secs) { [int]$leg.quit_grace_secs } } }) | Sort-Object -Unique)

    $report = [ordered]@{
        schema      = 'increment-web-suite-report/1'
        what        = '增量测试「PML 触发 + 网页验收」：编排脚本一趟的汇总'
        started     = $startedAt.ToString('yyyy-MM-dd HH:mm:ss')
        finished    = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss')
        seconds     = [math]::Round($clock.Elapsed.TotalSeconds, 1)
        verdict     = $verdict
        verdict_text = $verdictText
        exit        = $exitCode
        plan_only   = [bool]$PlanOnly
        copy        = $Copy
        copy_root   = [string]$ci.root
        case_table  = [ordered]@{ file = $read.path; sha256 = $read.sha256; cases = $known.Count }
        selected    = @($selected)
        page        = [ordered]@{ origin = $page.origin; backend = $page.backend; tree = $page.tree }
        out_dir     = $OutDir
        environment = $environment
        checkpoints = $titlesInOrder
        e3d_sessions = [ordered]@{ total = $sessionList.Count; ended_by_driver = $sessionsCut; unknown = $sessionsUnknown; quit_grace_secs = $sessionGraces }
        backend_failures = [ordered]@{ total = $failureTotal; legs = $failureLegs.ToArray(); kinds = $failureKinds }
        resets      = $resets.ToArray()
        backend_follow_end = $(if ($PlanOnly) { $null } else { $backendFollow })
        parts       = $parts.ToArray()
        end_state   = $endState
        stopped     = $(if ($stop) { $stop.text } else { $null })
        not_done_failed_legs = @($notDoneFailedLegs)
        crashes     = $crashes.ToArray()
    }
    $reportJson = Join-Path $OutDir 'report.json'

    # ── report.md ──
    $statusText = @{ 'ran' = '跑完'; 'incomplete' = '没跑完'; 'not-run' = '没跑'; 'planned' = '只写了运行配置' }
    $caseVerdictText = @{ 'pass' = '全过'; 'known-gap' = '没有「不过」，有已知缺口'; 'fail' = '有「不过」' }
    $md = [Collections.Generic.List[string]]::new()
    $md.Add('# 增量网页验收：一趟的汇总')
    $md.Add('')
    $md.Add("- 时间：$($report.started) → $($report.finished)（用时 $($report.seconds) 秒）")
    $md.Add("- 结论：$verdictText（退出码 $exitCode）")
    $md.Add("- 用例表：$($read.path)（校验值前 12 位 $($read.sha256.Substring(0, 12))，共 $($known.Count) 条）；这一趟选中 $($selected.Count) 条：$($selected -join '、')")
    $md.Add("- 副本：$Copy（$([string]$ci.root)）；页面 $($page.origin)，接口转到 $($page.backend)")
    $md.Add("- 运行目录：$OutDir")
    if ($environment) {
        $code = if ($environment.code) { "；页面代码 $([string]$environment.code.commit)$(if (@($environment.code.uncommitted).Count) { "（另有 $(@($environment.code.uncommitted).Count) 个没提交的改动）" })" } else { '' }
        $backendVersion = if ($environment.backendHealth) { "；后端 $([string]$environment.backendHealth.version)" } else { '' }
        $md.Add("- 环境：浏览器 $([string]$environment.browser)；node $([string]$environment.node)$backendVersion$code")
    }
    if ($legsJudged -or $failureTotal) {
        # 有腿判过就写这一行，没有也写明，不静静地少一行
        $failureText = if ($failureTotal) { "共 $failureTotal 条，在 $($failureLegs.Count) 条腿里（$($failureLegs -join '、')）：$(@($failureKinds.Keys | ForEach-Object { "$_ ×$($failureKinds[$_])" }) -join '；')。逐条腿的见下面" } else { '没有' }
        $md.Add("- 隔离后端回的失败响应（只记不判）：$failureText")
    }
    if ($sessionList.Count) {
        $how = if ($sessionsCut.Count) { "；其中 $($sessionsCut.Count) 次宏走完后没等到 E3D 自己退出、驱动把会话收掉了（$($sessionsCut -join '、')）——存盘已经落了，入口照旧判过，只记不判" } else { '' }
        if ($sessionsUnknown.Count) { $how += "；$($sessionsUnknown.Count) 次怎么退的没记到（$($sessionsUnknown -join '、')）" }
        if (-not $how) { $how = '，都是 E3D 自己退出的' }
        $graceText = if ($sessionGraces.Count) { "（带给驱动的退出宽限：$($sessionGraces -join '、') 秒）" } else { '' }
        $md.Add("- E3D 会话：经入口开了 $($sessionList.Count) 次$how$graceText")
    }
    if ($followBack) {
        $followHow = if ($followBack.error) { $followBack.error } else { "Reset-StartPackage.ps1 -Start 退出 $($followBack.exit)，用时 $($followBack.seconds) 秒$(if ($followBack.tries -gt 1) { "，试了 $($followBack.tries) 次" })$(if ($followBack.levels) { "；$($followBack.levels)" })；输出在 $($followBack.log)" }
        $md.Add("- 跑完把后端换回自动跟库（这一趟最后起的后端是不自动跟库的）：$(if ($followBack.ok) { '成' } else { '没成' })，$followHow")
    }
    if ($stop) { $md.Add("- 中途停下：$($stop.text)") }
    foreach ($crash in $crashes) { $md.Add("- 编排脚本自己出的错（没料到的，这一趟的结果因此不全）：$($crash.where)：$($crash.message)$(if ($crash.at) { "（$($crash.at)）" })") }
    $md.Add('')
    $md.Add('## 用例 × 腿 × 看点')
    $md.Add('')
    $md.Add('| 用例 | 腿 | ' + ($checkpoints -join ' | ') + ' | 这条腿 |')
    $md.Add('|---|---|' + (($checkpoints | ForEach-Object { '---' }) -join '|') + '|---|')
    foreach ($part in $parts) {
        $first = $true
        foreach ($leg in $part.legs) {
            $cellTexts = foreach ($w in $checkpoints) { $label = [string]$leg.cells[$w]; if (@($leg.required) -ccontains $w) { "**$label**" } else { $label } }
            $legText = if (-not $leg.completed) { '没跑' } elseif ($leg.verdict -ceq 'pass') { '全过' } elseif ($leg.verdict -ceq 'known-gap') { '已知缺口' } elseif ($leg.verdict -ceq 'fail') { '不过' } else { [string]$leg.verdict }
            $md.Add("| $(if ($first) { "$($part.id) $($part.title)" }) | $($leg.id) | $($cellTexts -join ' | ') | $legText |")
            $first = $false
        }
    }
    $md.Add('')
    $md.Add('加粗的格子是规格要求这条腿必须判的（apply 腿 W1–W6，restore 腿 W7、W6）；其余是顺带判的。')
    $md.Add('「不适用」= 这条腿不判这一项（W7 只在还原腿判；不导 E3D 真值的用例不判 W4）。「已知缺口」不算过也不算不过。「没跑」的原因见下面逐条。')
    if ($titlesInOrder.Count) {
        $md.Add('')
        $md.Add('看点：' + (@($titlesInOrder.Keys | ForEach-Object { "$_ = $($titlesInOrder[$_])" }) -join '；'))
    }
    $md.Add('')
    $md.Add('## 逐条')
    foreach ($part in $parts) {
        $md.Add('')
        $md.Add("### $($part.id) $($part.title)")
        $md.Add('')
        $md.Add("- 套件用例：$($part.suite_case)；还原的比法：$($part.restore)$(if ($part.mode -ceq 'manual') { '；路径：手动（后端不自动跟库；每条腿先在行上点「更新」，后端追上、行上出「重载」之后再点「取最新」）' } elseif ($part.mode -cne 'auto') { "；路径：$($part.mode)" })")
        $state = [string]$statusText[[string]$part.status]
        if ($part.status -ceq 'ran') { $state += "；$(if ($caseVerdictText.ContainsKey([string]$part.verdict)) { $caseVerdictText[[string]$part.verdict] } else { [string]$part.verdict })" }
        $md.Add("- 状态：$state$(if ($null -ne $part.seconds) { "（runner 用时 $($part.seconds) 秒，退出 $($part.runner_exit)）" })")
        if ($part.reason) { $md.Add("- 原因：$($part.reason)") }
        if ($part.reset) { $md.Add("- 这条之前回了一次起点（$($part.reset.why)）：$(if ($part.reset.ok) { '成' } else { '没成' })，退出 $($part.reset.exit)，用时 $($part.reset.seconds) 秒$(if ($part.reset.tries -gt 1) { "，试了 $($part.reset.tries) 次" })$(if ($part.reset.follow -ceq 'manual') { '；后端按不自动跟库起' })$(if ($part.reset.levels) { "；$($part.reset.levels)" })") }
        foreach ($leg in $part.legs) {
            if ($leg.reason) { $md.Add("- $($leg.id) 腿没跑：$($leg.reason)") }
            foreach ($p in @($leg.problems)) { $md.Add("- $($leg.id) 腿不过：$p") }
            $failures = @($leg.backend_failures | Where-Object { $_ })
            if ($failures.Count) { $md.Add("- $($leg.id) 腿里隔离后端回的失败响应（只记不判）：$(@($failures | ForEach-Object { Format-BackendFailure $_ }) -join '；')") }
            if ($leg.manual) { $md.Add("- $($leg.id) 腿的手动路径（过没过由 W2 判，这里列经过）：$(Format-ManualLeg $leg.manual)") }
            if ($leg.camera) {
                # 相机只记不判：动了就把挪了多少、离看向的点前后多远写出来；没读到也写明，不静静地少一行
                $mm = { param($v) if ($null -eq $v) { '（没读到）' } else { '{0} mm' -f [math]::Round([double]$v) } }
                $cam = $leg.camera
                $unsettled = if (@($cam.beforeClick, $cam.afterClick | Where-Object { $_ -and $_.PSObject.Properties['atRest'] -and $_.atRest -eq $false }).Count) { '（读的时候相机还没停住，幅度只作参考）' } else { '' }
                $cameraText = if ($null -eq $cam.moved) { '位姿没读到，不知道点取最新前后动没动' }
                elseif (-not $cam.moved) { "点取最新前后没动$unsettled" }
                else {
                    $far = if ($cam.PSObject.Properties['viewDistanceMm'] -and $cam.viewDistanceMm) { "，离看向的点 $(& $mm $cam.viewDistanceMm.before) → $(& $mm $cam.viewDistanceMm.after)" } else { '' }
                    "点取最新前后动了：位置挪了 $(& $mm $cam.positionByMm)，看向的点挪了 $(& $mm $cam.targetByMm)$far$unsettled"
                }
                $md.Add("- $($leg.id) 腿的相机（只记不判）：$cameraText")
            }
            $sessions = @($leg.e3d_sessions | Where-Object { $_ })
            if ($sessions.Count) {
                $texts = foreach ($s in $sessions) {
                    $what = if ($sessionKinds.ContainsKey([string]$s.kind)) { $sessionKinds[[string]$s.kind] } else { [string]$s.kind }
                    $how = switch ([string]$s.ended) {
                        'self' { "E3D 自己退出$(if ([string]$s.e3d_exit -cne '0') { "，退出码 $($s.e3d_exit)" })" }
                        'ended-by-driver' { '宏走完了，没等到 E3D 自己退出，驱动把会话收掉了' }
                        default { '怎么退的没记到' }
                    }
                    $ses = if (@($s.sesno_moved).Count) { "会话号 $(@($s.sesno_moved) -join '、')" } else { '会话号没动' }
                    "$what $($s.seconds) 秒（$how；$ses）"
                }
                $md.Add("- $($leg.id) 腿经入口开的 E3D 会话（只记不判）：$(@($texts) -join '；')")
            }
        }
        foreach ($g in @($part.gaps)) { $md.Add("- 已知缺口 $($g.gap)：命中 $($g.count) 处，头一处 $($g.first)") }
        foreach ($n in @($part.not_checked_by_x)) { $md.Add("- 表里写了、X 这一项还不会按表核对的：$n") }
        foreach ($n in @($part.table_notes)) { $md.Add("- 用例表的备注：$n") }
        if ($part.report) { $md.Add("- 页面那一侧的记录：$($part.dir)（report.md / report.json，逐条腿的记录和截图在 $($part.id)\ 下）") }
        elseif ($part.config) { $md.Add("- 运行配置：$($part.config)") }
        $evidence = @($part.legs | Where-Object { $_.evidence } | ForEach-Object { "$($_.id) $($_.evidence)" })
        if ($evidence.Count) { $md.Add("- 入口留的 E3D 证据：$($evidence -join '；')") }
    }
    if ($endState) {
        $md.Add('')
        $md.Add('## 跑完之后副本的现状')
        $md.Add('')
        $md.Add("- $($endState.text)（$(if ($null -ne $endState.exit) { "Reset-StartPackage.ps1 -CheckOnly 退出 $($endState.exit)；" })输出在 $($endState.log)）")
    }
    $reportMd = Join-Path $OutDir 'report.md'
    # 两份报告都拼好了再一起写：拼到一半出错的话，不留下一份「结论写着没事」的 report.json
    [IO.File]::WriteAllText($reportJson, (($report | ConvertTo-Json -Depth 14) + "`n"), $utf8)
    [IO.File]::WriteAllText($reportMd, (($md -join "`n") + "`n"), $utf8)
}
catch {
    # 汇总的这一段自己出了错：留一份最简的报告（每条用例的状态和原因；逐条的记录还在各自的 part- 目录里），退出 9
    $crash = Add-Crash '定结论、写报告' $_
    $problem = "$($crash.message)$(if ($crash.at) { "（$($crash.at)）" })"
    Write-Host "汇总的时候编排脚本自己出错：$problem"
    # 最简的报告自己也可能拼不成、写不成（比如运行目录没了）：两份各写各的，成不成都按 9 退出
    try {
        $short = [Collections.Generic.List[string]]::new()
        $short.Add('# 增量网页验收：一趟的汇总（没写全）')
        $short.Add('')
        $short.Add("- 汇总的时候编排脚本自己出错，这份报告只有每条用例的状态（退出码 9）：$problem")
        $short.Add("- 运行目录：$OutDir（逐条用例的记录在各自的 part- 目录里）")
        foreach ($one in $crashes) { $short.Add("- 编排脚本自己出的错：$($one.where)：$($one.message)$(if ($one.at) { "（$($one.at)）" })") }
        $short.Add('')
        $short.Add('## 每条用例的状态')
        $short.Add('')
        foreach ($part in $parts) { $short.Add("- $($part.id)：$([string]$part.status)$(if ($part.verdict) { "；页面那一侧给这条用例的结论 $($part.verdict)" })$(if ($part.reason) { "；$($part.reason)" })") }
        [IO.File]::WriteAllText((Join-Path $OutDir 'report.md'), (($short -join "`n") + "`n"), $utf8)
    }
    catch { Write-Host "  最简的 report.md 也没写成：$($_.Exception.Message)" }
    try {
        $brief = [ordered]@{
            schema       = 'increment-web-suite-report/1'
            what         = '增量测试「PML 触发 + 网页验收」：编排脚本一趟的汇总（汇总时出错，只有每条用例的状态）'
            started      = $startedAt.ToString('yyyy-MM-dd HH:mm:ss')
            finished     = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss')
            verdict      = 'crashed'
            verdict_text = "汇总的时候编排脚本自己出错：$problem"
            exit         = 9
            out_dir      = $OutDir
            parts        = @($parts | ForEach-Object { [ordered]@{ id = $_.id; status = $_.status; verdict = $_.verdict; reason = $_.reason; dir = $_.dir; report = $_.report } })
            crashes      = $crashes.ToArray()
        }
        [IO.File]::WriteAllText((Join-Path $OutDir 'report.json'), (($brief | ConvertTo-Json -Depth 6) + "`n"), $utf8)
    }
    catch { Write-Host "  最简的 report.json 也没写成：$($_.Exception.Message)" }
    if ($lock) { $lock.Dispose() }
    exit 9
}

# ── 收尾：屏幕上留一张表 ──
Write-Host ''
foreach ($part in $parts) {
    foreach ($leg in $part.legs) {
        Write-Host ('  {0,-5} {1,-8} {2}' -f $part.id, $leg.id, (@($checkpoints | ForEach-Object { "$_ $($leg.cells[$_])" }) -join '  '))
    }
    if ($part.reason) { Write-Host "        原因：$($part.reason)" }
}
Write-Host ''
Say "结论：$verdictText"
Say "报告：$reportMd"
if ($lock) { $lock.Dispose() }
exit $exitCode
