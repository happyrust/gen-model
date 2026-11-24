#requires -Version 7
<#
.SYNOPSIS
    后端起点数据的公共函数（只供 web/ 下的脚本点源引用，自己不做任何事；要先点源 StartPackage.ps1 和 WebStack.ps1）。

    后端起点数据 = 隔离后端在「副本停在起点」时从头初始化完、闲下来、停掉之后，运行目录里的数据（库、模型资产、任务历史、空间树快照）。
    留在 <副本>\.baseline\backend\ 下：
      data\                 数据原样
      data-manifest.json    每个文件的大小和校验和
      snapshot.json         当时后端答出来的三水位、模型树、模型记录
      backend-start.json    描述：何时留的、对应哪个副本起点、哪一版程序和配置、上面几样的校验和
    以后每条用例开头把它放回运行目录再起后端：省掉重新初始化，而且每次都是同一份数据。

    数据库的口令不进起点数据：口令文件留在运行目录原处，描述里只记它的指纹（SHA256 的前 16 位）。库是带着这个口令建的，
    指纹对不上（口令文件丢了或换了）这份起点数据就不能用，要重新留。留的时候逐个文件查一遍，里面有口令明文就不留。

    运行目录里的东西分三类（Get-WebStackRunItemKind，按顶层名字分）：
      keep      留在原处，清数据时不动，也不进起点数据：口令文件、运行配置（里面有口令）、起停记录、每次起的进程日志、resource
      volatile  每次起之前删掉，不进起点数据：临时目录、写者锁、实例锁（进程是直接结束的，锁文件会留下）
      data      其余都算数据：清的时候删，留的时候拷

    进程开着的时候，它正写着的文件在目录里显示的大小不准（数据库的日志文件显示成 0），所以留、清、放回都要求两台进程已经停了。
#>

$script:WebStackRunKeepPattern = '^(db\.secret|DbOption\.toml|stack\.json|stack\.log|resource|(backend|database)-\d{8}-\d{6}\.(log|err))$'
$script:WebStackRunVolatilePattern = '^(tmp|writer-locks|\.gen-model\.instance\.lock)$'
# 任务表里还没到头的两种状态（后端 task_registry.rs 的 TaskState：其余 succeeded / partial / yielded / failed 都是终态）
$script:WebTaskOpenStates = @('queued', 'running')

function Get-WebStackRunItemKind([Parameter(Mandatory)][string]$Name) {
    if ($Name -match $script:WebStackRunKeepPattern) { return 'keep' }
    if ($Name -match $script:WebStackRunVolatilePattern) { return 'volatile' }
    return 'data'
}

function Get-BackendStartPaths {
    # 后端起点数据的几样东西各在哪（都在副本根下的 .baseline\backend 里；起点清单不把 .baseline 算进去）。
    param([Parameter(Mandatory)][string]$CopyRoot)
    $dir = Join-Path $CopyRoot '.baseline\backend'
    return [pscustomobject]@{
        dir        = $dir
        data       = Join-Path $dir 'data'
        manifest   = Join-Path $dir 'data-manifest.json'
        snapshot   = Join-Path $dir 'snapshot.json'
        descriptor = Join-Path $dir 'backend-start.json'
        staging    = Join-Path $CopyRoot '.baseline\backend.new'
        retired    = Join-Path $CopyRoot '.baseline\backend.old'
    }
}

function Get-WebTextSha256 {
    param([Parameter(Mandatory)][AllowEmptyString()][string]$Text)
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return ([BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($Text))) -replace '-', '').ToLowerInvariant() }
    finally { $sha.Dispose() }
}

function Get-WebFileSha256Fast {
    # 和 Get-WebStackFileSha256 算出来的一样，但共用调用方给的哈希对象（一口气算上千个小文件时快得多）。
    param([Parameter(Mandatory)]$Sha, [Parameter(Mandatory)][string]$Path)
    $stream = [IO.FileStream]::new($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read, 1048576)
    try { return ([BitConverter]::ToString($Sha.ComputeHash($stream)) -replace '-', '').ToLowerInvariant() }
    finally { $stream.Dispose() }
}

