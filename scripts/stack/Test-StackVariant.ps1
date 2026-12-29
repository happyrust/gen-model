# 供 New-StackRelease.ps1 点源。只读二进制，避免执行来源中的程序。
function Read-StackMarker([string]$Text, [string]$Key, [string]$Pattern) {
    $values = @([regex]::Matches($Text, "$Key=([^\x00]{0,128})\x00") |
        ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique -CaseSensitive)
    if ($values.Count -ne 1 -or $values[0] -cnotmatch "^($Pattern)$") {
        Fail "$Key 构建标记缺失、冲突或格式错误，请按文档重新编译"
    }
    return $values[0]
}

function Get-StackVariantIdentity([string]$Kind, $Config) {
    $branch = if ($Kind -eq 'hh') { 'hh-develop' } else { 'develop' }
    $repo = [string](Opt $Config 'rs_server_repo' '')
    if (-not $repo -or -not (Test-Path -LiteralPath $repo -PathType Container)) {
        Fail "variants.$Kind.rs_server_repo 必须指向有 origin/$branch 的 rs-server 仓库"
    }
    $ref = "refs/remotes/origin/$branch"
    $commit = git -C $repo rev-parse --verify --quiet "$ref^{commit}"
    if ($LASTEXITCODE -ne 0 -or $commit -cnotmatch '^[0-9a-f]{40}$') {
        Fail "找不到 origin/$branch，请先在 rs-server 仓库运行 git fetch origin"
    }
    $rs = Get-Source 'rs_server_exe'
    $backend = Get-Source 'backend_exe'
    [void](Get-Source 'rs_server_resource')
    $assets = Get-Source 'rs_server_assets'
    if (-not (Test-Path -LiteralPath (Join-Path $assets 'metadata\index.html') -PathType Leaf)) {
        Fail "variants.$Kind.rs_server_assets 缺少 metadata/index.html，请先构建同一提交的元数据网页"
    }
    $rsHash = (Get-FileHash -LiteralPath $rs -Algorithm SHA256).Hash.ToLowerInvariant()
    $latin1 = [Text.Encoding]::GetEncoding(28591)
    $text = $latin1.GetString([IO.File]::ReadAllBytes($rs))
    $actual = Read-StackMarker $text 'rs-server-commit' '[0-9a-f]{40}'
    if ($actual -cne $commit) { Fail "rs-server 提交 $actual 与 origin/$branch 的 $commit 不符" }
    $rsVersion = Read-StackMarker $text 'rs-server-version' '\d+\.\d+\.\d+'
    # 当前 rs-server 只在核化编译时注册此路由，提交号相同仍可能选错 feature。
    if ($text.Contains('/get_gy_bran_data_excel') -ne ($Kind -eq 'hh')) {
        Fail "rs-server 的核化 Excel 路由与 $Kind 不符，请检查编译特性"
    }
    $backendHash = (Get-FileHash -LiteralPath $backend -Algorithm SHA256).Hash.ToLowerInvariant()
    $text = $latin1.GetString([IO.File]::ReadAllBytes($backend))
    $backendKind = Read-StackMarker $text 'aios-project-variant' 'hd|hh'
    if ($backendKind -ne $Kind) { Fail "模型后端为 $backendKind，与 $Kind 不符" }
    $build = (Read-StackMarker $text 'aios-package-build' '\d+\.\d+\.\d+/[0-9a-f]{12,40}/(true|false)').Split('/')
    # Binaries carry an abbreviated revision. Expand it only from the clean
    # checkout that produced this binary, never from a free-form version label.
    $backendRevision = $build[1]
    $backendRepo = [string](Opt $Config 'backend_repo' '')
    if ($backendRepo) {
        if (-not (Test-Path -LiteralPath $backendRepo -PathType Container)) {
            Fail "variants.$Kind.backend_repo 目录不存在"
        }
        $head = [string](& git -C $backendRepo rev-parse --verify HEAD 2>$null)
        if ($LASTEXITCODE -ne 0 -or $head -cnotmatch '^[0-9a-f]{40}$' -or
            -not $head.StartsWith($backendRevision, [StringComparison]::Ordinal)) {
            Fail '模型后端内嵌提交与 backend_repo 的 HEAD 不一致'
        }
        $unique = [string](& git -C $backendRepo rev-parse --verify --quiet "$backendRevision^{commit}" 2>$null)
        if ($LASTEXITCODE -ne 0 -or $unique -cne $head) { Fail '模型后端提交号不能唯一解析' }
        $changed = @(& git -C $backendRepo status --porcelain 2>$null)
        if ($LASTEXITCODE -ne 0 -or $changed.Count -or $build[2] -ne 'false') {
            Fail '生成完整提交号需要干净的模型后端构建及检出目录'
        }
        $backendRevision = $head
    }
    return @{
        rs = [ordered]@{
            id = 'rs-server'; title = '中台与元数据网页 rs-server'; path = 'bin/rs-server.exe'
            repo = 'rs-server'; branch = $branch; commit = $commit; variant = $Kind
            version = $rsVersion; source = "rs-server $branch @ $commit ($Kind)"
            sha256 = $rsHash; dirty = $false
        }
        backend = [ordered]@{
            id = 'backend'; title = '模型服务'; path = 'bin/aios-database.exe'
            repo = 'gen-model'; commit = $backendRevision; variant = $Kind
            version = $build[0]; source = "gen-model @ $($build[1]) (project_$Kind)"
            sha256 = $backendHash; dirty = $build[2] -eq 'true'
        }
    }
}
