#requires -Version 7
<#
.SYNOPSIS
    隔离后端的公共函数（只供 web/ 下的脚本点源引用，自己不做任何事）：
    读本机配置的 web 段、从仓根配置派生运行配置、启动前逐项检查、起、停、等就绪、读三个水位、看两台进程连到了哪。

    隔离后端 = 一台一次性的数据库 + 一台只盯私有副本的后端。程序是发布包里现成程序的副本（<工作区>\backend\bin 和 pkg，
    来源和校验值记在 backend\SOURCE.json），运行目录、库目录、日志、临时文件全在 <工作区>\backend\run 下。

    不许指向的东西（正式工程目录、现网端口）只写在 _lib\DenyList.psd1 一处，这里读它，不另写字面量。
    账号口令：数据库的口令在第一次起的时候随机生成，只存在运行目录的一个文件里，经环境变量和运行配置交给两台进程；
    不打印、不进日志、不上命令行。打印配置时，名字像账号口令的键一律遮住。

    启动前检查的每一条问题带一个固定的代号（official-project、live-port、no-marker……），反例按代号断言。
#>

$script:WebStackLibDir = $PSScriptRoot
# 名字像账号口令的配置键：打印时遮住，也不拿它们的值去比对「有没有指向现网」（随机口令里碰巧出现几个数字不说明任何事）。
$script:WebStackSecretKeyPattern = '(?i)pass|pwd|secret|token|credential|api_?key|(^|_)user$'
# 起进程之前先从继承来的环境里摘掉的变量（只记名字）：别的会话给现网后端定的变量不能带进来。
$script:WebStackScrubPattern = '^(AIOS_|PLANT_|GEN_MODEL_|SURREAL|DB_OPTION|DATABASE_URL$|JWT_|RVM_|E3D_|L3_|AUX_DATA|MODEL_HISTORY|UPDATE_GROUP|AMS_|N5_)'
$script:WebStackDbUser = 'websuite'

function Get-WebDenyList {
    return Import-PowerShellDataFile -LiteralPath (Join-Path $script:WebStackLibDir 'DenyList.psd1')
}