function Assert-WebStackRunDir {
    <#
        动运行目录之前的保险，不满足就抛错：它得是 <后端目录>\run，在这一轮工作区里，不在 project 目录和正式工程目录里；
        两台进程都不在、两个端口都空；里面没有指向别处的链接（删目录时不能顺着链接删到外面去）。
    #>
    param([Parameter(Mandatory)]$Settings, [Parameter(Mandatory)]$Cfg)
    $s = $Settings
    $ic = [StringComparison]::OrdinalIgnoreCase
    $run = $s.run_dir.TrimEnd('\')
    if ((Split-Path -Leaf $run) -ne 'run' -or (Split-Path -Parent $run) -ine $s.backend_dir.TrimEnd('\')) { throw "运行目录不是 <后端目录>\run：$run" }
    $workspace = ([string]$Cfg.workspace).TrimEnd('\') + '\'
    if (-not ($run + '\').StartsWith($workspace, $ic)) { throw "运行目录不在这一轮工作区下：$run" }
    $projects = (Join-Path ([string]$Cfg.workspace) 'project').TrimEnd('\') + '\'
    if (($run + '\').StartsWith($projects, $ic)) { throw "运行目录在 project 目录里面：$run" }
    foreach ($root in @((Get-WebDenyList).OfficialProjectRoots)) {
        $official = (([string]$root) -replace '/', '\').TrimEnd('\') + '\'
        if (($run + '\').StartsWith($official, $ic)) { throw '运行目录在正式工程目录里面' }
    }
    $state = Get-WebStackState -Settings $s
    if ($state.server.ours -or $state.database.ours) { throw '后端的进程还在，先停' }
    foreach ($port in $s.api_port, $s.db_port) {
        if (@(Get-WebStackListeners $port).Count) { throw "端口 $port 还有进程在听" }
    }
    if (Test-Path -LiteralPath $run -PathType Container) {
        $links = @(Get-ChildItem -LiteralPath $run -Recurse -Force -Attributes ReparsePoint -ErrorAction SilentlyContinue)
        if ($links.Count) { throw "运行目录里有 junction / 符号链接，不动：$($links[0].FullName)" }
    }
}

function Get-WebStackRunData {
    # 运行目录里现在有什么：顶层每一项归哪一类、多少个文件、多大。只看不动。进程开着时大小不准（见文件头）。
    param([Parameter(Mandatory)]$Settings)
    $items = [Collections.Generic.List[object]]::new()
    if (Test-Path -LiteralPath $Settings.run_dir -PathType Container) {
        foreach ($item in (Get-ChildItem -LiteralPath $Settings.run_dir -Force | Sort-Object Name)) {
            if ($item.PSIsContainer) {
                $m = Get-ChildItem -LiteralPath $item.FullName -Recurse -File -Force | Measure-Object Length -Sum
                $items.Add([ordered]@{ name = $item.Name; kind = (Get-WebStackRunItemKind $item.Name); dir = $true; files = [int]$m.Count; bytes = [long]$m.Sum })
            }
            else { $items.Add([ordered]@{ name = $item.Name; kind = (Get-WebStackRunItemKind $item.Name); dir = $false; files = 1; bytes = [long]$item.Length }) }
        }
    }
    $data = @($items | Where-Object { $_.kind -eq 'data' })
    return [pscustomobject]@{
        items      = @($items)
        data_names = @($data | ForEach-Object { $_.name })
        data_files = [int](($data | ForEach-Object { $_.files } | Measure-Object -Sum).Sum)
        data_bytes = [long](($data | ForEach-Object { $_.bytes } | Measure-Object -Sum).Sum)
    }
}

function Clear-WebStackRunData {
    <#
        把运行目录里的数据和锁、临时文件删掉（data 和 volatile 两类），keep 一类不动。删之前过一遍 Assert-WebStackRunDir。
        删完这台后端再起就是从头初始化（或者等着放回起点数据）。返回删了哪几项、多少个文件、多大。
    #>
    param([Parameter(Mandatory)]$Settings, [Parameter(Mandatory)]$Cfg)
    Assert-WebStackRunDir -Settings $Settings -Cfg $Cfg
    $before = Get-WebStackRunData -Settings $Settings
    $removed = [Collections.Generic.List[string]]::new()
    $files = 0; $bytes = [long]0
    foreach ($item in @($before.items | Where-Object { $_.kind -ne 'keep' })) {
        $path = Join-Path $Settings.run_dir $item.name
        if ($item.dir) { Remove-Item -LiteralPath $path -Recurse -Force } else { Remove-Item -LiteralPath $path -Force }
        $removed.Add($item.name); $files += $item.files; $bytes += $item.bytes
    }
    if ($removed.Count) { Add-WebStackLog $Settings "清运行目录里的数据：$($removed -join '、')（$files 个文件，$([math]::Round($bytes / 1MB, 1)) MB）" }
    return [pscustomobject]@{ removed = @($removed); files = $files; bytes = $bytes }
}

function Get-WebStackSecretPrint {
    # 口令文件的指纹：文件 SHA256 的前 16 位。只为认出「口令文件还是不是留起点数据时那一个」；口令本身不读出来、不记。没有口令文件返回空串。
    param([Parameter(Mandatory)]$Settings)
    if (-not (Test-Path -LiteralPath $Settings.secret_file -PathType Leaf)) { return '' }
    return (Get-WebStackFileSha256 $Settings.secret_file).Substring(0, 16)
}

function Get-BackendStartIdentity {
    <#
        一份后端起点数据和哪些东西绑在一起：程序（后端程序的校验和、整份来源记录的校验和）、运行配置（遮住口令后的每一行）、
        口令文件的指纹、盯着的库、副本的起点（起点清单的校验和）。留的时候记下，放回之前逐项比，有一项不同就不能用。
        顺带把启动前检查的结果交出来（check）：程序的校验和是它逐个文件算过、和来源记录对过的。
    #>
    param([Parameter(Mandatory)]$Settings, [Parameter(Mandatory)]$Cfg, [Parameter(Mandatory)]$Copy, [Parameter(Mandatory)]$Start)
    $check = Test-WebStackPlan -Plan (New-WebStackPlan -Settings $Settings -ProjectRoot $Copy.root) -Cfg $Cfg -CopyKey $Copy.key
    $identity = [ordered]@{
        backend_version        = [string]$check.facts.programs.backend_version
        backend_sha256         = [string]$check.facts.programs.backend_sha256
        database_version       = [string]$check.facts.programs.database_version
        release                = [string]$check.facts.programs.release
        programs_record_sha256 = $(if (Test-Path -LiteralPath $Settings.source_record -PathType Leaf) { Get-WebStackFileSha256 $Settings.source_record } else { '' })
        config_sha256          = (Get-WebTextSha256 (@($check.masked_lines) -join "`n"))
        secret_print           = (Get-WebStackSecretPrint -Settings $Settings)
        watch                  = @($Settings.watch | ForEach-Object { [int]$_ })
        copy_manifest_sha256   = [string]$Start.descriptor.manifest_sha256
        project_path           = [string]$check.facts.project_path
    }
    return [pscustomobject]@{ check = $check; identity = $identity }
}

function New-WebStackApiClient {
    # 一条只通向这台后端（本机回环 + 配的接口端口）的连接：不走代理，不跟跳转。端口要是现网的直接抛错。连着发很多请求时用它（比逐个 Invoke-WebStackApi 快）。用完 $client.http.Dispose()。
    param([Parameter(Mandatory)]$Settings, [int]$TimeoutSec = 60)
    $deny = Get-WebDenyList
    if (@($deny.LivePorts | ForEach-Object { [int]$_ }) -contains [int]$Settings.api_port) { throw '接口端口配成了现网端口，不发请求' }
    $handler = [System.Net.Http.HttpClientHandler]::new()
    $handler.UseProxy = $false
    $handler.AllowAutoRedirect = $false
    $http = [System.Net.Http.HttpClient]::new($handler, $true)
    $http.Timeout = [TimeSpan]::FromSeconds($TimeoutSec)
    return [pscustomobject]@{ http = $http; base = "http://127.0.0.1:$([int]$Settings.api_port)"; requests = 0 }
}

function Invoke-WebStackClient {
    # 用 New-WebStackApiClient 给的连接发一个请求（给了 -Body 就是 POST）。路径必须以单个 / 开头，拼出来的地址只能是本机回环上配的那个端口。返回状态码和响应原文。
    param([Parameter(Mandatory)]$Client, [Parameter(Mandatory)][string]$Path, $Body = $null)
    if ($Path -notmatch '^/[^/\\]') { throw "接口路径要以单个 / 开头：$Path" }
    $uri = [Uri]($Client.base + $Path)
    if ($uri.Host -ne '127.0.0.1' -or "http://127.0.0.1:$($uri.Port)" -ne $Client.base) { throw "请求地址不是这台后端：$uri" }
    $Client.requests++
    if ($null -eq $Body) { $response = $Client.http.GetAsync($uri).GetAwaiter().GetResult() }
    else {
        $content = [System.Net.Http.StringContent]::new(($Body | ConvertTo-Json -Depth 10 -Compress), [Text.Encoding]::UTF8, 'application/json')
        $response = $Client.http.PostAsync($uri, $content).GetAwaiter().GetResult()
    }
    try { return [pscustomobject]@{ status = [int]$response.StatusCode; text = [string]$response.Content.ReadAsStringAsync().GetAwaiter().GetResult() } }
    finally { $response.Dispose() }
}

function Get-WebStackHealthSummary {
    # 健康接口里和「这台后端现在好不好、为什么报降级」有关的几格。只读。
    param([Parameter(Mandatory)]$Settings)
    $r = Invoke-WebStackApi -Settings $Settings -Path '/api/v1/health'
    if ($r.status -ne 200 -or -not $r.body) { return [ordered]@{ http = $r.status } }
    $b = $r.body
    $get = { param($o, $n) if ($null -ne $o -and $o.PSObject.Properties[$n]) { $o.$n } else { $null } }
    # 取一格列表：没有或是 null 时给空列表（调用处再包一层 @()，否则空列表会变成 $null、单个元素会变成标量）
    $list = { param($o, $n) $v = & $get $o $n; if ($null -ne $v) { $v | Where-Object { $null -ne $_ } } }
    $core = & $get $b 'core'; $closure = & $get $b 'mdb_closure'; $mirror = & $get $b 'mirror'
    return [ordered]@{
        http                = 200
        status              = [string](& $get $b 'status')
        version             = [string](& $get $b 'version')
        build_id            = [string](& $get $b 'build_id')
        # 启动时刻从原文里取：ConvertFrom-Json 会把它转成日期对象，毫秒以下和时区写法就丢了
        started_at          = $(if ([string]$r.text -match '"started_at"\s*:\s*"([^"]+)"') { $Matches[1] } else { '' })
        degraded_sections   = @(& $list $b 'degraded_sections')
        blocking_conditions = @(& $list $b 'blocking_conditions')
        failed_dbnums       = @(& $list $core 'failed_dbnums')
        stale_dbnums        = @(& $list $core 'stale_dbnums')
        unresolved          = @(& $list $closure 'unresolved' | ForEach-Object { [ordered]@{ code = [string]$_.code; dbnums = @($_.dbnums); reason = [string]$_.reason } })
        mirror              = [string](& $get $mirror 'status')
        queue_paused        = (& $get $b 'queue_paused')
        startup_autorun     = (& $get $b 'startup_autorun')
        data_incremental    = (& $get $b 'data_incremental')
        model_incremental   = (& $get $b 'model_incremental')
    }
}

function Get-WebStackActivity {
    <#
        后端手上还有没有活：队列里的行、任务表里没到终态的任务、水位没齐的库。只读。
        idle = 队列空、没暂停、没被哪个阶段挡着、任务都到终态了、盯着的库三水位齐平。mark 用来判断「这一阵有没有变」。
    #>
    param([Parameter(Mandatory)]$Settings)
    $queue = Invoke-WebStackApi -Settings $Settings -Path '/api/v1/queue'
    if ($queue.status -ne 200 -or -not $queue.body) { throw "读不到队列（HTTP $($queue.status)）" }
    $tasks = Invoke-WebStackApi -Settings $Settings -Path '/api/v1/tasks' -TimeoutSec 60
    if ($tasks.status -ne 200 -or -not $tasks.body) { throw "读不到任务表（HTTP $($tasks.status)）" }
    $rows = @($tasks.body.tasks | Where-Object { $null -ne $_ })
    $open = @($rows | Where-Object { $script:WebTaskOpenStates -contains [string]$_.state })
    $states = [ordered]@{}
    foreach ($g in ($rows | Group-Object { [string]$_.state } | Sort-Object Name)) { $states[$g.Name] = $g.Count }
    $kinds = [ordered]@{}
    foreach ($g in ($rows | Group-Object { [string]$_.kind } | Sort-Object Name)) { $kinds[$g.Name] = $g.Count }
    $levels = Get-WebStackLevels -Settings $Settings
    $behind = 0; $levelText = [Collections.Generic.List[string]]::new()
    foreach ($row in $levels) {
        if (-not $row.known -or -not $row.initialized -or $row.excluded -or [string]$row.applied -ne [string]$row.file -or [string]$row.model -ne [string]$row.file) { $behind++ }
        $levelText.Add("$($row.dbnum):$($row.file)/$($row.applied)/$($row.model)")
    }
    $queueRows = @($queue.body.rows | Where-Object { $null -ne $_ }).Count
    $paused = [bool]$queue.body.paused
    $blocked = [string]$queue.body.blocked_by_phase
    return [pscustomobject]@{
        idle        = ($queueRows -eq 0 -and -not $paused -and -not $blocked -and $open.Count -eq 0 -and $behind -eq 0)
        queue_rows  = $queueRows
        paused      = $paused
        blocked     = $blocked
        tasks       = $rows.Count
        open_tasks  = $open.Count
        task_states = $states
        task_kinds  = $kinds
        has_more    = [bool]$tasks.body.has_more
        behind      = $behind
        levels      = $levels
        mark        = "$($rows.Count)|$($levelText -join ',')"
    }
}

function Wait-WebStackIdle {
    # 等后端闲下来，并且连着 -StableSeconds 秒都闲着、任务数和水位都没再变。返回 idle、等了多少秒、最后一次看到的情况、没闲下来的原因。
    param([Parameter(Mandatory)]$Settings, [int]$TimeoutSec = 300, [int]$StableSeconds = 10, [int]$PollSec = 2)
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $mark = $null; $since = 0.0; $last = $null; $why = ''
    while ($true) {
        # 这一轮的情况每轮重记：早先几轮的「还有活」或连接报错，不带到后面的轮次里去
        $busy = ''; $failed = ''
        try {
            $last = Get-WebStackActivity -Settings $Settings
            if ($last.idle) {
                if ($last.mark -ne $mark) { $mark = $last.mark; $since = $clock.Elapsed.TotalSeconds }
                if (($clock.Elapsed.TotalSeconds - $since) -ge $StableSeconds) {
                    return [pscustomobject]@{ idle = $true; seconds = [math]::Round($clock.Elapsed.TotalSeconds, 1); activity = $last; why = '' }
                }
            }
            else {
                $mark = $null
                $busy = "队列 $($last.queue_rows) 行，没到终态的任务 $($last.open_tasks) 个，水位没齐的库 $($last.behind) 个$(if ($last.paused) { '，队列暂停着' })$(if ($last.blocked) { "，被 $($last.blocked) 挡着" })"
            }
        }
        catch { $mark = $null; $failed = $_.Exception.Message }
        if ($clock.Elapsed.TotalSeconds -ge $TimeoutSec) {
            $why = "等到时限（$TimeoutSec 秒）：" + $(if ($failed) { "最后一次看时出错——$failed" } elseif ($busy) { "最后一次看到$busy" } else { "闲着，但还没有连着闲够 $StableSeconds 秒" })
            break
        }
        Start-Sleep -Seconds $PollSec
    }
    return [pscustomobject]@{ idle = $false; seconds = [math]::Round($clock.Elapsed.TotalSeconds, 1); activity = $last; why = $why }
}

function ConvertFrom-WebTreeNode {
    # 树接口的一个节点（System.Text.Json 的元素）→ 走树用得着的几格 + 原文。
    param([Parameter(Mandatory)]$Node)
    $refno = ''; $noun = ''; $name = ''; $dbnum = 0; $children = 0
    foreach ($p in $Node.EnumerateObject()) {
        $kind = [string]$p.Value.ValueKind
        switch ($p.Name) {
            'refno' { if ($kind -eq 'String') { $refno = $p.Value.GetString() } }
            'noun' { if ($kind -eq 'String') { $noun = $p.Value.GetString() } }
            'name' { if ($kind -eq 'String') { $name = $p.Value.GetString() } }
            'dbnum' { if ($kind -eq 'Number') { $dbnum = $p.Value.GetInt32() } }
            'children_count' { if ($kind -eq 'Number') { $children = $p.Value.GetInt32() } }
        }
    }
    if ($refno -notmatch '^\d+_\d+$') { throw "树节点的 refno 不是「数字_数字」的写法：$refno" }
    return [pscustomobject]@{ refno = $refno; noun = $noun; name = $name; dbnum = $dbnum; children = $children; raw = $Node.GetRawText() }
}

function Get-BackendSnapshotDigest {
    # 一份快照的总校验和：三水位 + 每个根的树和记录的校验和。两份快照这个值相同就是逐项相同。
    param([Parameter(Mandatory)]$Snapshot)
    $lines = [Collections.Generic.List[string]]::new()
    foreach ($l in @($Snapshot.levels)) { $lines.Add("level $($l.dbnum) $($l.file) $($l.applied) $($l.model)") }
    foreach ($root in @($Snapshot.roots)) { $lines.Add("root $($root.refno) $($root.tree.sha256) $($root.records.sha256)") }
    return Get-WebTextSha256 ($lines -join "`n")
}

function Get-BackendSnapshot {
    <#
        后端现在答出来的三水位、模型树、模型记录。只读，只问这台隔离后端。
        范围：盯着的库里的根（WORLD 下的 SITE / APPLDW）；-RootPattern 给了就只取名字匹配的根。
        树：先根，再一层一层往下（/tree/children，只问有子节点的），同一父节点下按接口给的顺序。记录：/model/records 按根翻页取全。
        每个树节点、每条记录都留响应里的原文（用 System.Text.Json 切出来，不经 PowerShell 的 JSON 转换，免得它改数字和日期的写法），
        比较时逐项比原文。响应里随进程变的几格（snapshot_epoch、session_vector）不留。
    #>
    param([Parameter(Mandatory)]$Settings, [string]$RootPattern = '', [int]$PageSize = 2000, [int]$MaxRows = 400000)
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $watch = @($Settings.watch | ForEach-Object { [int]$_ })
    $levelRows = Get-WebStackLevels -Settings $Settings
    $levels = @(foreach ($row in $levelRows) { [ordered]@{ dbnum = $row.dbnum; file = $row.file; applied = $row.applied; model = $row.model; initialized = $row.initialized; model_verdict = $row.model_verdict } })
    # 记录响应里除了 items 之外要留的几格。total 不在其中：没翻完时它只是「至少有这么多」（后端每页只往后多读一页），只拿最后一页的和取到的条数对一下。
    $metaKeys = @('source', 'model_source', 'model_source_reason', 'durable', 'complete', 'incomplete_roots', 'durable_fallback_roots')
    $roots = [Collections.Generic.List[object]]::new()
    $nodesTotal = 0; $recordsTotal = 0
    $client = New-WebStackApiClient -Settings $Settings
    try {
        $r = Invoke-WebStackClient -Client $client -Path '/api/v1/tree/roots?nouns=SITE,APPLDW'
        if ($r.status -ne 200) { throw "读不到模型树的根（HTTP $($r.status)）" }
        $found = [Collections.Generic.List[object]]::new()
        $doc = [System.Text.Json.JsonDocument]::Parse($r.text)
        try {
            foreach ($node in $doc.RootElement.GetProperty('nodes').EnumerateArray()) {
                $info = ConvertFrom-WebTreeNode $node
                if ($watch -notcontains $info.dbnum) { continue }
                if ($RootPattern -and $info.name -notmatch $RootPattern) { continue }
                $found.Add($info)
            }
        }
        finally { $doc.Dispose() }

        foreach ($root in $found) {
            $rows = [Collections.Generic.List[string]]::new()
            $rows.Add($root.raw)
            $pending = [Collections.Generic.Queue[string]]::new()
            if ($root.children -gt 0) { $pending.Enqueue($root.refno) }
            while ($pending.Count) {
                $parent = $pending.Dequeue()
                $x = Invoke-WebStackClient -Client $client -Path "/api/v1/tree/children?refno=$($parent -replace '_', '/')"
                if ($x.status -ne 200) { throw "读不到 $parent 的子节点（HTTP $($x.status)）" }
                $doc = [System.Text.Json.JsonDocument]::Parse($x.text)
                try {
                    foreach ($node in $doc.RootElement.GetProperty('nodes').EnumerateArray()) {
                        $info = ConvertFrom-WebTreeNode $node
                        $rows.Add($info.raw)
                        if ($info.children -gt 0) { $pending.Enqueue($info.refno) }
                    }
                }
                finally { $doc.Dispose() }
                if ($rows.Count -gt $MaxRows) { throw "根 $($root.name) 下的节点超过 $MaxRows 个，不像一棵正常的树" }
            }

            $items = [Collections.Generic.List[string]]::new()
            $meta = [ordered]@{}; $problem = ''; $cursor = 0; $lastTotal = $null
            while ($true) {
                $x = Invoke-WebStackClient -Client $client -Path '/api/v1/model/records' -Body ([ordered]@{ generation_root = ($root.refno -replace '_', '/'); limit = $PageSize; cursor = $cursor })
                if ($x.status -ne 200) { $problem = "HTTP $($x.status)：$($x.text.Substring(0, [math]::Min(200, $x.text.Length)))"; break }
                $next = $null
                $doc = [System.Text.Json.JsonDocument]::Parse($x.text)
                try {
                    foreach ($p in $doc.RootElement.EnumerateObject()) {
                        if ($p.Name -eq 'items') { foreach ($item in $p.Value.EnumerateArray()) { $items.Add($item.GetRawText()) } }
                        elseif ($p.Name -eq 'next_cursor') { if ([string]$p.Value.ValueKind -eq 'Number') { $next = $p.Value.GetInt32() } }
                        elseif ($p.Name -eq 'total') { if ([string]$p.Value.ValueKind -eq 'Number') { $lastTotal = $p.Value.GetInt32() } }
                        elseif ($metaKeys -contains $p.Name -and -not $meta.Contains($p.Name)) { $meta[$p.Name] = $p.Value.GetRawText() }
                    }
                }
                finally { $doc.Dispose() }
                if ($null -eq $next) { break }
                if ($next -le $cursor) { $problem = '翻页的游标没有往前走'; break }
                $cursor = $next
                if ($items.Count -gt $MaxRows) { throw "根 $($root.name) 的记录超过 $MaxRows 条" }
            }
            if (-not $problem -and $null -ne $lastTotal -and $lastTotal -ne $items.Count) { $problem = "最后一页说一共 $lastTotal 条，取到 $($items.Count) 条" }
            $metaText = (@($metaKeys | Where-Object { $meta.Contains($_) } | ForEach-Object { "$_=$($meta[$_])" }) -join ';')
            $nodesTotal += $rows.Count; $recordsTotal += $items.Count
            $roots.Add([ordered]@{
                    refno   = $root.refno; name = $root.name; noun = $root.noun; dbnum = $root.dbnum
                    tree    = [ordered]@{ nodes = $rows.Count; sha256 = (Get-WebTextSha256 ($rows -join "`n")); rows = $rows.ToArray() }
                    records = [ordered]@{ count = $items.Count; meta = $metaText; problem = $problem; sha256 = (Get-WebTextSha256 ($metaText + "`n" + $problem + "`n" + ($items -join "`n"))); rows = $items.ToArray() }
                })
        }
    }
    finally { $client.http.Dispose() }
    $snapshot = [ordered]@{
        kind         = 'backend-snapshot'
        taken        = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss.fff')
        dbnums       = $watch
        root_pattern = $RootPattern
        levels       = $levels
        totals       = [ordered]@{ roots = $roots.Count; nodes = $nodesTotal; records = $recordsTotal; requests = $client.requests }
        seconds      = [math]::Round($clock.Elapsed.TotalSeconds, 2)
        sha256       = ''
        roots        = $roots.ToArray()
    }
    $snapshot.sha256 = Get-BackendSnapshotDigest $snapshot
    return [pscustomobject]$snapshot
}

function Compare-BackendSnapshot {
    <#
        两份快照逐项比：三水位、根的名单、每个根的树节点（按 refno 对，原文比）、每个根的记录（按 refno 对，原文比）和记录响应的几格说明。
        返回 same、不同的地方一共几处、前 -MaxDiffs 处的说明。-Before / -After 可以是刚取的，也可以是从文件读回来的。
    #>
    param([Parameter(Mandatory)]$Before, [Parameter(Mandatory)]$After, [int]$MaxDiffs = 30)
    $diffs = [Collections.Generic.List[string]]::new()
    $short = { param([string]$t) if ($t.Length -gt 320) { $t.Substring(0, 320) + '…' } else { $t } }
    $label = {
        param([string]$raw)
        $parts = @(
            $(if ($raw -match '"noun":"([^"]*)"') { $Matches[1] })
            $(if ($raw -match '"generic":"([^"]*)"') { $Matches[1] })
            $(if ($raw -match '"name":"((?:[^"\\]|\\.)*)"') { $Matches[1] })
        ) | Where-Object { $_ }
        $parts -join ' '
    }
    $index = {
        param($rows)
        $map = [Collections.Specialized.OrderedDictionary]::new([StringComparer]::Ordinal)
        $i = 0
        foreach ($raw in @($rows)) {
            $key = if ([string]$raw -match '^\{"refno":"([^"]+)"') { $Matches[1] } else { "#$i" }
            if ($map.Contains($key)) { $key = "$key#$i" }
            $map[$key] = [string]$raw; $i++
        }
        , $map
    }
    $rowsDiff = {
        param([string]$what, $before, $after)
        $b = & $index $before; $a = & $index $after
        $found = 0
        foreach ($k in @($b.Keys)) {
            if (-not $a.Contains($k)) { $diffs.Add("$what：少了 $k（$(& $label $b[$k])）"); $found++ }
            elseif ($a[$k] -cne $b[$k]) { $diffs.Add("$what：$k（$(& $label $b[$k])）变了：原来 $(& $short $b[$k]) → 现在 $(& $short $a[$k])"); $found++ }
        }
        foreach ($k in @($a.Keys)) { if (-not $b.Contains($k)) { $diffs.Add("$what：多了 $k（$(& $label $a[$k])）"); $found++ } }
        if (-not $found -and ((@($b.Keys) -join ',') -cne (@($a.Keys) -join ','))) { $diffs.Add("$what：成员相同，顺序不同") }
    }

    foreach ($b in @($Before.levels)) {
        $a = @($After.levels) | Where-Object { [string]$_.dbnum -eq [string]$b.dbnum } | Select-Object -First 1
        if (-not $a) { $diffs.Add("水位：库 $($b.dbnum) 现在没有"); continue }
        foreach ($k in 'file', 'applied', 'model') {
            if ([string]$a.$k -ne [string]$b.$k) { $diffs.Add("水位：库 $($b.dbnum) 的 $k 原来 $($b.$k)，现在 $($a.$k)") }
        }
    }
    $beforeRoots = @($Before.roots); $afterRoots = @($After.roots)
    foreach ($b in $beforeRoots) {
        $a = $afterRoots | Where-Object { [string]$_.refno -eq [string]$b.refno } | Select-Object -First 1
        if (-not $a) { $diffs.Add("根：少了 $($b.refno)（$($b.name)）"); continue }
        if ([string]$a.tree.sha256 -ne [string]$b.tree.sha256) { & $rowsDiff "树 $($b.name)" $b.tree.rows $a.tree.rows }
        if ([string]$a.records.sha256 -ne [string]$b.records.sha256) {
            if ([string]$a.records.meta -cne [string]$b.records.meta) { $diffs.Add("记录 $($b.name)：响应的说明原来 $($b.records.meta)，现在 $($a.records.meta)") }
            if ([string]$a.records.problem -cne [string]$b.records.problem) { $diffs.Add("记录 $($b.name)：原来「$($b.records.problem)」，现在「$($a.records.problem)」") }
            & $rowsDiff "记录 $($b.name)" $b.records.rows $a.records.rows
        }
    }
    foreach ($a in $afterRoots) {
        if (-not ($beforeRoots | Where-Object { [string]$_.refno -eq [string]$a.refno })) { $diffs.Add("根：多了 $($a.refno)（$($a.name)）") }
    }
    if (-not $diffs.Count -and ((@($beforeRoots | ForEach-Object { $_.refno }) -join ',') -ne (@($afterRoots | ForEach-Object { $_.refno }) -join ','))) { $diffs.Add('根：成员相同，顺序不同') }
    if (-not $diffs.Count -and [string]$Before.sha256 -ne [string]$After.sha256) { $diffs.Add('总校验和不同，但逐项没找出差别（快照文件可能被改过）') }
    return [pscustomobject]@{ same = ($diffs.Count -eq 0); diff_count = $diffs.Count; diffs = @($diffs | Select-Object -First $MaxDiffs) }
}

function Save-BackendStart {
    <#
        把运行目录里的数据留成后端起点数据。要求两台进程都停了、端口空了；-Snapshot 是停之前取的，-Identity 来自 Get-BackendStartIdentity。
        逐个文件：查里面有没有数据库口令的明文（有就整个不留）→ 拷到 .baseline\backend.new → 重算校验和和原文件对。
        全部做完再换名成 .baseline\backend（原来有的先挪成 backend.old，换好后删掉）；中途出错就把 backend.new 删掉，原来的不动。
    #>
    param(
        [Parameter(Mandatory)]$Settings, [Parameter(Mandatory)]$Cfg, [Parameter(Mandatory)]$Copy,
        [Parameter(Mandatory)]$Identity, [Parameter(Mandatory)]$Snapshot, $Init = $null, [string]$Note = ''
    )
    Assert-WebStackRunDir -Settings $Settings -Cfg $Cfg
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $paths = Get-BackendStartPaths -CopyRoot $Copy.root
    $run = $Settings.run_dir.TrimEnd('\')
    $utf8 = [Text.UTF8Encoding]::new($false)
    $latin = [Text.Encoding]::GetEncoding(28591)
    $secret = if (Test-Path -LiteralPath $Settings.secret_file -PathType Leaf) { ([IO.File]::ReadAllText($Settings.secret_file)).Trim() } else { '' }
    foreach ($dir in $paths.staging, $paths.retired) { if (Test-Path -LiteralPath $dir) { Remove-Item -LiteralPath $dir -Recurse -Force } }
    $stageData = Join-Path $paths.staging 'data'
    $lines = [Collections.Generic.List[string]]::new()
    $top = [Collections.Generic.List[object]]::new()
    $count = 0; $bytes = [long]0
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        New-Item -ItemType Directory -Force -Path $stageData | Out-Null
        $made = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        foreach ($item in (Get-ChildItem -LiteralPath $run -Force | Sort-Object Name)) {
            if ((Get-WebStackRunItemKind $item.Name) -ne 'data') { continue }
            $files = if ($item.PSIsContainer) { @(Get-ChildItem -LiteralPath $item.FullName -Recurse -File -Force) } else { @($item) }
            $topBytes = [long]0
            foreach ($file in $files) {
                $rel = $file.FullName.Substring($run.Length + 1)
                if ($file.Name -match '^(db\.secret|DbOption\.toml)$') { throw "数据里有不该带走的文件：$rel" }
                $content = [IO.File]::ReadAllBytes($file.FullName)
                if ($secret -and $latin.GetString($content).IndexOf($secret, [StringComparison]::Ordinal) -ge 0) { throw "数据文件里有数据库口令的明文，不留：$rel" }
                $target = Join-Path $stageData $rel
                $dir = Split-Path -Parent $target
                if ($made.Add($dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
                [IO.File]::Copy($file.FullName, $target, $false)
                $hash = ([BitConverter]::ToString($sha.ComputeHash($content)) -replace '-', '').ToLowerInvariant()
                if ((Get-WebFileSha256Fast $sha $target) -ne $hash) { throw "拷过去的文件和原来的不一样：$rel" }
                $path = $rel -replace '\\', '/'
                $pathJson = if ($path -match '^[A-Za-z0-9._/ -]+$') { "`"$path`"" } else { $path | ConvertTo-Json }
                $lines.Add("{`"path`":$pathJson,`"bytes`":$($content.LongLength),`"sha256`":`"$hash`"}")
                $count++; $bytes += $content.LongLength; $topBytes += $content.LongLength
            }
            $top.Add([ordered]@{ name = $item.Name; files = $files.Count; bytes = $topBytes })
        }
        if (-not $count) { throw '运行目录里没有数据可留（后端还没初始化过？）' }
        $manifestFile = Join-Path $paths.staging 'data-manifest.json'
        $manifestText = "{`"kind`":`"backend-start-data`",`"files`":$count,`"bytes`":$bytes,`"entries`":[`n" + ($lines -join ",`n") + "`n]}`n"
        [IO.File]::WriteAllText($manifestFile, $manifestText, $utf8)
        $snapshotFile = Join-Path $paths.staging 'snapshot.json'
        [IO.File]::WriteAllText($snapshotFile, (($Snapshot | ConvertTo-Json -Depth 8 -Compress) + "`n"), $utf8)
        $descriptor = [ordered]@{
            kind        = 'backend-start'
            taken       = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss')
            copy        = $Copy.key
            note        = $Note
            identity    = $Identity
            levels      = @(foreach ($l in @($Snapshot.levels)) { [ordered]@{ dbnum = $l.dbnum; file = $l.file; applied = $l.applied; model = $l.model } })
            data        = [ordered]@{ files = $count; bytes = $bytes; manifest_file = 'data-manifest.json'; manifest_sha256 = (Get-WebStackFileSha256 $manifestFile); top = $top.ToArray() }
            snapshot    = [ordered]@{
                file = 'snapshot.json'; sha256 = (Get-WebStackFileSha256 $snapshotFile); bytes = (Get-Item -LiteralPath $snapshotFile).Length; content_sha256 = [string]$Snapshot.sha256
                root_pattern = [string]$Snapshot.root_pattern; roots = $Snapshot.totals.roots; nodes = $Snapshot.totals.nodes; records = $Snapshot.totals.records
                requests = $Snapshot.totals.requests; seconds = $Snapshot.seconds
            }
            init        = $Init
            how_to_use  = "scripts/e3d/increment_suite/web/Reset-StartPackage.ps1 -Copy $($Copy.key) -Start（停后端 → 副本还原到起点 → 放回这份数据 → 起后端 → 核对三水位和快照）"
            how_to_redo = "scripts/e3d/increment_suite/web/Initialize-StartPackage.ps1 -Copy $($Copy.key) -BackendOnly（副本在起点时让后端从头初始化，重新留一份）"
        }
        [IO.File]::WriteAllText((Join-Path $paths.staging 'backend-start.json'), (($descriptor | ConvertTo-Json -Depth 8) + "`n"), $utf8)
        if (Test-Path -LiteralPath $paths.dir) { [IO.Directory]::Move($paths.dir, $paths.retired) }
        [IO.Directory]::Move($paths.staging, $paths.dir)
        if (Test-Path -LiteralPath $paths.retired) { Remove-Item -LiteralPath $paths.retired -Recurse -Force }
    }
    catch {
        if (Test-Path -LiteralPath $paths.staging) { Remove-Item -LiteralPath $paths.staging -Recurse -Force -ErrorAction SilentlyContinue }
        if ((Test-Path -LiteralPath $paths.retired) -and -not (Test-Path -LiteralPath $paths.dir)) { [IO.Directory]::Move($paths.retired, $paths.dir) }
        throw
    }
    finally { $sha.Dispose(); $secret = $null }
    $whole = Get-ChildItem -LiteralPath $paths.dir -Recurse -File -Force | Measure-Object Length -Sum
    Add-WebStackLog $Settings "留后端起点数据：$count 个文件 $([math]::Round($bytes / 1MB, 1)) MB → $($paths.dir)"
    return [pscustomobject]@{
        dir = $paths.dir; files = $count; bytes = $bytes; top = $top.ToArray(); seconds = [math]::Round($clock.Elapsed.TotalSeconds, 1)
        dir_files = [int]$whole.Count; dir_bytes = [long]$whole.Sum; descriptor = $descriptor
    }
}

function Read-BackendStart {
    # 读后端起点数据的描述、清单、快照。还没留过返回 $null；留了但缺文件、或清单 / 快照的校验和和描述里记的对不上，抛错。
    param([Parameter(Mandatory)][string]$CopyRoot)
    $paths = Get-BackendStartPaths -CopyRoot $CopyRoot
    if (-not (Test-Path -LiteralPath $paths.descriptor -PathType Leaf)) { return $null }
    $descriptor = Get-Content -LiteralPath $paths.descriptor -Raw -Encoding UTF8 | ConvertFrom-Json -Depth 30
    if ([string]$descriptor.kind -ne 'backend-start') { throw "后端起点数据的描述文件不对：$($paths.descriptor)" }
    foreach ($need in $paths.manifest, $paths.snapshot) { if (-not (Test-Path -LiteralPath $need -PathType Leaf)) { throw "后端起点数据缺文件：$need" } }
    if (-not (Test-Path -LiteralPath $paths.data -PathType Container)) { throw "后端起点数据缺数据目录：$($paths.data)" }
    if ((Get-WebStackFileSha256 $paths.manifest) -ne [string]$descriptor.data.manifest_sha256) { throw '后端起点数据的清单和描述里记的校验和对不上' }
    if ((Get-WebStackFileSha256 $paths.snapshot) -ne [string]$descriptor.snapshot.sha256) { throw '后端起点数据的快照和描述里记的校验和对不上' }
    $manifest = Get-Content -LiteralPath $paths.manifest -Raw -Encoding UTF8 | ConvertFrom-Json -Depth 10
    $snapshot = Get-Content -LiteralPath $paths.snapshot -Raw -Encoding UTF8 | ConvertFrom-Json -Depth 30
    return [pscustomobject]@{ paths = $paths; descriptor = $descriptor; manifest = $manifest; snapshot = $snapshot }
}

function Test-BackendStart {
    <#
        这份后端起点数据现在能不能用。只看不动。
          还没留 / 留的东西不全或对不上；
          绑着的东西变了（后端程序、程序的来源记录、运行配置、口令文件、盯着的库、副本的起点）→ 不用旧数据，提示重新留；
          数据文件和清单不一致（-Verify full 逐个重算校验和；stat 只看个数和大小）。
        返回 ok、problems（code + text）、读到的起点数据、现在的身份和启动前检查结果。
    #>
    param(
        [Parameter(Mandatory)]$Settings, [Parameter(Mandatory)]$Cfg, [Parameter(Mandatory)]$Copy, [Parameter(Mandatory)]$Start,
        [ValidateSet('full', 'stat')][string]$Verify = 'full'
    )
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $problems = [Collections.Generic.List[object]]::new()
    $add = { param($code, $text) $problems.Add([ordered]@{ code = $code; text = $text }) }
    $redo = "要重新留：Initialize-StartPackage.ps1 -Copy $($Copy.key) -BackendOnly"
    $done = { [pscustomobject]@{ ok = ($problems.Count -eq 0); problems = $problems.ToArray(); backend_start = $bs; identity = $is; check = $check; verify = $Verify; seconds = [math]::Round($clock.Elapsed.TotalSeconds, 1) } }
    $bs = $null; $is = $null; $check = $null
    try { $bs = Read-BackendStart -CopyRoot $Copy.root }
    catch { & $add 'backend-start-broken' "$($_.Exception.Message)。$redo"; return (& $done) }
    if (-not $bs) { & $add 'no-backend-start' "还没有留后端起点数据。先跑：Initialize-StartPackage.ps1 -Copy $($Copy.key) -BackendOnly"; return (& $done) }
    $now = Get-BackendStartIdentity -Settings $Settings -Cfg $Cfg -Copy $Copy -Start $Start
    $is = $now.identity; $check = $now.check
    if (-not $check.ok) { & $add 'preflight' "后端启动前检查没过：$((@($check.problems | ForEach-Object { $_.text })) -join '；')" }
    $was = $bs.descriptor.identity
    $cut = { param([string]$h) if ($h.Length -gt 12) { $h.Substring(0, 12) + '…' } else { $h } }
    if ([string]$was.backend_sha256 -ne [string]$is.backend_sha256) {
        & $add 'program-changed' "后端程序和留起点数据时不是同一个（留的时候 $($was.backend_version)，校验和 $(& $cut ([string]$was.backend_sha256))；现在 $($is.backend_version)，校验和 $(& $cut ([string]$is.backend_sha256))），不用旧数据。$redo"
    }
    elseif ([string]$was.programs_record_sha256 -ne [string]$is.programs_record_sha256) {
        & $add 'program-changed' "程序的来源记录和留起点数据时不同（数据库程序或包里别的文件换过），不用旧数据。$redo"
    }
    if ([string]$was.secret_print -ne [string]$is.secret_print) { & $add 'secret-changed' "数据库的口令文件和留起点数据时不是同一个（库是带着那个口令建的，换了就连不上），不用旧数据。$redo" }
    if ([string]$was.config_sha256 -ne [string]$is.config_sha256) { & $add 'config-changed' "运行配置和留起点数据时不同（仓根配置或改写的键变了），不用旧数据。$redo" }
    if ((@($was.watch) -join ',') -ne (@($is.watch) -join ',')) { & $add 'watch-changed' "盯着的库和留起点数据时不同（留的时候 $(@($was.watch) -join '、')，现在 $(@($is.watch) -join '、')），不用旧数据。$redo" }
    if ([string]$was.copy_manifest_sha256 -ne [string]$is.copy_manifest_sha256) { & $add 'copy-start-changed' "副本的起点和留后端起点数据时不是同一个（起点重新定过），不用旧数据。$redo" }

    # 数据文件和清单
    $data = $bs.paths.data.TrimEnd('\')
    $actual = @{}
    foreach ($file in Get-ChildItem -LiteralPath $data -Recurse -File -Force) { $actual[($file.FullName.Substring($data.Length + 1) -replace '\\', '/')] = $file }
    $bad = [Collections.Generic.List[string]]::new()
    $entries = @($bs.manifest.entries)
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        foreach ($entry in $entries) {
            $path = [string]$entry.path
            if (-not $actual.ContainsKey($path)) { $bad.Add("少了 $path"); continue }
            $file = $actual[$path]; $actual.Remove($path)
            if ($file.Length -ne [long]$entry.bytes) { $bad.Add("大小变了 $path"); continue }
            if ($Verify -eq 'full' -and (Get-WebFileSha256Fast $sha $file.FullName) -ne [string]$entry.sha256) { $bad.Add("内容变了 $path") }
        }
    }
    finally { $sha.Dispose() }
    foreach ($path in $actual.Keys) { $bad.Add("多了 $path") }
    if ($entries.Count -ne [int]$bs.manifest.files) { $bad.Add("清单里记的个数（$($bs.manifest.files)）和条目数（$($entries.Count)）不一致") }
    if ($bad.Count) { & $add 'data-changed' "后端起点数据的文件和清单不一致（$($bad.Count) 处：$((@($bad | Select-Object -First 5)) -join '；')），不用。$redo" }
    return (& $done)
}

function Restore-BackendStart {
    <#
        把后端起点数据放回运行目录：先清掉运行目录里的数据和锁（keep 一类不动），再按清单逐个文件拷回来，核对个数和大小。
        要求两台进程都停了（Clear-WebStackRunData 会查）。清单里的路径只许落在运行目录里的「数据」一类下面，别的一律拒绝。
        内容的校验和由 Test-BackendStart -Verify full 在动手之前核过，这里不再重算。
    #>
    param([Parameter(Mandatory)]$Settings, [Parameter(Mandatory)]$Cfg, [Parameter(Mandatory)]$BackendStart)
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $entries = @($BackendStart.manifest.entries)
    foreach ($entry in $entries) {
        $path = [string]$entry.path
        if ($path -notmatch '^[^/\\:]' -or $path -match '[:\\]' -or @($path -split '/' | Where-Object { $_ -in '', '.', '..' }).Count) { throw "后端起点数据的清单里有不对的路径：$path" }
        if ((Get-WebStackRunItemKind (($path -split '/')[0])) -ne 'data') { throw "后端起点数据的清单里有不该放回的文件：$path" }
    }
    $cleared = Clear-WebStackRunData -Settings $Settings -Cfg $Cfg
    $run = $Settings.run_dir.TrimEnd('\')
    $data = $BackendStart.paths.data.TrimEnd('\')
    $made = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $bytes = [long]0
    foreach ($entry in $entries) {
        $rel = ([string]$entry.path) -replace '/', '\'
        $target = Join-Path $run $rel
        $dir = Split-Path -Parent $target
        if ($dir -ne $run -and $made.Add($dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
        [IO.File]::Copy((Join-Path $data $rel), $target, $false)
        $bytes += [long]$entry.bytes
    }
    $bad = 0
    foreach ($entry in $entries) {
        $info = [IO.FileInfo]::new((Join-Path $run (([string]$entry.path) -replace '/', '\')))
        if (-not $info.Exists -or $info.Length -ne [long]$entry.bytes) { $bad++ }
    }
    if ($bad) { throw "放回后端起点数据之后有 $bad 个文件不在或大小不对" }
    Add-WebStackLog $Settings "放回后端起点数据：$($entries.Count) 个文件 $([math]::Round($bytes / 1MB, 1)) MB（留于 $($BackendStart.descriptor.taken)）"
    return [pscustomobject]@{ cleared = $cleared; files = $entries.Count; bytes = $bytes; seconds = [math]::Round($clock.Elapsed.TotalSeconds, 1) }
}

function Format-WebStackLevels {
    # 三水位写成一行：8000：文件 1171 / 数据 1171 / 模型 1171；7998：……
    param($Levels)
    if (-not $Levels) { return '（读不到）' }
    return (@(foreach ($row in $Levels) {
                if ($row.PSObject.Properties['known'] -and -not $row.known) { "$($row.dbnum)：后端还不认识" }
                elseif ($row -is [Collections.IDictionary] -and $row.Contains('known') -and -not $row.known) { "$($row.dbnum)：后端还不认识" }
                else { "$($row.dbnum)：文件 $($row.file) / 数据 $($row.applied) / 模型 $($row.model)" }
            }) -join '；')
}

function Initialize-BackendStart {
    <#
        从头留一份后端起点数据。前提（调用方保证）：副本就在起点，没有 E3D 会话。
        停掉还开着的后端 → 清运行目录里的数据 → 起（后端从头初始化）→ 等三水位齐平 → 等它闲下来 → 取快照（连取两次，得一样）→
        停 → 把运行目录里的数据留进 <副本>\.baseline\backend\。做完后端是停着的。
        返回 ok、why、各段用时、留下的东西。中途任何一步不成，后端停掉，原来留的起点数据（如果有）不动。
    #>
    param(
        [Parameter(Mandatory)]$Settings, [Parameter(Mandatory)]$Cfg, [Parameter(Mandatory)]$Copy, [Parameter(Mandatory)]$Start,
        [string]$Note = '', [string]$RootPattern = '', [int]$ReadyTimeoutSec = 900, [int]$IdleTimeoutSec = 300
    )
    $total = [Diagnostics.Stopwatch]::StartNew()
    $out = [ordered]@{ ok = $false; why = ''; steps = [ordered]@{}; init = $null; saved = $null; preflight = $null }
    $fail = { param([string]$why) $out.why = $why; $out.steps.total_s = [math]::Round($total.Elapsed.TotalSeconds, 1); [pscustomobject]$out }
    $state = Get-WebStackState -Settings $Settings
    if ($state.server.ours -or $state.database.ours) {
        $stop = Stop-WebStack -Settings $Settings
        Write-Host "  先停掉还开着的后端：$($stop.stopped -join '、')"
    }
    foreach ($port in $Settings.api_port, $Settings.db_port) {
        if (@(Get-WebStackListeners $port).Count) { return (& $fail "端口 $port 还有进程在听（不是这套脚本起的，没动它）") }
    }
    $before = Get-BackendStartIdentity -Settings $Settings -Cfg $Cfg -Copy $Copy -Start $Start
    $out.preflight = [ordered]@{ ok = $before.check.ok; problems = @($before.check.problems) }
    if (-not $before.check.ok) { return (& $fail "后端启动前检查没过：$((@($before.check.problems | ForEach-Object { $_.text })) -join '；')") }

    $cleared = Clear-WebStackRunData -Settings $Settings -Cfg $Cfg
    Write-Host "  清掉运行目录里上次的数据：$($cleared.files) 个文件 $([math]::Round($cleared.bytes / 1MB, 1)) MB"
    $clock = [Diagnostics.Stopwatch]::StartNew()
    # 从这里到下面明写的那一次停之间，哪一步抛了错都先把后端停掉再报（函数说明里写的：中途任何一步不成，后端停掉）
    try {
        $started = Start-WebStack -Settings $Settings -Cfg $Cfg -Copy $Copy
        if (-not $started.started) { return (& $fail "后端起不来：$($started.reason)") }
        $out.steps.launch_s = [math]::Round($clock.Elapsed.TotalSeconds, 1)
        Write-Host "  起了：数据库进程 $($started.record.database.pid)，后端进程 $($started.record.server.pid)（从头初始化）"
        $ready = Wait-WebStackReady -Settings $Settings -Level model -TimeoutSec $ReadyTimeoutSec -PollSec 1
        $out.steps.api_s = $(if ($null -ne $ready.api_at) { [math]::Round($out.steps.launch_s + $ready.api_at, 1) } else { $null })
        $out.steps.ready_s = [math]::Round($clock.Elapsed.TotalSeconds, 1)
        if (-not $ready.ready) { $null = Stop-WebStack -Settings $Settings; return (& $fail "后端没有就绪（等了 $($ready.seconds) 秒）：$($ready.why)；已停掉") }
        Write-Host "  第 $($out.steps.ready_s) 秒三水位齐平：$(Format-WebStackLevels $ready.levels)"
        $idle = Wait-WebStackIdle -Settings $Settings -TimeoutSec $IdleTimeoutSec -StableSeconds 10
        $out.steps.idle_s = [math]::Round($clock.Elapsed.TotalSeconds, 1)
        if (-not $idle.idle) { $null = Stop-WebStack -Settings $Settings; return (& $fail "后端一直没闲下来（等了 $($idle.seconds) 秒）：$($idle.why)；已停掉") }
        Write-Host "  闲下来了：任务 $($idle.activity.tasks) 个都到终态（$((@($idle.activity.task_states.GetEnumerator() | ForEach-Object { "$($_.Key) $($_.Value)" })) -join '，')），队列空"
        $health = Get-WebStackHealthSummary -Settings $Settings
        $snapshot = Get-BackendSnapshot -Settings $Settings -RootPattern $RootPattern
        $again = Get-BackendSnapshot -Settings $Settings -RootPattern $RootPattern
        $repeat = Compare-BackendSnapshot -Before $snapshot -After $again
        $out.steps.snapshot_s = $snapshot.seconds
        if (-not $repeat.same) { $null = Stop-WebStack -Settings $Settings; return (& $fail "后端连着答两次不一样，快照定不下来（$($repeat.diff_count) 处）：$((@($repeat.diffs | Select-Object -First 3)) -join '；')；已停掉") }
        # 不完整的快照不留：一个根都没有、有根的记录没取全、或后端自己说模型记录还不完整
        $troubled = @($snapshot.roots | Where-Object { $_.records.problem -or [string]$_.records.meta -match '(^|;)complete=false' })
        if (-not $snapshot.totals.roots -or $troubled.Count) {
            $null = Stop-WebStack -Settings $Settings
            if (-not $snapshot.totals.roots) { return (& $fail "盯着的库（$(@($Settings.watch) -join '、')）里一个根都没读到，快照是空的；已停掉") }
            return (& $fail "有 $($troubled.Count) 个根的模型记录不完整：$((@($troubled | Select-Object -First 3 | ForEach-Object { "$($_.name)（$(if ($_.records.problem) { $_.records.problem } else { '后端说 complete=false' })）" })) -join '；')；已停掉")
        }
        Write-Host "  快照：$($snapshot.totals.roots) 个根，树节点 $($snapshot.totals.nodes) 个，记录 $($snapshot.totals.records) 条（$($snapshot.totals.requests) 个请求，$($snapshot.seconds) 秒；连取两次一样）"
    }
    catch {
        # 上面哪一步抛了错（读不到模型树的根、请求发不出去、节点数超限……）：先把后端停掉再报，原来留的起点数据不动
        $message = $_.Exception.Message
        $halt = $null
        try { $halt = Stop-WebStack -Settings $Settings } catch { }
        return (& $fail "留后端起点数据的中途出错：$message；$(if ($halt -and $halt.ports_free) { '后端没有留着（端口已空）' } else { '后端没停干净，用 Reset-StartPackage.ps1 -Stop 再停一次' })")
    }
    $stop = Stop-WebStack -Settings $Settings
    if (-not $stop.ports_free) { return (& $fail '后端停不干净（端口还有进程在听），没留') }
    $after = Get-BackendStartIdentity -Settings $Settings -Cfg $Cfg -Copy $Copy -Start $Start
    $out.init = [ordered]@{
        from_scratch = $true
        launch_s     = $out.steps.launch_s; api_s = $out.steps.api_s; ready_s = $out.steps.ready_s; idle_s = $out.steps.idle_s
        tasks        = $idle.activity.tasks; task_states = $idle.activity.task_states; task_kinds = $idle.activity.task_kinds
        health       = $health
        cleared      = [ordered]@{ files = $cleared.files; bytes = $cleared.bytes }
    }
    try { $saved = Save-BackendStart -Settings $Settings -Cfg $Cfg -Copy $Copy -Identity $after.identity -Snapshot $snapshot -Init $out.init -Note $Note }
    catch { return (& $fail "没留成：$($_.Exception.Message)") }
    $out.steps.save_s = $saved.seconds
    $out.saved = [ordered]@{ dir = $saved.dir; files = $saved.files; bytes = $saved.bytes; top = $saved.top; dir_files = $saved.dir_files; dir_bytes = $saved.dir_bytes; levels = $saved.descriptor.levels; snapshot = $saved.descriptor.snapshot; identity = $saved.descriptor.identity }
    $out.ok = $true
    $out.steps.total_s = [math]::Round($total.Elapsed.TotalSeconds, 1)
    return [pscustomobject]$out
}

function Start-WebStackFromStart {
    <#
        放回后端起点数据并起后端，等就绪，核对三水位和快照。前提（调用方保证）：两台进程已停、副本已在起点、Test-BackendStart 已过。
        -WatchPollSecs 大于 0：后端自己跟库文件的间隔拉到这么多秒并关掉周期对账（「不自动跟库」的起法）。
        返回 ok、why、各段用时、三水位、和留存时不同的地方。核对不过时后端留着不停（方便查），由调用方决定。
    #>
    param(
        [Parameter(Mandatory)]$Settings, [Parameter(Mandatory)]$Cfg, [Parameter(Mandatory)]$Copy, [Parameter(Mandatory)]$BackendStart,
        [int]$WatchPollSecs = 0, [int]$ReadyTimeoutSec = 300, [int]$IdleTimeoutSec = 120
    )
    $total = [Diagnostics.Stopwatch]::StartNew()
    $out = [ordered]@{ ok = $false; why = ''; steps = [ordered]@{}; poll_secs = $WatchPollSecs; pids = $null; levels = @(); diff_count = 0; diffs = @(); snapshot = $null; activity = $null }
    $done = { $out.steps.total_s = [math]::Round($total.Elapsed.TotalSeconds, 1); [pscustomobject]$out }
    try { $restore = Restore-BackendStart -Settings $Settings -Cfg $Cfg -BackendStart $BackendStart }
    catch { $out.why = "放回后端起点数据没成：$($_.Exception.Message)"; return (& $done) }
    $out.steps.restore_s = $restore.seconds
    $out.restored = [ordered]@{ files = $restore.files; bytes = $restore.bytes; cleared_files = $restore.cleared.files; cleared_bytes = $restore.cleared.bytes }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $started = Start-WebStack -Settings $Settings -Cfg $Cfg -Copy $Copy -WatchPollSecs $WatchPollSecs
    if (-not $started.started) { $out.why = "后端起不来：$($started.reason)"; return (& $done) }
    $out.steps.launch_s = [math]::Round($clock.Elapsed.TotalSeconds, 1)
    $out.pids = [ordered]@{ server = $started.record.server.pid; database = $started.record.database.pid }
    $ready = Wait-WebStackReady -Settings $Settings -Level model -TimeoutSec $ReadyTimeoutSec -PollSec 1
    $out.steps.api_s = $(if ($null -ne $ready.api_at) { [math]::Round($out.steps.launch_s + $ready.api_at, 1) } else { $null })
    $out.steps.ready_s = [math]::Round($clock.Elapsed.TotalSeconds, 1)
    $out.levels = @($ready.levels)
    if (-not $ready.ready) { $out.why = "后端没有就绪（等了 $($ready.seconds) 秒）：$($ready.why)"; return (& $done) }
    $idle = Wait-WebStackIdle -Settings $Settings -TimeoutSec $IdleTimeoutSec -StableSeconds 2 -PollSec 1
    $out.steps.idle_s = [math]::Round($clock.Elapsed.TotalSeconds, 1)
    if ($idle.activity) { $out.activity = [ordered]@{ tasks = $idle.activity.tasks; open_tasks = $idle.activity.open_tasks; task_states = $idle.activity.task_states; queue_rows = $idle.activity.queue_rows } }
    if (-not $idle.idle) { $out.why = "后端起来后一直没闲下来（等了 $($idle.seconds) 秒）：$($idle.why)"; return (& $done) }
    $snapshot = Get-BackendSnapshot -Settings $Settings -RootPattern ([string]$BackendStart.snapshot.root_pattern)
    $out.steps.snapshot_s = $snapshot.seconds
    $out.levels = @($snapshot.levels)
    $out.snapshot = [ordered]@{ sha256 = $snapshot.sha256; start_sha256 = [string]$BackendStart.snapshot.sha256; roots = $snapshot.totals.roots; nodes = $snapshot.totals.nodes; records = $snapshot.totals.records; requests = $snapshot.totals.requests }
    $cmp = Compare-BackendSnapshot -Before $BackendStart.snapshot -After $snapshot
    $out.diff_count = $cmp.diff_count; $out.diffs = @($cmp.diffs)
    if (-not $cmp.same) { $out.why = "后端起来后和留存时的快照不一样（$($cmp.diff_count) 处）"; return (& $done) }
    $out.ok = $true
    return (& $done)
}