function Get-WebStackFileSha256([Parameter(Mandatory)][string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant() }

function Get-WebStackFreeGB { [math]::Round((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1MB, 1) }

function Get-WebStackListeners([Parameter(Mandatory)][int]$Port) {
    # 在这个端口上监听的进程号，一个一个输出（没有就什么都不输出）；调用方用 @(...) 收。
    # 一次重置要问二十来回，而 Get-NetTCPConnection 在连接多的机器上一回要两秒，所以先走快的路：
    # .NET 的监听表（约 10 毫秒，不带进程号）说没人听就直接返回；有人听，用 netstat 找进程号（约 80 毫秒）；
    # netstat 的输出认不出来（比如状态一栏不是 LISTENING 这个词）才退回 Get-NetTCPConnection。
    $busy = $false
    foreach ($endpoint in [Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners()) {
        if ($endpoint.Port -eq $Port) { $busy = $true; break }
    }
    if (-not $busy) { return }
    $owners = @(& (Join-Path $env:SystemRoot 'System32\netstat.exe') -ano 2>$null |
            ForEach-Object { if ($_ -match "^\s*TCP\s+\S+:$Port\s+\S+\s+LISTENING\s+(\d+)\s*$") { [int]$Matches[1] } } | Select-Object -Unique)
    if ($owners.Count) { return $owners }
    Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue | Select-Object -ExpandProperty OwningProcess -Unique
}

function Read-WebStackSettings {
    # 本机配置的 web 段。没有这一段回 $null（调用方决定跳过还是报错）；有但不全就抛错。
    param([Parameter(Mandatory)]$Cfg, [Parameter(Mandatory)][string]$Repo)
    $prop = $Cfg.PSObject.Properties['web']
    if (-not $prop -or -not $prop.Value) { return $null }
    $web = $prop.Value
    foreach ($need in 'backend_dir', 'api_port', 'db_port', 'watch_dbnums') {
        if (-not $web.PSObject.Properties[$need] -or $null -eq $web.$need -or "$($web.$need)" -eq '') { throw "本机配置的 web 段缺 $need" }
    }
    $backendDir = ([string]$web.backend_dir).TrimEnd('\')
    $runDir = Join-Path $backendDir 'run'
    $extra = [ordered]@{}
    if ($web.PSObject.Properties['backend_env'] -and $web.backend_env) {
        foreach ($p in $web.backend_env.PSObject.Properties) { $extra[[string]$p.Name] = [string]$p.Value }
    }
    return [pscustomobject]@{
        backend_dir   = $backendDir
        bin_dir       = (Join-Path $backendDir 'bin')
        server_exe    = (Join-Path $backendDir 'bin\aios-database.exe')
        db_exe        = (Join-Path $backendDir 'bin\surreal.exe')
        schema_root   = (Join-Path $backendDir 'pkg\schema')
        resource_src  = (Join-Path $backendDir 'pkg\resource')
        source_record = (Join-Path $backendDir 'SOURCE.json')
        run_dir       = $runDir
        config_file   = (Join-Path $runDir 'DbOption.toml')
        secret_file   = (Join-Path $runDir 'db.secret')
        stack_file    = (Join-Path $runDir 'stack.json')
        log_file      = (Join-Path $runDir 'stack.log')
        base_config   = $(if ($web.PSObject.Properties['base_config'] -and $web.base_config) { [string]$web.base_config } else { Join-Path $Repo 'DbOption.toml' })
        api_port      = [int]$web.api_port
        db_port       = [int]$web.db_port
        watch         = [int[]]@($web.watch_dbnums | ForEach-Object { [int]$_ })
        min_free_gb   = $(if ($web.PSObject.Properties['min_free_gb'] -and $null -ne $web.min_free_gb) { [double]$web.min_free_gb } else { [double]10 })
        extra_env     = $extra
        repo          = $Repo.TrimEnd('\')
    }
}

function New-WebStackPlan {
    <#
        从仓根配置派生这一台后端的运行配置，连同两台进程的环境变量和命令行一起交出来。只算，不写任何文件。
        仓根那份是给现网用的：工程路径、接口地址、数据库地址、局域网里的几台服务都得改写。改写清单里的键仓根配置里必须都有，
        少一个就抛错（说明配置的键变了，得先看清再接着做）。认不出的行（不是「键 = 值」）也抛错。
        -DbSecret 不给时用占位值：启动前检查不看口令，只有真起的时候才需要真口令。
        -WatchPollSecs 大于 0 时只按指定间隔轮询，验收「库变了、后端还没跟上」。
    #>
    param(
        [Parameter(Mandatory)]$Settings,
        [Parameter(Mandatory)][string]$ProjectRoot,
        [string]$DbSecret = '',
        [int]$WatchPollSecs = 0
    )
    $s = $Settings
    if (-not (Test-Path -LiteralPath $s.base_config -PathType Leaf)) { throw "没有仓根配置：$($s.base_config)" }
    $project = $ProjectRoot.TrimEnd('\') -replace '\\', '/'
    $secretText = if ($DbSecret) { $DbSecret } else { 'set-at-start' }
    $overrides = [ordered]@{
        project_path               = "`"$project`""
        http_api_addr              = "`"127.0.0.1:$($s.api_port)`""
        watch_dbnums               = "[$($s.watch -join ', ')]"
        auto_initialize_new_dbnums = 'true'
        v_ip                       = '"127.0.0.1"'
        v_port                     = "$($s.db_port)"
        v_user                     = "`"$script:WebStackDbUser`""
        v_password                 = "`"$secretText`""
        # 旧 mqtt 客户端已退役。仓根配置里这些键仍可能指着局域网机器或本机上真有人在听的端口，改写留着，避免残留配置连上去。账号口令改成占位值。
        mqtt_host                  = '"127.0.0.1"'
        mqtt_port                  = '9'
        port                       = '"9"'
        kv_port                    = '"9"'
        arangodb_url               = '"http://127.0.0.1:9"'
        file_server_host           = '"http://127.0.0.1:9/assets/archives"'
        arangodb_user              = '"unused"'
        arangodb_password          = '"unused"'
        user                       = '"unused"'
        password                   = '"unused"'
        puhua_database_user        = '""'
        puhua_database_password    = '""'
    }
    $seen = @{}
    $out = [Collections.Generic.List[string]]::new()
    $baseKeys = 0
    foreach ($line in (Get-Content -LiteralPath $s.base_config -Encoding UTF8)) {
        $trimmed = $line.Trim()
        if ($trimmed -eq '' -or $trimmed.StartsWith('#')) { continue }
        if ($trimmed -notmatch '^([A-Za-z0-9_]+)\s*=') { throw "仓根配置里有认不出的一行（不是 键 = 值），派生不了配置：第 $($baseKeys + 1) 个键附近" }
        $key = $Matches[1]
        $baseKeys++
        if ($overrides.Contains($key)) { $seen[$key] = $true; $out.Add("$key = $($overrides[$key])") }
        else { $out.Add($trimmed) }
    }
    $absent = @($overrides.Keys | Where-Object { -not $seen.ContainsKey($_) })
    if ($absent.Count) { throw "仓根配置里没有这些键，派生不了配置：$($absent -join '、')" }

    $run = $s.run_dir
    # 后端子进程的环境变量：前九项和发布包自己的入口起后端时带的一样；后三项是为了隔离（写者锁和临时文件不落到运行目录之外）。
    $serverEnv = [ordered]@{
        DB_OPTION_FILE        = (Join-Path $run 'DbOption')
        AIOS_STORE_MODE       = 'rocksdb'
        PLANT_ASSET_ROOT      = (Join-Path $run 'assets')
        GEN_MODEL_RUN_DIR     = $run
        AIOS_DIRECT_INDEX_DIR = (Join-Path $run 'direct-index')
        AIOS_E3D_SCHEMA_ROOT  = $s.schema_root
        AIOS_OPEN_BROWSER     = '0'
        RUST_MIN_STACK        = '134217728'
        RUST_BACKTRACE        = '1'
        AIOS_WRITER_LOCK_DIR  = (Join-Path $run 'writer-locks')
        TEMP                  = (Join-Path $run 'tmp')
        TMP                   = (Join-Path $run 'tmp')
    }
    foreach ($name in $s.extra_env.Keys) {
        if ($name -notmatch '^AIOS_[A-Z0-9_]+$') { throw "web.backend_env 里只许 AIOS_ 开头的变量：$name" }
        if ($serverEnv.Contains($name)) { throw "web.backend_env 不许改写固定的变量：$name" }
        $serverEnv[$name] = [string]$s.extra_env[$name]
    }
    if ($WatchPollSecs -gt 0) {
        # -NoFollow / -FollowSecs 控制何时发现变化，不能让本地通知或库头探测提前触发。
        $serverEnv['AIOS_WATCH_NATIVE_EVENTS'] = '0'
        $serverEnv['AIOS_WATCH_HEADER_PROBE_SECS'] = '0'
        $serverEnv['AIOS_WATCH_POLL_SECS'] = [string]$WatchPollSecs
        $serverEnv['AIOS_WATCH_RECONCILE_SECS'] = '0'
    }
    # 数据库子进程：库目录用相对写法（工作目录就是运行目录），和发布包的入口一样；账号口令起的时候才放进环境变量。
    $dbEnv = [ordered]@{
        SURREAL_WEBSOCKET_RESPONSE_BUFFER_SIZE = '0'
        TEMP                                   = (Join-Path $run 'tmp')
        TMP                                    = (Join-Path $run 'tmp')
    }
    return [pscustomobject]@{
        settings     = $s
        project_root = $ProjectRoot.TrimEnd('\')
        lines        = $out
        overridden   = @($overrides.Keys)
        base_keys    = $baseKeys
        base_sha256  = (Get-WebStackFileSha256 $s.base_config)
        server_env   = $serverEnv
        db_env       = $dbEnv
        db_args      = @('start', '--no-banner', '--bind', "127.0.0.1:$($s.db_port)", 'rocksdb:store')
        poll_secs    = $WatchPollSecs
        has_secret   = [bool]$DbSecret
    }
}

function Get-WebStackMaskedLines {
    # 运行配置逐行，账号口令类的键只留键名。记进记录或日志用这个，不用原文。
    param([Parameter(Mandatory)]$Plan)
    return , @(foreach ($line in $Plan.lines) {
            $key = ($line -split '=', 2)[0].Trim()
            $mark = if ($Plan.overridden -contains $key) { '   # 改写' } else { '' }
            if ($key -match $script:WebStackSecretKeyPattern) { "$key = <已遮住>$mark" } else { "$line$mark" }
        })
}

function Test-WebStackPlan {
    <#
        启动前检查：只看，不写、不起、不发请求。逐项看实际要生效的配置、环境变量、命令行：
          反面：不许出现正式工程目录、现网端口、本机回环以外的地址、gen-model 检出目录、后端目录和私有副本以外的路径；
          正面：工程路径就是带标记的私有副本、接口和数据库只在本机回环的配置端口上、盯的库就是配的那几个且文件都在、
                程序和 SOURCE.json 记的校验值一致、副本和运行目录里没有指向别处的链接。
        口令类的键不参加反面比对。有一条问题就是不许起。
    #>
    param([Parameter(Mandatory)]$Plan, [Parameter(Mandatory)]$Cfg, [Parameter(Mandatory)][string]$CopyKey)
    $s = $Plan.settings
    $deny = Get-WebDenyList
    $officialRoots = @($deny.OfficialProjectRoots | ForEach-Object { ([string]$_ -replace '/', '\').TrimEnd('\') })
    $livePorts = @($deny.LivePorts | ForEach-Object { [int]$_ })
    $problems = [Collections.Generic.List[object]]::new()
    $add = { param([string]$code, [string]$text) $problems.Add([ordered]@{ code = $code; text = $text }) }
    $ic = [StringComparison]::OrdinalIgnoreCase

    # ---- 要比对的文字：配置（口令类除外）、两台进程的环境变量、命令行和工作目录 ----
    $texts = [Collections.Generic.List[object]]::new()
    $value = @{}
    foreach ($line in $Plan.lines) {
        $parts = $line -split '=', 2
        $key = $parts[0].Trim()
        $value[$key] = ($parts[1] -replace '\s+#.*$', '').Trim()
        if ($key -match $script:WebStackSecretKeyPattern) { continue }
        $texts.Add([pscustomobject]@{ where = "配置 $key"; text = [string]$parts[1]; kind = 'config'; key = $key })
    }
    foreach ($name in $Plan.server_env.Keys) { $texts.Add([pscustomobject]@{ where = "后端的环境变量 $name"; text = [string]$Plan.server_env[$name]; kind = 'env'; key = $name }) }
    foreach ($name in $Plan.db_env.Keys) { $texts.Add([pscustomobject]@{ where = "数据库的环境变量 $name"; text = [string]$Plan.db_env[$name]; kind = 'env'; key = $name }) }
    $texts.Add([pscustomobject]@{ where = '后端的命令行'; text = $s.server_exe; kind = 'cmd'; key = '' })
    $texts.Add([pscustomobject]@{ where = '数据库的命令行'; text = (@($s.db_exe) + @($Plan.db_args)) -join ' '; kind = 'cmd'; key = '' })
    $texts.Add([pscustomobject]@{ where = '两台进程的工作目录'; text = $s.run_dir; kind = 'cmd'; key = '' })

    $allowedRoots = @(($s.backend_dir.TrimEnd('\') + '\'), ($Plan.project_root.TrimEnd('\') + '\'))
    foreach ($item in $texts) {
        $t = [string]$item.text
        # 路径比对前先把正斜杠、TOML 里成对的反斜杠都归成单个反斜杠
        $norm = ($t -replace '/', '\') -replace '\\{2,}', '\'
        foreach ($root in $officialRoots) {
            if ($norm.IndexOf($root, $ic) -ge 0) { & $add 'official-project' "$($item.where) 指向正式工程目录（$root）" }
        }
        foreach ($port in $livePorts) {
            if ($t -match "(?<![0-9])$port(?![0-9])") { & $add 'live-port' "$($item.where) 里出现现网端口 $port" }
        }
        foreach ($m in [regex]::Matches($t, '(?<![0-9.])(\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})(?![0-9.])')) {
            if ($m.Groups[1].Value -ne '127.0.0.1') { & $add 'not-loopback' "$($item.where) 里有不是本机回环的地址 $($m.Groups[1].Value)" }
        }
        foreach ($m in [regex]::Matches($t, '(?i)\b[a-z][a-z0-9+.-]*://([^/:\s"'']+)')) {
            if ($m.Groups[1].Value -notin '127.0.0.1', 'localhost') { & $add 'not-loopback' "$($item.where) 里有指向别的机器的地址 $($m.Groups[1].Value)" }
        }
        if ($t -match '(?:^|[\s"''=])(?:\\{2,}|//)[A-Za-z0-9_.-]+(?:\\+|/)') { & $add 'not-loopback' "$($item.where) 里有网络共享路径" }
        if ($s.repo -and $norm.IndexOf($s.repo, $ic) -ge 0) { & $add 'repo-path' "$($item.where) 指向 gen-model 检出目录" }
        foreach ($m in [regex]::Matches($norm, '(?<![A-Za-z0-9])([A-Za-z]:\\[^"''\s,;\]]*)')) {
            $path = $m.Groups[1].Value.TrimEnd('\') + '\'
            if (-not @($allowedRoots | Where-Object { $path.StartsWith($_, $ic) }).Count) { & $add 'path-outside' "$($item.where) 里的路径不在后端目录和私有副本之内：$($m.Groups[1].Value)" }
        }
    }

    # ---- 正面核对：该是什么就是什么 ----
    $projectValue = (([string]$value['project_path']).Trim('"') -replace '/', '\').TrimEnd('\')
    if ($projectValue -ine $Plan.project_root) { & $add 'project-path' "派生出来的工程路径不是交进来的那个：$projectValue" }
    $projectsHome = (Join-Path ([string]$Cfg.workspace) 'project').TrimEnd('\') + '\'
    $inWorkspace = ($projectValue + '\').StartsWith($projectsHome, $ic)
    if (-not $inWorkspace) { & $add 'not-in-workspace' "工程路径不在这一轮工作区的 project 目录下：$projectValue" }
    $marker = $null
    $markerPath = Join-Path $projectValue '.private-copy.json'
    if (-not (Test-Path -LiteralPath $projectValue -PathType Container)) { & $add 'project-missing' "工程路径不存在：$projectValue" }
    elseif (-not (Test-Path -LiteralPath $markerPath -PathType Leaf)) { & $add 'no-marker' "工程路径下没有私有副本标记（.private-copy.json），只许指向带标记的私有副本：$projectValue" }
    else {
        try { $marker = Get-Content -LiteralPath $markerPath -Raw -Encoding UTF8 | ConvertFrom-Json } catch { & $add 'marker-unreadable' "私有副本标记读不出来：$markerPath" }
        if ($marker) {
            if ([string]$marker.round -ne [string]$Cfg.round) { & $add 'marker-mismatch' "标记的轮次 $($marker.round) 与本机配置的 $($Cfg.round) 不符" }
            if (([string]$marker.root).TrimEnd('\') -ine $projectValue) { & $add 'marker-mismatch' '标记里记的路径不是这个目录（标记是从别处拷来的？）' }
            if ([string]$marker.key -ne $CopyKey) { & $add 'marker-mismatch' "标记的副本名 $($marker.key) 不是 $CopyKey" }
        }
    }
    $markerOk = ($null -ne $marker -and -not @($problems | Where-Object { $_.code -in 'marker-mismatch', 'marker-unreadable' }).Count)

    if ($value['http_api_addr'] -ne "`"127.0.0.1:$($s.api_port)`"") { & $add 'api-addr' "接口地址不是 127.0.0.1:$($s.api_port)：$($value['http_api_addr'])" }
    if ($value['v_ip'] -ne '"127.0.0.1"' -or $value['v_port'] -ne "$($s.db_port)") { & $add 'db-addr' "数据库地址不是 127.0.0.1:$($s.db_port)：$($value['v_ip']):$($value['v_port'])" }
    if ($value['watch_dbnums'] -ne "[$($s.watch -join ', ')]") { & $add 'watch' "盯的库不对：$($value['watch_dbnums'])" }
    foreach ($key in 'project_search_paths', 'included_projects', 'remote_file_server_hosts') {
        if ($value.ContainsKey($key) -and $value[$key] -ne '[]') { & $add 'extra-roots' "$key 不是空的：$($value[$key])" }
    }
    foreach ($pair in @(@('api_port', $s.api_port), @('db_port', $s.db_port))) {
        if ($pair[1] -lt 1024 -or $pair[1] -gt 65535) { & $add 'port-range' "web.$($pair[0]) 不在 1024–65535 之间：$($pair[1])" }
        if ($livePorts -contains $pair[1]) { & $add 'live-port' "web.$($pair[0]) 是现网端口 $($pair[1])" }
    }
    if ($s.api_port -eq $s.db_port) { & $add 'port-same' '接口和数据库配成了同一个端口' }
    if (-not $s.watch.Count) { & $add 'watch' 'web.watch_dbnums 是空的' }

    # 目录的位置：后端目录在工作区里、不在私有副本里（运行时写出来的东西不能落进起始数据包）
    $workspace = ([string]$Cfg.workspace).TrimEnd('\') + '\'
    if (-not ($s.backend_dir + '\').StartsWith($workspace, $ic)) { & $add 'not-in-workspace' "web.backend_dir 不在这一轮工作区下：$($s.backend_dir)" }
    if (($s.backend_dir + '\').StartsWith($Plan.project_root.TrimEnd('\') + '\', $ic)) { & $add 'backend-in-copy' '后端目录在私有副本里面' }

    # 盯的库：文件在副本里、不是硬链接（硬链接的另一个名字可能在正式工程里）。只在工程路径确实是带标记的副本时才去翻目录。
    $watchFacts = [Collections.Generic.List[object]]::new()
    $reparseCount = $null
    if ($markerOk -and $inWorkspace) {
        $copyProp = $Cfg.copies.PSObject.Properties[$CopyKey]
        foreach ($dbnum in $s.watch) {
            $relProp = if ($copyProp -and $copyProp.Value.PSObject.Properties['dbs']) { $copyProp.Value.dbs.PSObject.Properties["$dbnum"] } else { $null }
            if (-not $relProp) { & $add 'watch-file' "本机配置的副本 $CopyKey 里没有登记库 $dbnum 的文件"; continue }
            $file = Join-Path (Join-Path $projectValue ([string]$marker.project_name)) ([string]$relProp.Value)
            if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { & $add 'watch-file' "副本里没有库 $dbnum 的文件：$file"; continue }
            $names = @(& fsutil hardlink list $file 2>$null | Where-Object { $_ -and $_.Trim() })
            $nameCount = if ($LASTEXITCODE -eq 0) { $names.Count } else { -1 }
            if ($nameCount -ne 1) { & $add 'hardlink' $(if ($nameCount -lt 0) { "查不了库 $dbnum 的文件是不是硬链接：$file" } else { "库 $dbnum 的文件有 $nameCount 个名字（硬链接）：$file" }) }
            $watchFacts.Add([ordered]@{ dbnum = $dbnum; file = $file; bytes = (Get-Item -LiteralPath $file).Length; names = $nameCount })
        }
        $reparse = @(Get-ChildItem -LiteralPath $projectValue -Recurse -Force -Attributes ReparsePoint -ErrorAction SilentlyContinue)
        $reparseCount = $reparse.Count
        if ($reparse.Count) { & $add 'reparse' "私有副本里有 junction / 符号链接：$((@($reparse | Select-Object -First 5 | ForEach-Object { $_.FullName })) -join '; ')" }
    }
    if (Test-Path -LiteralPath $s.backend_dir -PathType Container) {
        $reparseBackend = @(Get-ChildItem -LiteralPath $s.backend_dir -Recurse -Force -Attributes ReparsePoint -ErrorAction SilentlyContinue)
        if ($reparseBackend.Count) { & $add 'reparse' "后端目录里有 junction / 符号链接：$((@($reparseBackend | Select-Object -First 5 | ForEach-Object { $_.FullName })) -join '; ')" }
    }
    else { & $add 'program-missing' "没有后端目录：$($s.backend_dir)" }

    # 程序：逐个核 SOURCE.json 里记的大小和校验值（有人换过程序就能看出来）
    $programs = [ordered]@{ checked = 0; bytes = [long]0; release = ''; backend_version = ''; database_version = ''; backend_sha256 = '' }
    if (-not (Test-Path -LiteralPath $s.source_record -PathType Leaf)) { & $add 'no-source-record' "没有程序的来源记录：$($s.source_record)" }
    else {
        $source = Get-Content -LiteralPath $s.source_record -Raw -Encoding UTF8 | ConvertFrom-Json
        $programs.release = [string]$source.release_name
        $programs.backend_version = [string]$source.backend.version
        $programs.database_version = [string]$source.database.version
        $recorded = @{}
        foreach ($entry in $source.files) {
            $full = Join-Path $s.backend_dir ([string]$entry.path -replace '/', '\')
            $recorded[$full] = $true
            if (-not (Test-Path -LiteralPath $full -PathType Leaf)) { & $add 'program-missing' "程序文件不在了：$($entry.path)"; continue }
            if ((Get-Item -LiteralPath $full).Length -ne [long]$entry.bytes -or (Get-WebStackFileSha256 $full) -ne [string]$entry.sha256) { & $add 'program-changed' "程序文件和来源记录不一致：$($entry.path)"; continue }
            $programs.checked++; $programs.bytes += [long]$entry.bytes
            if ([string]$entry.path -eq 'bin/aios-database.exe') { $programs.backend_sha256 = [string]$entry.sha256 }
        }
        foreach ($exe in $s.server_exe, $s.db_exe) {
            if (-not $recorded.ContainsKey($exe)) { & $add 'program-missing' "来源记录里没有这个程序：$exe" }
        }
        # bin 下不许有来源记录之外的文件（比如被人放进来一个同名的运行库）
        if (Test-Path -LiteralPath $s.bin_dir -PathType Container) {
            foreach ($file in Get-ChildItem -LiteralPath $s.bin_dir -Recurse -File -Force) {
                if (-not $recorded.ContainsKey($file.FullName)) { & $add 'program-extra' "bin 下有来源记录之外的文件：$($file.Name)" }
            }
        }
    }

    $scrubbed = @(Get-ChildItem Env: | Where-Object { $_.Name -match $script:WebStackScrubPattern } | Select-Object -ExpandProperty Name)
    $facts = [ordered]@{
        project_path     = $projectValue
        marker_ok        = $markerOk
        watch            = @($watchFacts)
        api              = "127.0.0.1:$($s.api_port)"
        db               = "127.0.0.1:$($s.db_port)"
        backend_dir      = $s.backend_dir
        run_dir          = $s.run_dir
        programs         = $programs
        base_config      = $s.base_config
        base_sha256      = $Plan.base_sha256
        base_keys        = $Plan.base_keys
        overridden_keys  = @($Plan.overridden)
        server_env_names = @($Plan.server_env.Keys)
        server_env_extra = @($s.extra_env.Keys)
        scrubbed_env     = $scrubbed
        poll_secs        = $Plan.poll_secs
        copy_reparse     = $reparseCount
        listening        = [ordered]@{ api = @(Get-WebStackListeners $s.api_port); db = @(Get-WebStackListeners $s.db_port) }
        free_gb          = (Get-WebStackFreeGB)
        min_free_gb      = $s.min_free_gb
    }
    return [pscustomobject]@{ ok = ($problems.Count -eq 0); problems = $problems; facts = $facts; masked_lines = (Get-WebStackMaskedLines $Plan) }
}

function Show-WebStackPreflight {
    # 把启动前检查的结果打成一节：生效配置的摘要（工程路径、盯的库、端口、程序），再是结论。账号口令类的值一处不打。
    param([Parameter(Mandatory)]$Result, [string]$Title = '后端启动前检查（只看不起）')
    $f = $Result.facts
    Write-Host "---- $Title ----"
    Write-Host "  工程路径：$($f.project_path)$(if ($f.marker_ok) { '（带私有副本标记）' } else { '' })"
    $watchText = if (@($f.watch).Count) { (@($f.watch | ForEach-Object { '{0}（{1}，{2:N0} 字节）' -f $_.dbnum, (Split-Path -Leaf $_.file), $_.bytes })) -join '、' } else { '（没核到文件）' }
    Write-Host "  盯的库：$watchText"
    Write-Host "  接口 $($f.api)，数据库 $($f.db)（都只在本机回环上）$(if ($f.poll_secs -gt 0) { "；后端自己跟库的间隔拉到 $($f.poll_secs) 秒、不做周期对账" } else { '' })"
    Write-Host ("  程序：后端 {0}、数据库 {1}（{2}；{3} 个文件 {4:N1} MB，校验值都等于来源记录）" -f $f.programs.backend_version, $f.programs.database_version, $f.programs.release, $f.programs.checked, ($f.programs.bytes / 1MB))
    Write-Host "  配置：以 $($f.base_config) 为底（$($f.base_keys) 个键，sha256 前 12 位 $($f.base_sha256.Substring(0, 12))），改写 $(@($f.overridden_keys).Count) 个键；账号口令类的值不显示"
    Write-Host "  运行目录：$($f.run_dir)；后端带的环境变量 $(@($f.server_env_names).Count) 个$(if (@($f.server_env_extra).Count) { '（其中本机配置加的：' + (@($f.server_env_extra) -join '、') + '）' } else { '' })；从当前环境摘掉 $(@($f.scrubbed_env).Count) 个$(if (@($f.scrubbed_env).Count) { '（' + (@($f.scrubbed_env) -join '、') + '）' } else { '' })"
    $apiNow = if (@($f.listening.api).Count) { "有进程在听（$(@($f.listening.api) -join ',')）" } else { '没人听' }
    $dbNow = if (@($f.listening.db).Count) { "有进程在听（$(@($f.listening.db) -join ',')）" } else { '没人听' }
    Write-Host "  现在：接口端口$apiNow，数据库端口$dbNow；空闲内存 $($f.free_gb) GB（起的门槛 $($f.min_free_gb) GB）"
    if ($Result.ok) { Write-Host '  检查通过：配置、环境变量、命令行里没有一处指向正式工程、现网端口、别的机器或 gen-model 检出目录。' }
    else {
        Write-Host "  检查没过，共 $($Result.problems.Count) 处，不许起："
        foreach ($p in $Result.problems) { Write-Host "    ✗ [$($p.code)] $($p.text)" }
    }
}

function Get-WebStackState {
    # 现在两台进程在不在。只认 stack.json 里记的进程，而且程序路径、启动时刻都得对得上（进程号被别的进程复用了不算）。
    param([Parameter(Mandatory)]$Settings)
    $s = $Settings
    $recorded = $null
    if (Test-Path -LiteralPath $s.stack_file -PathType Leaf) { $recorded = Get-Content -LiteralPath $s.stack_file -Raw -Encoding UTF8 | ConvertFrom-Json }
    $one = {
        param($entry)
        if (-not $entry -or -not $entry.pid) { return [ordered]@{ pid = $null; alive = $false; ours = $false; why = '没有记录' } }
        $proc = Get-Process -Id ([int]$entry.pid) -ErrorAction SilentlyContinue
        if (-not $proc) { return [ordered]@{ pid = [int]$entry.pid; alive = $false; ours = $false; why = '进程已经不在' } }
        $path = try { [string]$proc.Path } catch { '' }
        $started = try { $proc.StartTime } catch { $null }
        $samePath = ($path -and $path -ieq [string]$entry.exe)
        $sameStart = ($null -ne $started -and [math]::Abs(($started.ToUniversalTime() - ([datetime]$entry.started).ToUniversalTime()).TotalSeconds) -lt 2)
        $why = if (-not $samePath) { "进程号现在是别的程序（$path）" } elseif (-not $sameStart) { '进程的启动时刻和记录的对不上' } else { '' }
        return [ordered]@{ pid = [int]$entry.pid; alive = $true; ours = ($samePath -and $sameStart); why = $why; working_set_mb = [math]::Round($proc.WorkingSet64 / 1MB, 0); private_mb = [math]::Round($proc.PrivateMemorySize64 / 1MB, 0) }
    }
    $server = & $one $(if ($recorded) { $recorded.server } else { $null })
    $database = & $one $(if ($recorded) { $recorded.database } else { $null })
    return [pscustomobject]@{
        recorded      = $recorded
        server        = $server
        database      = $database
        running       = ($server.ours -and $database.ours)
        api_listeners = @(Get-WebStackListeners $s.api_port)
        db_listeners  = @(Get-WebStackListeners $s.db_port)
    }
}

function Hide-WebStackInheritableHandles {
    <#
        起长驻进程之前用。带输出重定向的 Start-Process 会让子进程把本进程里所有“可继承”的句柄一并带走，
        其中有调用方收我们输出用的管道（上一层、再上一层传下来的也在内）。后端不退，这些管道就不关，
        拿管道收输出的调用方（`$x = pwsh -File …`、别的脚本、外面的工具）要一直等到后端退出才收得完。
        所以起之前把这些句柄临时改成不可继承，起完由 Show-WebStackInheritableHandles 改回去。
        标准输入不动（子进程的标准输入就是从它接的，它不挡调用方），除非它和标准输出 / 标准错误是同一个句柄。
        给子进程的输出文件是 Start-Process 在这之后才开的，不受影响。
    #>
    if (-not ('AiosWebStack.HandleGuard' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
namespace AiosWebStack
{
    public static class HandleGuard
    {
        [DllImport("kernel32.dll")] static extern bool GetHandleInformation(IntPtr handle, out uint flags);
        [DllImport("kernel32.dll")] static extern bool SetHandleInformation(IntPtr handle, uint mask, uint flags);
        [DllImport("kernel32.dll")] static extern IntPtr GetStdHandle(int which);

        public static long StdHandle(int which) { return GetStdHandle(which).ToInt64(); }

        public static long[] Hide(long keep, long max)
        {
            var done = new List<long>();
            for (long value = 4; value <= max; value += 4)
            {
                if (value == keep) continue;
                uint flags;
                var handle = new IntPtr(value);
                if (GetHandleInformation(handle, out flags) && (flags & 1) != 0 && SetHandleInformation(handle, 1, 0)) done.Add(value);
            }
            return done.ToArray();
        }

        public static int Show(long[] handles)
        {
            int count = 0;
            if (handles != null) foreach (var value in handles) if (SetHandleInformation(new IntPtr(value), 1, 1)) count++;
            return count;
        }
    }
}
'@
    }
    $in = [AiosWebStack.HandleGuard]::StdHandle(-10)
    $keep = if ($in -gt 0 -and $in -ne [AiosWebStack.HandleGuard]::StdHandle(-11) -and $in -ne [AiosWebStack.HandleGuard]::StdHandle(-12)) { $in } else { 0 }
    return , [AiosWebStack.HandleGuard]::Hide($keep, 0x100000)
}

function Show-WebStackInheritableHandles($Handles) {
    if ($null -ne $Handles -and @($Handles).Count) { $null = [AiosWebStack.HandleGuard]::Show([long[]]@($Handles)) }
}

function Start-WebStackProcess {
    # 起一个子进程：先把继承来的、和后端或部署有关的变量摘掉，再放上给它的那几项；起完把本进程的环境原样恢复。输出收到文件里，不开窗口。
    # 起的那一下不让子进程带走本进程的输出管道（见 Hide-WebStackInheritableHandles），不然收我们输出的调用方会被后端拖住。
    param(
        [Parameter(Mandatory)][string]$Exe, [string[]]$Arguments = @(), [Parameter(Mandatory)][string]$Cwd,
        [Parameter(Mandatory)]$Environment, [Parameter(Mandatory)][string]$StdOut, [Parameter(Mandatory)][string]$StdErr
    )
    $saved = @{}
    foreach ($name in @(Get-ChildItem Env: | Where-Object { $_.Name -match $script:WebStackScrubPattern } | Select-Object -ExpandProperty Name)) {
        $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process'); [Environment]::SetEnvironmentVariable($name, $null, 'Process')
    }
    foreach ($name in $Environment.Keys) {
        if (-not $saved.ContainsKey($name)) { $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process') }
        [Environment]::SetEnvironmentVariable($name, [string]$Environment[$name], 'Process')
    }
    $hidden = $null
    try {
        $params = @{ FilePath = $Exe; WorkingDirectory = $Cwd; PassThru = $true; WindowStyle = 'Hidden'; RedirectStandardOutput = $StdOut; RedirectStandardError = $StdErr }
        if ($Arguments.Count) { $params.ArgumentList = $Arguments }
        $hidden = Hide-WebStackInheritableHandles
        return Start-Process @params
    }
    finally {
        Show-WebStackInheritableHandles $hidden
        foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $saved[$name], 'Process') }
    }
}

function Add-WebStackLog([Parameter(Mandatory)]$Settings, [Parameter(Mandatory)][string]$Text) {
    Add-Content -LiteralPath $Settings.log_file -Value "[$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')] $Text" -Encoding UTF8
}

function Save-WebStackRecord([Parameter(Mandatory)]$Settings, [Parameter(Mandatory)]$Record) {
    # 写登记（stack.json）。起的时候写两次：数据库一起来写一次（后端那一项还空着），后端起来再补一次。
    [IO.File]::WriteAllText($Settings.stack_file, (($Record | ConvertTo-Json -Depth 5) + "`n"), [Text.UTF8Encoding]::new($false))
}

function Start-WebStack {
    <#
        起两台进程。顺序：端口得空着 → 启动前检查先过一遍（这时什么都还没建）→ 建运行目录、口令文件（没有就随机生成）→
        按真口令派生配置、再检查一遍 → 内存够 → 写运行配置、把包里的 resource 逐个文件拷进运行目录 →
        起数据库、马上把它记进 stack.json、等它开始监听 → 起后端、补记进 stack.json。
        任何一步不满足就不起（已经起了数据库的话把它停掉），返回 started = $false 和原因。不等后端就绪，那是 Wait-WebStackReady 的事。
    #>
    param(
        [Parameter(Mandatory)]$Settings, [Parameter(Mandatory)]$Cfg, [Parameter(Mandatory)]$Copy,
        [int]$WatchPollSecs = 0, [int]$GateWaitSeconds = 0
    )
    $s = $Settings
    foreach ($port in $s.api_port, $s.db_port) {
        if (@(Get-WebStackListeners $port).Count) { return [pscustomobject]@{ started = $false; reason = "端口 $port 已经有进程在听"; check = $null } }
    }
    $state = Get-WebStackState -Settings $s
    if ($state.server.ours -or $state.database.ours) { return [pscustomobject]@{ started = $false; reason = '上一次起的进程还在，先停'; check = $null } }
    $first = Test-WebStackPlan -Plan (New-WebStackPlan -Settings $s -ProjectRoot $Copy.root -WatchPollSecs $WatchPollSecs) -Cfg $Cfg -CopyKey $Copy.key
    if (-not $first.ok) { return [pscustomobject]@{ started = $false; reason = '启动前检查没过'; check = $first } }
    $tmp = Join-Path $s.run_dir 'tmp'
    New-Item -ItemType Directory -Force -Path $s.run_dir, $tmp | Out-Null
    if (-not (Test-Path -LiteralPath $s.secret_file -PathType Leaf)) {
        $bytes = [byte[]]::new(24)
        [Security.Cryptography.RandomNumberGenerator]::Fill($bytes)
        [IO.File]::WriteAllText($s.secret_file, ([Convert]::ToBase64String($bytes) -replace '[^A-Za-z0-9]', 'x'), [Text.UTF8Encoding]::new($false))
    }
    $secret = ([IO.File]::ReadAllText($s.secret_file)).Trim()
    if ($secret.Length -lt 16) { return [pscustomobject]@{ started = $false; reason = '运行目录里的口令文件不对（太短）'; check = $null } }
    $plan = New-WebStackPlan -Settings $s -ProjectRoot $Copy.root -DbSecret $secret -WatchPollSecs $WatchPollSecs
    $check = Test-WebStackPlan -Plan $plan -Cfg $Cfg -CopyKey $Copy.key
    if (-not $check.ok) { return [pscustomobject]@{ started = $false; reason = '启动前检查没过'; check = $check } }

    $deadline = (Get-Date).AddSeconds($GateWaitSeconds)
    while ((Get-WebStackFreeGB) -lt $s.min_free_gb) {
        if ((Get-Date) -ge $deadline) { return [pscustomobject]@{ started = $false; reason = "空闲内存 $(Get-WebStackFreeGB) GB，不到门槛 $($s.min_free_gb) GB"; check = $check } }
        Start-Sleep -Seconds 10
    }

    [IO.File]::WriteAllText($s.config_file, (($plan.lines -join "`n") + "`n"), [Text.UTF8Encoding]::new($false))
    # resource：小文本和字典，后端按工作目录找。逐个文件拷，已经在的不动。
    $resourceDst = Join-Path $s.run_dir 'resource'
    $copied = 0
    foreach ($file in Get-ChildItem -LiteralPath $s.resource_src -Recurse -File) {
        $target = Join-Path $resourceDst $file.FullName.Substring($s.resource_src.Length).TrimStart('\')
        if (Test-Path -LiteralPath $target) { continue }
        $dir = Split-Path -Parent $target
        if (-not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
        [IO.File]::Copy($file.FullName, $target, $false); $copied++
    }
    foreach ($dir in $plan.server_env.PLANT_ASSET_ROOT, $plan.server_env.AIOS_WRITER_LOCK_DIR) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
    Add-WebStackLog $s "===== 起：盯 [$($s.watch -join ', ')]，接口 $($check.facts.api)，数据库 $($check.facts.db)，后端 $($check.facts.programs.backend_version)$(if ($WatchPollSecs -gt 0) { "，跟库间隔 $WatchPollSecs 秒" } else { '' }) ====="
    foreach ($line in $check.masked_lines) { Add-WebStackLog $s "  $line" }

    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $dbEnv = [ordered]@{}
    foreach ($name in $plan.db_env.Keys) { $dbEnv[$name] = $plan.db_env[$name] }
    $dbEnv['SURREAL_USER'] = $script:WebStackDbUser
    $dbEnv['SURREAL_PASS'] = $secret
    # 登记的内容在起进程之前备好（两个进程那两项先空着）：起了进程之后只剩填进程号、写文件
    $record = [ordered]@{
        started_at      = (Get-Date).ToString('o')
        api             = $check.facts.api
        db              = $check.facts.db
        watch           = @($s.watch)
        poll_secs       = $WatchPollSecs
        project_path    = $check.facts.project_path
        run_dir         = $s.run_dir
        backend_version = $check.facts.programs.backend_version
        backend_sha256  = $check.facts.programs.backend_sha256
        base_sha256     = $plan.base_sha256
        logs            = [ordered]@{ backend = "backend-$stamp.log"; backend_err = "backend-$stamp.err"; database = "database-$stamp.log"; database_err = "database-$stamp.err" }
        server          = $null
        database        = $null
    }
    $database = Start-WebStackProcess -Exe $s.db_exe -Arguments $plan.db_args -Cwd $s.run_dir -Environment $dbEnv `
        -StdOut (Join-Path $s.run_dir "database-$stamp.log") -StdErr (Join-Path $s.run_dir "database-$stamp.err")
    # 数据库一起来就登记（后端那一项还空着）：这之后不管断在哪一步——下面等它开始监听的 60 秒里脚本被中断也算——
    # -Stop 和下一次起都认得这个进程、停得了它。登记写不下来就把它停掉、不起。
    try {
        $record.database = [ordered]@{ pid = $database.Id; exe = $s.db_exe; started = $database.StartTime.ToString('o') }
        Save-WebStackRecord -Settings $s -Record $record
    }
    catch {
        $why = $_.Exception.Message
        Stop-Process -Id $database.Id -Force -ErrorAction SilentlyContinue
        try { Add-WebStackLog $s "数据库进程 $($database.Id) 起来了，但登记写不下来：$why；已停掉" } catch { }
        return [pscustomobject]@{ started = $false; reason = "数据库起来了，但登记写不下来：$why；刚起的数据库已停掉"; check = $check }
    }
    $dbDeadline = (Get-Date).AddSeconds(60)
    while (-not @(Get-WebStackListeners $s.db_port).Count) {
        if ($database.HasExited) { Add-WebStackLog $s "数据库一起就退了（退出码 $($database.ExitCode)）"; return [pscustomobject]@{ started = $false; reason = "数据库一起就退了（退出码 $($database.ExitCode)），看 $($s.run_dir)\database-$stamp.err"; check = $check } }
        if ((Get-Date) -gt $dbDeadline) { Stop-Process -Id $database.Id -Force -ErrorAction SilentlyContinue; Add-WebStackLog $s '60 秒内数据库没有开始监听，已停掉'; return [pscustomobject]@{ started = $false; reason = '60 秒内数据库没有开始监听，已停掉'; check = $check } }
        Start-Sleep -Milliseconds 300
    }
    $server = $null
    try {
        $server = Start-WebStackProcess -Exe $s.server_exe -Cwd $s.run_dir -Environment $plan.server_env `
            -StdOut (Join-Path $s.run_dir "backend-$stamp.log") -StdErr (Join-Path $s.run_dir "backend-$stamp.err")
        $record.server = [ordered]@{ pid = $server.Id; exe = $s.server_exe; started = $server.StartTime.ToString('o') }
        Save-WebStackRecord -Settings $s -Record $record
    }
    catch {
        # 后端没起来，或者起来了但补记不下来：两个进程都不留（没补记上的后端留着就成了没人认领的进程）。
        $why = $_.Exception.Message
        $what = if ($server) { "后端进程 $($server.Id) 起来了，但登记补记不下来" } else { '后端起不来' }
        if ($server) { Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue }
        Stop-Process -Id $database.Id -Force -ErrorAction SilentlyContinue
        try { Add-WebStackLog $s "${what}：$why；刚起的$(if ($server) { '后端和' })数据库进程 $($database.Id) 已停掉" } catch { }
        return [pscustomobject]@{ started = $false; reason = "${what}：$why；刚起的$(if ($server) { '后端和' })数据库已停掉"; check = $check }
    }
    Add-WebStackLog $s "数据库进程 $($database.Id)，后端进程 $($server.Id)；拷了 resource $copied 个文件"
    return [pscustomobject]@{ started = $true; reason = ''; check = $check; record = $record; resource_copied = $copied }
}

function Stop-WebStack {
    <#
        停两台进程（先后端、后数据库）。只停 stack.json 里记的进程，停之前核对程序路径和启动时刻；对不上的一个不动，说明原因。
        停完等端口放出来。返回停了谁、没动谁、端口空了没有。
    #>
    param([Parameter(Mandatory)]$Settings, [int]$WaitSeconds = 30)
    $s = $Settings
    $state = Get-WebStackState -Settings $s
    $stopped = [Collections.Generic.List[string]]::new()
    $skipped = [Collections.Generic.List[string]]::new()
    foreach ($pair in @(@('后端', $state.server), @('数据库', $state.database))) {
        $name = $pair[0]; $entry = $pair[1]
        if (-not $entry.alive) { $skipped.Add("$name：$($entry.why)"); continue }
        if (-not $entry.ours) { $skipped.Add("$name 进程 $($entry.pid) 不动：$($entry.why)"); continue }
        Stop-Process -Id $entry.pid -Force -ErrorAction SilentlyContinue
        try { Wait-Process -Id $entry.pid -Timeout 20 -ErrorAction SilentlyContinue } catch { }
        $stopped.Add("$name 进程 $($entry.pid)")
    }
    $deadline = (Get-Date).AddSeconds($WaitSeconds)
    while ((@(Get-WebStackListeners $s.api_port).Count -or @(Get-WebStackListeners $s.db_port).Count) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 300 }
    $free = (-not @(Get-WebStackListeners $s.api_port).Count -and -not @(Get-WebStackListeners $s.db_port).Count)
    if (Test-Path -LiteralPath $s.run_dir) { Add-WebStackLog $s "停：$(if ($stopped.Count) { $stopped -join '、' } else { '没有可停的' })$(if ($skipped.Count) { '；没动：' + ($skipped -join '；') } else { '' })；端口$(if ($free) { '都空了' } else { '还有进程在听' })" }
    return [pscustomobject]@{ stopped = @($stopped); skipped = @($skipped); ports_free = $free }
}

function Invoke-WebStackApi {
    # 只对这台后端（本机回环 + 配的接口端口）发请求，不走代理。端口要是现网的，直接抛错，一个请求都不发。
    param([Parameter(Mandatory)]$Settings, [Parameter(Mandatory)][string]$Path, [string]$Method = 'GET', $Body = $null, [int]$TimeoutSec = 20)
    $deny = Get-WebDenyList
    if (@($deny.LivePorts | ForEach-Object { [int]$_ }) -contains [int]$Settings.api_port) { throw '接口端口配成了现网端口，不发请求' }
    if (-not $Path.StartsWith('/')) { throw "接口路径要以 / 开头：$Path" }
    $params = @{ Uri = "http://127.0.0.1:$($Settings.api_port)$Path"; Method = $Method; TimeoutSec = $TimeoutSec; SkipHttpErrorCheck = $true; NoProxy = $true }
    if ($null -ne $Body) { $params.Body = ($Body | ConvertTo-Json -Depth 10 -Compress); $params.ContentType = 'application/json' }
    $response = Invoke-WebRequest @params
    $parsed = $null
    try { $parsed = $response.Content | ConvertFrom-Json -Depth 50 } catch { $parsed = $null }
    return [pscustomobject]@{ status = [int]$response.StatusCode; body = $parsed; text = [string]$response.Content }
}

function Get-WebStackLevels {
    # 三个水位：库文件到了哪个会话（file）、数据跟到了哪个会话（applied）、模型跟到了哪个会话（model）。只返回盯着的那几个库。
    param([Parameter(Mandatory)]$Settings)
    $r = Invoke-WebStackApi -Settings $Settings -Path '/api/v1/dbnums'
    if ($r.status -ne 200 -or -not $r.body) { throw "读不到水位（HTTP $($r.status)）" }
    $rows = @($r.body.dbnums)
    return , @(foreach ($dbnum in $Settings.watch) {
            $row = $rows | Where-Object { [int]$_.dbnum -eq $dbnum } | Select-Object -First 1
            if (-not $row) { [ordered]@{ dbnum = $dbnum; known = $false }; continue }
            [ordered]@{
                dbnum = $dbnum; known = $true
                file = $row.file_latest_sesno; applied = $row.applied_sesno; model = $row.model_sesno
                initialized = $row.initialized; excluded = $row.excluded
                excluded_reason = $(if ($row.PSObject.Properties['excluded_reason']) { $row.excluded_reason } else { $null })
                model_verdict = $(if ($row.PSObject.Properties['model_verdict']) { $row.model_verdict } else { $null })
                model_source = $(if ($row.PSObject.Properties['model_source']) { $row.model_source } else { $null })
            }
        })
}

function Wait-WebStackReady {
    <#
        等后端就绪。-Level api：接口能答；applied：盯着的库都初始化完、数据水位等于文件水位；model（缺省）：模型水位也等于文件水位。
        后端进程不在了立刻返回。返回 ready、等了多少秒、最后一次读到的水位、接口第一次能答是第几秒。
    #>
    param(
        [Parameter(Mandatory)]$Settings, [ValidateSet('api', 'applied', 'model')][string]$Level = 'model',
        [int]$TimeoutSec = 900, [int]$PollSec = 3
    )
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $apiAt = $null; $levels = @(); $why = ''
    while ($true) {
        $state = Get-WebStackState -Settings $Settings
        if (-not $state.server.ours) { $why = "后端进程不在了（$($state.server.why)）"; break }
        # 这一轮的情况每轮重记：接口头几秒连不上的那句报错，不带到后面的轮次里去
        $failed = ''; $behind = ''
        try {
            $levels = Get-WebStackLevels -Settings $Settings
            if ($null -eq $apiAt) { $apiAt = [math]::Round($clock.Elapsed.TotalSeconds, 1) }
            $ok = $true
            if ($Level -ne 'api') {
                foreach ($row in $levels) {
                    if (-not $row.known -or -not $row.initialized -or $row.excluded) {
                        $ok = $false
                        $behind = "库 $($row.dbnum) " + $(if (-not $row.known) { '后端还不认识' } elseif ($row.excluded) { '被后端排除了' } else { '还没初始化完' })
                        break
                    }
                    if ($null -eq $row.file -or [string]$row.applied -ne [string]$row.file) { $ok = $false; $behind = "库 $($row.dbnum) 的数据水位 $($row.applied) 还没到文件水位 $($row.file)"; break }
                    if ($Level -eq 'model' -and [string]$row.model -ne [string]$row.file) { $ok = $false; $behind = "库 $($row.dbnum) 的模型水位 $($row.model) 还没到文件水位 $($row.file)"; break }
                }
            }
            if ($ok) { return [pscustomobject]@{ ready = $true; level = $Level; seconds = [math]::Round($clock.Elapsed.TotalSeconds, 1); api_at = $apiAt; levels = $levels; why = '' } }
        }
        catch { $failed = $_.Exception.Message }
        if ($clock.Elapsed.TotalSeconds -ge $TimeoutSec) {
            $why = "等到时限（$TimeoutSec 秒）：" + $(if ($failed) { "最后一次读水位出错——$failed" } elseif ($behind) { $behind } else { '水位还没齐' })
            break
        }
        Start-Sleep -Seconds $PollSec
    }
    return [pscustomobject]@{ ready = $false; level = $Level; seconds = [math]::Round($clock.Elapsed.TotalSeconds, 1); api_at = $apiAt; levels = $levels; why = $why }
}

function Get-WebStackConnections {
    # 两台进程现在的 TCP 监听和连接：给「没有一条连到现网端口、没有一条出本机」作证。只看操作系统的连接表，不发任何请求。
    param([Parameter(Mandatory)]$Settings)
    $deny = Get-WebDenyList
    $livePorts = @($deny.LivePorts | ForEach-Object { [int]$_ })
    $state = Get-WebStackState -Settings $Settings
    $rows = [Collections.Generic.List[object]]::new()
    foreach ($pair in @(@('server', $state.server), @('database', $state.database))) {
        if (-not $pair[1].ours) { continue }
        foreach ($c in @(Get-NetTCPConnection -OwningProcess $pair[1].pid -ErrorAction SilentlyContinue)) {
            $listening = ([string]$c.State -eq 'Listen')
            $loopback = ([string]$c.RemoteAddress -in '127.0.0.1', '::1')
            # Bound：绑了本地端口、既没在听也没连出去的套接字（远端是 0.0.0.0:0）。没有对端、接不了连接，不算连接也不算监听，单列出来。
            $noPeer = ([string]$c.State -eq 'Bound' -and [string]$c.RemoteAddress -in '0.0.0.0', '::' -and [int]$c.RemotePort -eq 0)
            $flag = ''
            if ($listening) { if ([string]$c.LocalAddress -notin '127.0.0.1', '::1') { $flag = 'listen-not-loopback' } }
            elseif ($noPeer) { $flag = '' }
            elseif (-not $loopback) { $flag = 'outside' }
            elseif ($livePorts -contains [int]$c.RemotePort) { $flag = 'live-port' }
            $rows.Add([ordered]@{ who = $pair[0]; pid = $pair[1].pid; state = [string]$c.State; local = "$($c.LocalAddress):$($c.LocalPort)"; remote = "$($c.RemoteAddress):$($c.RemotePort)"; flag = $flag; no_peer = $noPeer })
        }
    }
    return [pscustomobject]@{
        rows = @($rows); flagged = @($rows | Where-Object { $_.flag })
        listen = @($rows | Where-Object { $_.state -eq 'Listen' }); no_peer = @($rows | Where-Object { $_.no_peer })
    }
}
