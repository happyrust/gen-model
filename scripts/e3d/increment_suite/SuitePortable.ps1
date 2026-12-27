#requires -Version 7
<#
.SYNOPSIS
    项目无关 PML 增量测试的目标配置解析、阶段标记、便携宏静态契约与业务库完整性工具。
    由 Invoke-SuiteMacro.ps1、Run-PortableIncrement.ps1 与 New-SuiteReplayCase.ps1 点源引入。
#>

$script:PortableAllowedPhases = @(
    'preflight', 'init', 'baseline', 'apply', 'restore', 'teardown', 'probe', 'export', 'revert', 'admin'
)

$script:PortableAllowedPlaceholders = @(
    'SC_SOURCE', 'SC_OWNER', 'SC_COPY', 'SC_MEMBER', 'SC_PARENT', 'SC_PROJECT', 'SC_EXTRA',
    'LOG_PATH', 'WORLD_REFNO', 'WORLD_REFNO_2', 'RUN_PREFIX', 'RUN_PREFIX_LOWER', 'RUN_PREFIX_STEM', 'SITE_ORIGIN',
    'DB_TEAM', 'DB_NAME', 'DB_NO', 'DB_TEAM_2', 'DB_NAME_2', 'DB_NO_2', 'MDB_NAME', 'TARGET_DB', 'TARGET_DB_2'
)

function Resolve-SuiteLocalConfigPath {
    param(
        [string]$LocalConfig,
        [Parameter(Mandatory)][string]$RepoRoot
    )
    if ($LocalConfig) { return $LocalConfig }
    if ($env:INCR_SUITE_LOCAL_CONFIG) { return $env:INCR_SUITE_LOCAL_CONFIG }
    return (Join-Path $RepoRoot 'output\increment-suite\local.json')
}

function Split-SuiteStepPhase {
    param(
        [Parameter(Mandatory)][string]$Spec,
        [string]$FallbackPhase = ''
    )
    if ($Spec -match '^phase=([a-z]+):(.+)$') {
        $phase = $Matches[1]
        if ($phase -notin $script:PortableAllowedPhases) {
            throw "不支持的阶段标记 phase=$phase（允许：$($script:PortableAllowedPhases -join ', ')）"
        }
        return [pscustomobject]@{
            phase = $phase
            spec  = $Matches[2]
        }
    }
    return [pscustomobject]@{
        phase = $FallbackPhase
        spec  = $Spec
    }
}

function Resolve-SuiteStepPhase {
    param(
        [string]$ExplicitPhase,
        [Parameter(Mandatory)][string]$Kind,
        [Parameter(Mandatory)][string]$Spec
    )
    if ($ExplicitPhase) { return $ExplicitPhase }
    if ($Kind -eq 'export') { return 'export' }
    if ($Kind -eq 'revert') { return 'revert' }
    if ($Spec -match '^adm:') { return 'admin' }
    $clean = ($Spec -replace '^adm:', '') -replace '@(?:[0-9+]+|primary|secondary|both)$', ''
    $leaf = ([IO.Path]::GetFileName($clean)).ToLowerInvariant()
    if ($leaf -match '^(init|setup)') { return 'init' }
    if ($leaf -match '^teardown') { return 'teardown' }
    if ($leaf -match '_apply\.mac$') { return 'apply' }
    if ($leaf -match '_restore\.mac$') { return 'restore' }
    if ($leaf -match '^(probe|capture|verify)_|_probe\.mac$') { return 'probe' }
    if ($Kind -eq 'write') { return 'apply' }
    return 'probe'
}

function Test-PortableMacroContract {
    param(
        [Parameter(Mandatory)][string]$TemplateText,
        [Parameter(Mandatory)][string]$Label,
        [ValidateSet('design', 'admin')][string]$Mode = 'design',
        [switch]$AllowMultiSave,
        [switch]$AllowSessionRewrite,
        [switch]$NoDoneMarker
    )
    $problems = [System.Collections.Generic.List[string]]::new()
    $lines = $TemplateText -split "`r?`n"
    $saves = 0
    $logOpens = 0
    $logCloses = 0
    $hasDone = $false
    $leaf = ([IO.Path]::GetFileName(($Label -replace '@(?:[0-9+]+|primary|secondary|both)$', ''))).ToLowerInvariant()
    $isProbe = ($leaf -match '^(probe|capture|verify)_' -or $leaf -match '_probe\.mac$' -or $leaf -match '_nosave')

    for ($i = 0; $i -lt $lines.Count; $i++) {
        $lineNo = $i + 1
        $trimmed = $lines[$i].Trim()
        if (-not $trimmed -or $trimmed.StartsWith('--')) { continue }

        if ($trimmed.Contains('{{WORLD_ANCHOR}}')) {
            $problems.Add("${Label}:${lineNo} [no_world_anchor] 便携模式禁止使用 {{WORLD_ANCHOR}}，须改用 ={{WORLD_REFNO}}")
        }

        foreach ($m in [regex]::Matches($trimmed, '\{\{([A-Z0-9_]+)\}\}')) {
            $phName = $m.Groups[1].Value
            if ($phName -eq 'WORLD_ANCHOR') { continue }
            $ok = ($phName -in $script:PortableAllowedPlaceholders) -or $phName.StartsWith('CATA_') -or $phName.StartsWith('UDA_')
            if (-not $ok) {
                $problems.Add("${Label}:${lineNo} [allowed_placeholders] 未登记的便携占位符 {{$phName}}")
            }
        }

        foreach ($m in [regex]::Matches($trimmed, '(?:^|[\s(,''"])=(\d+)/(\d+)(?=$|[\s),''"])')) {
            if ($m.Groups[1].Value -ne '0' -or $m.Groups[2].Value -ne '0') {
                $problems.Add("${Label}:${lineNo} [no_hardcoded_refno] 禁止硬编码 refno =$($m.Groups[1].Value)/$($m.Groups[2].Value)")
            }
        }

        if ($trimmed.StartsWith('/')) {
            $token = ($trimmed -split '\s+')[0]
            $okNav = $token.StartsWith('{{RUN_PREFIX}}') -or $token.StartsWith('{{RUN_PREFIX_LOWER}}') -or $token.StartsWith('/Copy-of-{{RUN_PREFIX_STEM}}-') -or $token.StartsWith('{{CATA_') -or $token.StartsWith('{{MDB_NAME}}') -or $token -eq '/*'
            if (-not $okNav) {
                $problems.Add("${Label}:${lineNo} [no_prod_navigation] 禁止直接导航到非前缀元素 $token")
            }
        }

        if ($trimmed -match '(?i)^COPY\s+(?:[A-Z0-9_]+\s+)?(/[^\s]+|\{\{[^\s]+)') {
            $copyTarget = $Matches[1]
            $okCopy = $copyTarget.StartsWith('{{RUN_PREFIX}}') -or $copyTarget.StartsWith('{{RUN_PREFIX_LOWER}}') -or $copyTarget.StartsWith('/Copy-of-{{RUN_PREFIX_STEM}}-') -or $copyTarget.StartsWith('{{CATA_')
            if (-not $okCopy) {
                $problems.Add("${Label}:${lineNo} [no_prod_copy] 禁止 COPY 非前缀元素 $copyTarget")
            }
        }

        if ($Mode -eq 'design' -and $trimmed -match '(?i)^(QUIT|FINISH)\b') {
            $problems.Add("${Label}:${lineNo} [no_session_exit] DESIGN 宏不得自带 QUIT / FINISH")
        }
        elseif ($Mode -eq 'admin') {
            if ($trimmed -match '(?i)^QUIT\b') {
                $problems.Add("${Label}:${lineNo} [no_session_exit] ADMIN 宏严禁使用 QUIT（会挂起 Administration 1.8）")
            }
            if ($trimmed -match '(?i)^CREATE\s+DB\b' -and $trimmed -notmatch '(?i)\bDBNO\b') {
                $problems.Add("${Label}:${lineNo} [admin_explicit_dbno] CREATE DB 必须显式指定 DBNO")
            }
        }

        if (-not $AllowSessionRewrite -and $trimmed -match '(?i)^(MERGE|PURGE|COMPACT)\b') {
            $problems.Add("${Label}:${lineNo} [no_session_rewrite] 含 MERGE / PURGE / COMPACT")
        }

        if ($trimmed -match '(?i)^(SAVEWORK\b|SAVE\s+WORK\b)') {
            $saves++
            if ($isProbe) {
                $problems.Add("${Label}:${lineNo} [probe_no_savework] 只读探针不得包含 SAVEWORK")
            }
        }

        if ($trimmed -match '(?i)^ALPHA\s+LOG\s+END\b') { $logCloses++ }
        elseif ($trimmed -match '(?i)^ALPHA\s+LOG\s+"') { $logOpens++ }

        if ($trimmed -match '^\$P\s+(\S+-DONE)\s*$') { $hasDone = $true }
    }

    if ($Mode -eq 'design' -and $saves -gt 1 -and -not $AllowMultiSave) {
        $problems.Add("${Label}:1 [single_savework] SAVEWORK 有 $saves 句，便携写步每宏至多 1 句")
    }
    if ($logOpens -lt 1 -or $logOpens -ne $logCloses) {
        $problems.Add("${Label}:1 [paired_alpha_log] ALPHA LOG 未成对（开 $logOpens 关 $logCloses）")
    }
    if (-not $hasDone -and -not $NoDoneMarker) {
        $problems.Add("${Label}:1 [done_sentinel] 缺少 `$P ...-DONE 结束哨兵")
    }

    return @($problems)
}

function Get-E3dDbContentSha256 {
    param([Parameter(Mandatory)][string]$FilePath)
    # E3D maintains two 4-byte big-endian DABACON page-0 counters without modifying any session,
    # claim, or element data:
    # - 380..383: open/access counter bumped when DESIGN/ADMIN mounts an MDB (e.g. /ALL)
    # - 384..387: project-wide ADMIN EXPUNGE epoch counter bumped when (1,267) triggers EXPUNGE
    # Mask only those 8 bytes on >=2048-byte DB files so header bytes (0..379, 388..2047)
    # and 100% of data pages (2048..EOF) remain strictly hash-verified.
    $fs = [IO.File]::OpenRead($FilePath)
    try {
        $len = $fs.Length
        $hasher = [System.Security.Cryptography.IncrementalHash]::CreateHash([System.Security.Cryptography.HashAlgorithmName]::SHA256)
        try {
            $buf = New-Object byte[] 65536
            $offset = [long]0
            while ($true) {
                $read = $fs.Read($buf, 0, $buf.Length)
                if ($read -le 0) { break }
                if ($len -ge 2048 -and $offset -lt 388 -and ($offset + $read) -gt 380) {
                    $maskStart = [Math]::Max(380, $offset)
                    $maskEnd = [Math]::Min(388, $offset + $read)
                    for ($p = $maskStart; $p -lt $maskEnd; $p++) {
                        $buf[$p - $offset] = 0
                    }
                }
                $hasher.AppendData($buf, 0, $read)
                $offset += $read
            }
            return [Convert]::ToHexString($hasher.GetHashAndReset())
        }
        finally {
            $hasher.Dispose()
        }
    }
    finally {
        $fs.Dispose()
    }
}

function Get-BusinessDbFileHashes {
    param(
        [Parameter(Mandatory)][string]$ProjectDir,
        [Parameter(Mandatory)][string]$ProjectCode,
        [int[]]$ExcludeDbnums = @()
    )
    $hashes = [ordered]@{}
    $codeDir = Join-Path $ProjectDir ("$($ProjectCode.ToLowerInvariant())000")
    if (-not (Test-Path -LiteralPath $codeDir -PathType Container)) {
        throw "业务库目录不存在，无法校验业务库 SHA256：$codeDir"
    }
    $numPattern = "(?i)^$([regex]::Escape($ProjectCode))(\d+)(?:_|\.)"
    foreach ($file in (Get-ChildItem -LiteralPath $codeDir -File | Sort-Object Name)) {
        # Only hash numbered data DB files; exclude project control DBs (sys/com/misc) touched by ADMIN/session login.
        if ($file.Name -notmatch $numPattern) { continue }
        $dbNumInt = [int]$Matches[1]
        if ($dbNumInt -in $ExcludeDbnums) { continue }
        $hashes[$file.Name] = Get-E3dDbContentSha256 -FilePath $file.FullName
    }
    return $hashes
}

function Compare-BusinessDbFileHashes {
    param(
        [Parameter(Mandatory)]$Before,
        [Parameter(Mandatory)]$After
    )
    $diffs = [System.Collections.Generic.List[string]]::new()
    foreach ($k in $Before.Keys) {
        if (-not $After.Contains($k)) {
            $diffs.Add("业务库文件缺失：$k")
        }
        elseif ($Before[$k] -ne $After[$k]) {
            $diffs.Add("业务库文件 SHA256 变化：$k ($($Before[$k].Substring(0,12)) -> $($After[$k].Substring(0,12)))")
        }
    }
    foreach ($k in $After.Keys) {
        if (-not $Before.Contains($k)) {
            $diffs.Add("业务库目录出现非预期新增文件：$k")
        }
    }
    return @($diffs)
}

function Resolve-TargetExecutionContext {
    param(
        [Parameter(Mandatory)]$Config,
        [Parameter(Mandatory)][string]$TargetName,
        [string]$MdbOverride = '',
        [int]$DbnumOverride = 0,
        [string]$RunPrefixOverride = '',
        [string]$SiteOriginOverride = '',
        [string]$WorldRefnoOverride = '',
        [switch]$ConfirmHostMode,
        [switch]$CheckOnly
    )
    if (-not $Config.PSObject.Properties['targets'] -or -not $Config.targets) {
        throw "本机配置没有 targets 节点，无法使用 -Target $TargetName"
    }
    $entryProp = $Config.targets.PSObject.Properties[$TargetName]
    if (-not $entryProp) {
        $avail = @($Config.targets.PSObject.Properties.Name) -join '、'
        throw "本机配置 targets 里没有 '$TargetName'（有：$avail）"
    }
    $t = $entryProp.Value
    $mode = if ($t.PSObject.Properties['mode'] -and $t.mode) { ([string]$t.mode).ToLowerInvariant() } else { '' }
    if ($mode -notin @('host', 'dedicated')) {
        throw "目标 '$TargetName' 的 mode 必须是 'host' 或 'dedicated'，当前为 '$mode'"
    }
    $root = ([string]$t.root).TrimEnd('\')
    if (-not $root) { throw "目标 '$TargetName' 缺少 root" }
    $projectName = [string]$t.project_name
    $projectCode = [string]$t.project_code
    if (-not $projectName -or -not $projectCode) {
        throw "目标 '$TargetName' 缺少 project_name 或 project_code"
    }
    $projectDir = Join-Path $root $projectName
    if (-not $CheckOnly -and -not (Test-Path -LiteralPath $projectDir -PathType Container)) {
        throw "目标项目目录不存在：$projectDir"
    }
    $evarBat = Join-Path $projectDir "evars$projectName.bat"
    if (-not $CheckOnly -and -not (Test-Path -LiteralPath $evarBat -PathType Leaf)) {
        throw "目标项目缺少环境变量脚本：$evarBat"
    }

    if ($mode -eq 'host') {
        $confirmed = $ConfirmHostMode -or ($t.PSObject.Properties['host_mode_confirmed'] -and [bool]$t.host_mode_confirmed)
        if (-not $CheckOnly -and -not $confirmed) {
            throw "目标 '$TargetName' 使用宿主库模式（会在目标库永久追加测试会话），请先在目标配置设 host_mode_confirmed=true 或显式传 -ConfirmHostMode"
        }
    }

    $mdb = if ($MdbOverride) { $MdbOverride } elseif ($t.PSObject.Properties['mdb'] -and $t.mdb) { [string]$t.mdb } else { '/ALL' }
    if ($mdb -notmatch '^/[A-Za-z0-9_/-]+\z') {
        throw "目标 '$TargetName' 的 mdb 非法：$mdb"
    }
    $probeMdb = $mdb
    $defaultDbnum = if ($DbnumOverride) { $DbnumOverride } elseif ($t.PSObject.Properties['default_dbnum'] -and $t.default_dbnum) { [int]$t.default_dbnum } else { 0 }

    $dedicated = $null
    if ($mode -eq 'dedicated') {
        if (-not $t.PSObject.Properties['dedicated'] -or -not $t.dedicated) {
            throw "专用库目标 '$TargetName' 缺少 dedicated 配置块（team / db_name / dbno / mdb）"
        }
        $d = $t.dedicated
        foreach ($req in @('team', 'db_name', 'dbno')) {
            if (-not $d.PSObject.Properties[$req] -or -not $d.$req) {
                throw "专用库目标 '$TargetName' 的 dedicated.$req 必须显式指定"
            }
        }
        $dedTeam = [string]$d.team
        $dedName = [string]$d.db_name
        if ($dedTeam -notmatch '^[A-Za-z][A-Za-z0-9_-]*\z' -or $dedName -notmatch '^[A-Za-z][A-Za-z0-9_-]*\z') {
            throw "专用库目标 '$TargetName' 的 team/db_name 含非法字符：$dedTeam / $dedName"
        }
        $dedDbno = [int]$d.dbno
        if ($dedDbno -lt 1 -or $dedDbno -gt 7000) { throw "专用库目标 '$TargetName' 的 dedicated.dbno 必须在 1..7000 范围内（E3D (1,252) 限制），当前为 $dedDbno" }
        $dedMdb = if ($MdbOverride) { $MdbOverride } elseif ($d.PSObject.Properties['mdb'] -and $d.mdb) { [string]$d.mdb } else { $mdb }
        if ($dedMdb -notmatch '^/[A-Za-z0-9_/-]+\z') {
            throw "专用库目标 '$TargetName' 的 dedicated.mdb 非法：$dedMdb"
        }
        $mdb = $dedMdb
        $dedicated = [pscustomobject]@{
            team    = $dedTeam
            db_name = $dedName
            dbno    = $dedDbno
            mdb     = $dedMdb
            keep_db = ($d.PSObject.Properties['keep_db'] -and [bool]$d.keep_db)
        }
        if (-not $defaultDbnum) { $defaultDbnum = $dedDbno }
    }

    $dedicatedSecondary = $null
    if ($t.PSObject.Properties['dedicated_secondary'] -and $null -ne $t.dedicated_secondary) {
        if ($mode -ne 'dedicated') {
            throw "目标 '$TargetName' 仅 dedicated 模式支持 dedicated_secondary，当前 mode='$mode'"
        }
        $ds = $t.dedicated_secondary
        foreach ($req in @('team', 'db_name', 'dbno')) {
            if (-not $ds.PSObject.Properties[$req] -or -not $ds.$req) {
                throw "专用库目标 '$TargetName' 的 dedicated_secondary.$req 必须显式指定"
            }
        }
        $secTeam = [string]$ds.team
        $secName = [string]$ds.db_name
        if ($secTeam -notmatch '^[A-Za-z][A-Za-z0-9_-]*\z' -or $secName -notmatch '^[A-Za-z][A-Za-z0-9_-]*\z') {
            throw "专用库目标 '$TargetName' 的 dedicated_secondary team/db_name 含非法字符：$secTeam / $secName"
        }
        $secDbno = [int]$ds.dbno
        if ($secDbno -lt 1 -or $secDbno -gt 7000) {
            throw "专用库目标 '$TargetName' 的 dedicated_secondary.dbno 必须在 1..7000 范围内（E3D (1,252) 限制），当前为 $secDbno"
        }
        if ($secDbno -eq $dedicated.dbno) {
            throw "专用库目标 '$TargetName' 的 dedicated_secondary.dbno ($secDbno) 不能与 dedicated.dbno 相同"
        }
        if ("$secTeam/$secName" -ieq "$($dedicated.team)/$($dedicated.db_name)") {
            throw "专用库目标 '$TargetName' 的 dedicated_secondary ($secTeam/$secName) 不能与 dedicated 同名"
        }
        $secWorld = if ($ds.PSObject.Properties['world_refno'] -and $ds.world_refno) { [string]$ds.world_refno } else { "$($secDbno + 8192)/0" }
        if ($secWorld -notmatch '^\d+/\d+\z') {
            throw "目标 '$TargetName' 的 dedicated_secondary.world_refno 必须是 <w0>/<w1> 格式：$secWorld"
        }
        $dedicatedSecondary = [pscustomobject]@{
            team        = $secTeam
            db_name     = $secName
            dbno        = $secDbno
            world_refno = $secWorld
        }
    }

    $dbFiles = @{}
    if ($t.PSObject.Properties['dbs'] -and $t.dbs) {
        foreach ($p in $t.dbs.PSObject.Properties) {
            $rel = [string]$p.Value
            $dbFiles[[string]$p.Name] = if ([IO.Path]::IsPathRooted($rel)) { $rel } else { Join-Path $projectDir $rel }
        }
    }

    $worldRefno = if ($WorldRefnoOverride) { $WorldRefnoOverride } elseif ($t.PSObject.Properties['world_refno'] -and $t.world_refno) { [string]$t.world_refno } else { '' }
    if ($worldRefno -and $worldRefno -notmatch '^\d+/\d+\z') {
        throw "目标 '$TargetName' 的 world_refno 必须是 <w0>/<w1> 格式：$worldRefno"
    }
    $siteOrigin = if ($SiteOriginOverride) { $SiteOriginOverride } elseif ($t.PSObject.Properties['site_origin'] -and $t.site_origin) { [string]$t.site_origin } else { 'E 500000 N 500000 U 0' }
    if ($siteOrigin -notmatch '^[ENSWUD][ ]+-?\d+(?:\.\d+)?(?:[ ]+[ENSWUD][ ]+-?\d+(?:\.\d+)?){2}\z') {
        throw "目标 '$TargetName' 的 site_origin 必须是三轴坐标（如 'E 500000 N 500000 U 0'）：$siteOrigin"
    }
    $runPrefix = if ($RunPrefixOverride) { $RunPrefixOverride } elseif ($t.PSObject.Properties['run_prefix'] -and $t.run_prefix) { [string]$t.run_prefix } else { '/AIOS-PT-' + (Get-Date -Format 'yyyyMMddHHmmss') }
    if (-not $runPrefix.StartsWith('/')) { $runPrefix = '/' + $runPrefix }
    if ($runPrefix -notmatch '^/AIOS-PT-[A-Za-z0-9_-]{3,}\z') {
        throw "目标 '$TargetName' 的 run_prefix 必须满足 ^/AIOS-PT-[A-Za-z0-9_-]{3,}\z，禁止短前缀或通配符：$runPrefix"
    }
    $warnThreshold = if ($t.PSObject.Properties['host_session_warn_threshold'] -and $t.host_session_warn_threshold) { [int]$t.host_session_warn_threshold } else { 500 }

    $resolveOpt = {
        param([string]$PropName)
        if ($t.PSObject.Properties[$PropName] -and $t.$PropName) { return [string]$t.$PropName }
        if ($Config.PSObject.Properties[$PropName] -and $Config.$PropName) { return [string]$Config.$PropName }
        return ''
    }

    return [pscustomobject]@{
        source                      = 'target'
        mode                        = $mode
        name                        = $TargetName
        root                        = $root
        project_name                = $projectName
        project_code                = $projectCode
        project_dir                 = $projectDir
        mdb                         = $mdb
        probe_mdb                   = $probeMdb
        default_dbnum               = $defaultDbnum
        dbs                         = $dbFiles
        world_refno                 = $worldRefno
        site_origin                 = $siteOrigin
        run_prefix                  = $runPrefix
        dedicated                   = $dedicated
        dedicated_secondary         = $dedicatedSecondary
        has_dual_db                 = ($mode -eq 'dedicated' -and $null -ne $dedicatedSecondary)
        host_session_warn_threshold = $warnThreshold
        backend_url                 = (& $resolveOpt 'backend_url')
        surreal_url                 = (& $resolveOpt 'surreal_url')
        surreal_ns                  = (& $resolveOpt 'surreal_ns')
        surreal_db                  = (& $resolveOpt 'surreal_db')
        dboption_path               = (& $resolveOpt 'dboption_path')
        rvm_verify_exe              = (& $resolveOpt 'rvm_verify_exe')
    }
}

function Read-PortableManifest {
    param([Parameter(Mandatory)][string]$SuiteDir)
    $manifestPath = Join-Path $SuiteDir 'portable\portable-manifest.json'
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        throw "缺少便携套件清单：$manifestPath"
    }
    $m = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if (-not $m -or [int]$m.version -ne 1 -or -not $m.PSObject.Properties['cases'] -or $null -eq $m.cases) {
        throw "便携套件清单格式无效：$manifestPath"
    }
    $casesArr = @($m.cases)
    if ($casesArr.Count -eq 0) {
        throw "便携套件清单 cases 为空：$manifestPath"
    }
    $seenIds = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    foreach ($c in $casesArr) {
        if ($null -eq $c -or -not $c.PSObject.Properties['id'] -or -not [string]$c.id) {
            throw "便携套件清单存在缺少 id 的用例：$manifestPath"
        }
        $cid = [string]$c.id
        if (-not $seenIds.Add($cid)) {
            throw "便携套件清单存在重复用例 id '$cid'：$manifestPath"
        }
        $legs = if ($c.PSObject.Properties['legs'] -and $null -ne $c.legs) { @($c.legs | Where-Object { [string]$_ }) } else { @() }
        if ($legs.Count -eq 0) {
            throw "便携套件清单用例 '$cid' 缺少非空 legs：$manifestPath"
        }
    }
    return $m
}

function Parse-PortableProbeLog {
    param(
        [Parameter(Mandatory)][string[]]$LogLines,
        [switch]$RequireComplete,
        [switch]$RequireStru,
        [switch]$RequireSupp,
        [switch]$RequireCable
    )
    $raw = [ordered]@{}
    $hasCataDone = $false
    $hasUdaDone = $false
    $hasStruDone = $false
    $hasSuppDone = $false
    $hasCableDone = $false
    foreach ($line in $LogLines) {
        if ($line -match '[\r\n]') { throw "探针日志行含非法嵌入换行" }
        $trimmed = $line.Trim()
        if ($trimmed -eq 'PORTABLE-PROBE-CATA-DONE') { $hasCataDone = $true; continue }
        if ($trimmed -eq 'PORTABLE-PROBE-UDA-DONE') { $hasUdaDone = $true; continue }
        if ($trimmed -eq 'PORTABLE-PROBE-STRU-DONE') { $hasStruDone = $true; continue }
        if ($trimmed -eq 'PORTABLE-PROBE-SUPP-DONE') { $hasSuppDone = $true; continue }
        if ($trimmed -eq 'PORTABLE-PROBE-CABLE-DONE') { $hasCableDone = $true; continue }
        if ($trimmed -match '^PORTABLE-PROBE-(?:CATA|UDA|STRU|SUPP|CABLE)\s+([A-Z0-9_]+)=(.*)$') {
            $k = $Matches[1]
            $v = $Matches[2].Trim()
            $raw[$k] = $v
        }
    }
    if ($RequireComplete) {
        if (-not $hasCataDone -or -not $raw.Contains('CATA_FOUND') -or $raw['CATA_FOUND'] -notin @('0', '1')) {
            throw "目录探针日志不完整（缺少 PORTABLE-PROBE-CATA-DONE 或合法 CATA_FOUND=0|1），拒绝降级为无目录"
        }
        if (-not $hasUdaDone -or -not $raw.Contains('UDA_FOUND') -or $raw['UDA_FOUND'] -notin @('0', '1')) {
            throw "UDA 探针日志不完整（缺少 PORTABLE-PROBE-UDA-DONE 或合法 UDA_FOUND=0|1），拒绝降级为无 UDA"
        }
    }
    if ($RequireStru -and (-not $hasStruDone -or -not $raw.Contains('CATA_STRU_FOUND') -or $raw['CATA_STRU_FOUND'] -notin @('0', '1'))) {
        throw "结构目录探针日志不完整（缺少 PORTABLE-PROBE-STRU-DONE 或合法 CATA_STRU_FOUND=0|1），拒绝降级"
    }
    if ($RequireSupp -and (-not $hasSuppDone -or -not $raw.Contains('CATA_SUPP_FOUND') -or $raw['CATA_SUPP_FOUND'] -notin @('0', '1'))) {
        throw "支吊架目录探针日志不完整（缺少 PORTABLE-PROBE-SUPP-DONE 或合法 CATA_SUPP_FOUND=0|1），拒绝降级"
    }
    if ($RequireCable -and (-not $hasCableDone -or -not $raw.Contains('CATA_CABLE_FOUND') -or $raw['CATA_CABLE_FOUND'] -notin @('0', '1'))) {
        throw "电缆目录探针日志不完整（缺少 PORTABLE-PROBE-CABLE-DONE 或合法 CATA_CABLE_FOUND=0|1），拒绝降级"
    }
    $caps = [System.Collections.Generic.List[string]]::new()
    $vars = [ordered]@{}
    $validCataToken = '^/[A-Za-z0-9_./:+=-]+\z'

    $cataFound = ($raw.Contains('CATA_FOUND') -and $raw['CATA_FOUND'] -eq '1')
    $pspe = if ($raw.Contains('CATA_PSPE')) { [string]$raw['CATA_PSPE'] } else { '' }
    $hstu = if ($raw.Contains('CATA_HSTU')) { [string]$raw['CATA_HSTU'] } else { '' }
    if ($cataFound -and $pspe -match $validCataToken -and $hstu -match $validCataToken) {
        $caps.Add('pipe_spec')
        $vars['CATA_PSPE'] = $pspe
        $vars['CATA_HSTU'] = $hstu
        foreach ($opt in @('CATA_HSTU_2', 'CATA_ELBO_SPRE', 'CATA_ELBO_SPRE_2', 'CATA_TEE_SPRE', 'CATA_FLAN_SPRE', 'CATA_NOZZ_CATR', 'CATA_NOZZ_PSPE')) {
            if ($raw.Contains($opt) -and $raw[$opt] -match $validCataToken) {
                $vars[$opt] = [string]$raw[$opt]
            }
        }
        if ($vars.Contains('CATA_HSTU_2') -and ($vars['CATA_HSTU'] -ine $vars['CATA_HSTU_2'])) {
            $caps.Add('pipe_hstu_swap')
        }
        if ($vars.Contains('CATA_ELBO_SPRE')) {
            $caps.Add('pipe_elbo')
            if ($vars.Contains('CATA_ELBO_SPRE_2') -and ($vars['CATA_ELBO_SPRE'] -cne $vars['CATA_ELBO_SPRE_2'])) {
                $caps.Add('pipe_elbo_swap')
            }
        }
        if ($vars.Contains('CATA_TEE_SPRE')) {
            $caps.Add('pipe_tee')
        }
        if ($vars.Contains('CATA_NOZZ_CATR') -and $vars.Contains('CATA_NOZZ_PSPE')) {
            $caps.Add('pipe_nozz_conn')
        }
    }

    $struFound = ($raw.Contains('CATA_STRU_FOUND') -and $raw['CATA_STRU_FOUND'] -eq '1')
    if ($struFound) {
        foreach ($opt in @('CATA_STRU_PROF_SPRE', 'CATA_STRU_JOIN_SPRE', 'CATA_STRU_JOIN_SPRE_2', 'CATA_STRU_JOIN_CUT_SPRE', 'CATA_STRU_PJOI_SPRE', 'CATA_STRU_PJOI_SPRE_2', 'CATA_STRU_PJOI_CUT_SPRE', 'CATA_STRU_PJOI_FREE_SPRE', 'CATA_STRU_PJOI_LOOSE_SPRE', 'CATA_STRU_FIXI_SPRE', 'CATA_STRU_FIXI_SPRE_2', 'CATA_STRU_FIXI_END_SPRE', 'CATA_STRU_FIXI_END_SPRE_2', 'CATA_STRU_SBFI_SPRE')) {
            if ($raw.Contains($opt) -and $raw[$opt] -match $validCataToken) {
                $vars[$opt] = [string]$raw[$opt]
            }
        }
        if ($vars.Contains('CATA_STRU_PROF_SPRE')) { $caps.Add('stru_spec') }
        if ($vars.Contains('CATA_STRU_JOIN_SPRE')) {
            $caps.Add('stru_joint')
            if ($vars.Contains('CATA_STRU_JOIN_SPRE_2') -and ($vars['CATA_STRU_JOIN_SPRE'] -ine $vars['CATA_STRU_JOIN_SPRE_2'])) {
                $caps.Add('stru_joint_swap')
            }
        }
        if ($vars.Contains('CATA_STRU_JOIN_CUT_SPRE')) { $caps.Add('stru_joint_cut') }
        if ($vars.Contains('CATA_STRU_PJOI_SPRE')) {
            $caps.Add('stru_pjoi')
            if ($vars.Contains('CATA_STRU_PJOI_SPRE_2') -and ($vars['CATA_STRU_PJOI_SPRE'] -ine $vars['CATA_STRU_PJOI_SPRE_2'])) {
                $caps.Add('stru_pjoi_swap')
            }
        }
        if ($vars.Contains('CATA_STRU_PJOI_CUT_SPRE')) { $caps.Add('stru_pjoi_cut') }
        if ($vars.Contains('CATA_STRU_PJOI_FREE_SPRE')) { $caps.Add('stru_pjoi_free') }
        if ($vars.Contains('CATA_STRU_PJOI_LOOSE_SPRE')) { $caps.Add('stru_pjoi_loose') }
        if ($vars.Contains('CATA_STRU_FIXI_SPRE')) {
            $caps.Add('stru_fixing')
            if ($vars.Contains('CATA_STRU_FIXI_SPRE_2') -and ($vars['CATA_STRU_FIXI_SPRE'] -ine $vars['CATA_STRU_FIXI_SPRE_2'])) {
                $caps.Add('stru_fixing_swap')
            }
        }
        if ($vars.Contains('CATA_STRU_FIXI_END_SPRE')) {
            $caps.Add('stru_fixing_end')
            if ($vars.Contains('CATA_STRU_FIXI_END_SPRE_2') -and ($vars['CATA_STRU_FIXI_END_SPRE'] -ine $vars['CATA_STRU_FIXI_END_SPRE_2'])) {
                $caps.Add('stru_fixing_end_swap')
            }
        }
        if ($vars.Contains('CATA_STRU_SBFI_SPRE')) { $caps.Add('stru_sbfi') }
    }

    $suppFound = ($raw.Contains('CATA_SUPP_FOUND') -and $raw['CATA_SUPP_FOUND'] -eq '1')
    if ($suppFound) {
        foreach ($opt in @('CATA_SUPP_ANCI_SPRE', 'CATA_SUPP_ANCI_SPRE_2', 'CATA_SUPP_PLAT_SPRE')) {
            if ($raw.Contains($opt) -and $raw[$opt] -match $validCataToken) {
                $vars[$opt] = [string]$raw[$opt]
            }
        }
        if ($vars.Contains('CATA_SUPP_ANCI_SPRE')) { $caps.Add('supp_spec') }
        if ($vars.Contains('CATA_SUPP_PLAT_SPRE')) { $caps.Add('supp_plat') }
    }

    $cableFound = ($raw.Contains('CATA_CABLE_FOUND') -and $raw['CATA_CABLE_FOUND'] -eq '1')
    if ($cableFound) {
        foreach ($opt in @('CATA_CABLE_SPEC', 'CATA_CWAY_SPEC')) {
            if ($raw.Contains($opt) -and $raw[$opt] -match $validCataToken) {
                $vars[$opt] = [string]$raw[$opt]
            }
        }
        if ($vars.Contains('CATA_CABLE_SPEC') -or $vars.Contains('CATA_CWAY_SPEC')) {
            $caps.Add('cable_spec')
        }
    }

    $udaFound = ($raw.Contains('UDA_FOUND') -and $raw['UDA_FOUND'] -eq '1')
    $udaName = if ($raw.Contains('UDA_EQUI_NAME')) { [string]$raw['UDA_EQUI_NAME'] } else { '' }
    if ($udaFound -and $udaName -match '^:[A-Za-z][A-Za-z0-9_]*\z') {
        $caps.Add('uda')
        $vars['UDA_EQUI_NAME'] = $udaName
        if ($raw.Contains('UDA_EQUI_TYPE') -and $raw['UDA_EQUI_TYPE'] -match '^(?:TEXT|REAL|INT)\z') {
            $udaType = [string]$raw['UDA_EQUI_TYPE']
            $vars['UDA_EQUI_TYPE'] = $udaType
            if ($udaType -eq 'TEXT') {
                $caps.Add('uda_text')
            }
        }
        foreach ($optUda in @('UDA_BEND_NAME', 'UDA_ZONE_NAME', 'UDA_ZONE_NAME_2')) {
            if ($raw.Contains($optUda) -and $raw[$optUda] -match '^:[A-Za-z][A-Za-z0-9_]*\z') {
                $vars[$optUda] = [string]$raw[$optUda]
            }
        }
        if ($vars.Contains('UDA_BEND_NAME')) {
            $caps.Add('uda_bend_text')
        }
        if ($vars.Contains('UDA_ZONE_NAME')) {
            $caps.Add('uda_zone_text')
            if ($vars.Contains('UDA_ZONE_NAME_2') -and ($vars['UDA_ZONE_NAME'] -ine $vars['UDA_ZONE_NAME_2'])) {
                $caps.Add('uda_zone_text_2')
            }
        }
    }

    return [pscustomobject]@{
        capabilities = @($caps)
        vars         = $vars
        raw          = $raw
    }
}

function Resolve-PortableCaseSelection {
    param(
        [Parameter(Mandatory)]$Manifest,
        [string[]]$CaseIds = @(),
        [string[]]$Batches = @(),
        [string[]]$Capabilities = @()
    )
    $selected = [System.Collections.Generic.List[object]]::new()
    $allCases = @($Manifest.cases)
    $byId = @{}
    foreach ($c in $allCases) { $byId[[string]$c.id] = $c }

    if ($CaseIds.Count -gt 0) {
        foreach ($cid in $CaseIds) {
            if (-not $byId.ContainsKey($cid)) { throw "便携清单里没有用例 '$cid'" }
            $selected.Add($byId[$cid])
        }
    }
    elseif ($Batches.Count -gt 0) {
        $batchSet = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
        foreach ($b in $Batches) { $null = $batchSet.Add($b) }
        foreach ($c in $allCases) {
            if ($batchSet.Contains([string]$c.batch)) { $selected.Add($c) }
        }
        if ($selected.Count -eq 0) { throw "便携清单里没有匹配批次 '$($Batches -join ',')' 的用例" }
    }
    else {
        foreach ($c in $allCases) { $selected.Add($c) }
    }

    $capSet = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($cap in $Capabilities) { if ($cap) { $null = $capSet.Add($cap) } }

    $runnable = [System.Collections.Generic.List[object]]::new()
    $skipped = [System.Collections.Generic.List[object]]::new()
    $needsProbe = $false

    foreach ($c in $selected) {
        $reqs = @()
        if ($c.PSObject.Properties['requires'] -and $c.requires) {
            $reqs = @($c.requires | ForEach-Object { [string]$_ } | Where-Object { $_ })
        }
        if ($reqs.Count -gt 0) { $needsProbe = $true }
        $missing = @($reqs | Where-Object { -not $capSet.Contains($_) })
        if ($missing.Count -gt 0) {
            $skipped.Add([pscustomobject]@{
                id      = [string]$c.id
                batch   = [string]$c.batch
                status  = 'skipped'
                missing = $missing
                reason  = "目标项目缺少依赖能力：$($missing -join ', ')"
            })
        }
        else {
            $runnable.Add($c)
        }
    }

    return [pscustomobject]@{
        runnable    = @($runnable)
        skipped     = @($skipped)
        needs_probe = $needsProbe
    }
}

function Test-AcceptedNoopSaveworkDriverResult {
    param(
        [int]$ExitCode,
        [string]$EvidenceJsonPath,
        [string]$StderrText = ''
    )
    try {
        if ($ExitCode -ne 1) { return $false }
        if ([string]$StderrText -notmatch 'macro completed without advancing the target DB session \(\d+ -> \d+\)') {
            return $false
        }
        if (-not $EvidenceJsonPath -or -not (Test-Path -LiteralPath $EvidenceJsonPath -PathType Leaf)) {
            return $false
        }
        $ev = (Get-Content -LiteralPath $EvidenceJsonPath -Raw -Encoding UTF8) | ConvertFrom-Json
        if ($null -eq $ev) { return $false }
        if ([string]$ev.outcome -cne 'completed') { return $false }
        if ($null -ne $ev.classification_error) { return $false }
        if ($null -eq $ev.before_sesno -or $null -eq $ev.after_sesno) { return $false }
        if ([int]$ev.after_sesno -ne [int]$ev.before_sesno) { return $false }
        if ($null -eq $ev.before_identity -or $null -eq $ev.after_identity) { return $false }
        if ([int]$ev.before_identity.dbnum -ne [int]$ev.after_identity.dbnum) { return $false }
        if ([string]$ev.before_identity.db_type -cne [string]$ev.after_identity.db_type) { return $false }
        if ([string]$ev.before_identity.world_refno -cne [string]$ev.after_identity.world_refno) { return $false }
        $attempts = @($ev.attempts)
        if ($attempts.Count -lt 1) { return $false }
        $last = $attempts[$attempts.Count - 1]
        if (-not [bool]$last.alive_seen) { return $false }
        if (-not [bool]$last.done_seen) { return $false }
        if ([bool]$last.timed_out) { return $false }
        if ([bool]$last.forced_after_done) { return $false }
        return $true
    }
    catch {
        return $false
    }
}

# 保存完成后由 Design 重新定位目标，核对名称、归属和坐标。不能用保存前的查询充当还原证据。
function Get-SuiteSavedEvidenceError {
    param([string]$Spec, [string]$LogText)

    $leaf = [IO.Path]::GetFileName((($Spec -replace '\\', '/') -replace '@(?:[0-9+]+|primary|secondary|both)$', ''))
    if ($leaf -notmatch '^(?:room_|connect_)?(bran_reparent|member_move|pave_move)_(apply|restore)\.mac$') { return }
    $kind = $Matches[1]
    $restore = $Matches[2] -eq 'restore'
    $parts = [regex]::Split($LogText, '(?m)^\s*VERIFY-SAVED-(?:BEGIN|END)\s*$')
    if ($parts.Count -ne 3 -or $LogText -notmatch '(?s)VERIFY-SAVED-BEGIN.*VERIFY-SAVED-END') {
        return "$leaf 缺少唯一的保存后回读段"
    }
    $names = [regex]::Matches($parts[1], '(?im)^\s*Name\s+(/\S+)\s*$')
    $refs = [regex]::Matches($parts[1], '(?im)^\s*Ref\s+=?(\d+/\d+)\s*$')
    $expected = if ($kind -eq 'member_move') { 1 } else { 2 }
    if ($names.Count -ne $expected -or $refs.Count -ne $expected) { return "$leaf 回读对象数量不符" }
    for ($i = 0; $i -lt $expected; $i++) {
        if ($refs[$i].Index -gt $names[$i].Index -or
            ($i -gt 0 -and ($names[$i-1].Index -gt $refs[$i].Index -or $refs[$i-1].Groups[1].Value -eq $refs[$i].Groups[1].Value))) {
            return "$leaf 回读的对象身份不唯一或顺序错误"
        }
    }
    $first = $names[0].Groups[1].Value
    if ($kind -eq 'bran_reparent') {
        if ($first -notmatch '^(/.+)-BRAN-S-M5$') { return "$leaf 回读的不是原 M5" }
        $owner = $Matches[1] + $(if ($restore) { '-BRAN-S' } else { '-BRAN-NEW' })
        if ($names[1].Groups[1].Value -ne $owner) { return "$leaf 保存后 M5 属主应为 $owner" }
        # 关联保存前的 Q REF / Q NAME，防止同名重建遮住了身份变化。
        foreach ($i in 0,1) {
            $name = [regex]::Escape($names[$i].Groups[1].Value)
            $ref = [regex]::Escape($refs[$i].Groups[1].Value)
            if ($parts[0] -notmatch "(?im)^\s*Ref\s+=?$ref\s*\r?\n\s*Name\s+$name\s*$") {
                return "$leaf 保存前后引用号不一致或缺少基线"
            }
        }
        return
    }
    if ($kind -eq 'member_move') {
        if ($first -notmatch '-EQ-RM$') { return "$leaf 回读的不是跨房设备" }
        $east = if ($restore) { 8703 } else { 16703 }
        $north = @(10861)
        $up = 6580
    } else {
        if ($first -notmatch '^(/.+)-RM-R201-P1-V2$' -or
            $names[1].Groups[1].Value -ne ($first -replace 'V2$', 'V3')) {
            return "$leaf 未按顺序回读同一面板的 V2、V3"
        }
        $east = if ($restore) { -150 } else { -350 }
        $north = @(150,-150)
        $up = 0
        # V2、V3 在保存前后都必须是同一顶点，不能用同名重建或世界坐标充当恢复证据。
        $baseline = ''
        foreach ($i in 0,1) {
            $name = [regex]::Escape($names[$i].Groups[1].Value)
            $ref = [regex]::Escape($refs[$i].Groups[1].Value)
            $prior = [regex]::Matches($parts[0], "(?im)^[ \t]*Ref[ \t]+=?$ref[ \t]*\r?\n[ \t]*Name[ \t]+$name[ \t]*\r?\n[ \t]*(Pos(?:ition)?[ \t]+[^\r\n]+)")
            if ($prior.Count -ne 1) { return "$leaf 保存前缺少同一顶点的唯一引用号、名称或位置" }
            $baseline += $prior[0].Groups[1].Value + [Environment]::NewLine
        }
    }
    # PAVE 在部分 Design 版本中只打印 PLOO 平面的 E/N。跨房设备必须明确给出高度。
    $number = '([+-]?\d+(?:\.\d+)?)[ \t]*(?:mm)?'
    $height = "[ \t]+([UD])[ \t]*$number"
    if ($kind -eq 'pave_move') { $height = "(?:$height)?" }
    $wrt = if ($kind -eq 'pave_move') { '' } else { '(?:[ \t]+WRT[ \t]+[^\r\n]+)?' }
    $pattern = "(?im)^[ \t]*Pos(?:ition)?[ \t]+([EW])[ \t]*$number[ \t]+([NS])[ \t]*$number$height$wrt[ \t]*\r?$"
    $positions = [regex]::Matches($parts[1], $pattern)
    if ($kind -eq 'pave_move') {
        $previous = [regex]::Matches($baseline, $pattern)
        if ($previous.Count -ne 2) { return "$leaf 顶点基线不是局部毫米坐标" }
    }
    if ($positions.Count -ne $expected) { return "$leaf 缺少完整的毫米坐标回读" }
    for ($i = 0; $i -lt $expected; $i++) {
        if ($positions[$i].Index -lt $names[$i].Index -or
            ($i + 1 -lt $expected -and $positions[$i].Index -gt $refs[$i+1].Index)) {
            return "$leaf 坐标与回读对象顺序不一致"
        }
        $readings = @($positions[$i])
        if ($kind -eq 'pave_move') { $readings += $previous[$i] }
        for ($k = 0; $k -lt $readings.Count; $k++) {
            $axes = $readings[$k].Groups
            $wanted = @($east, $north[$i], $up)
            $phase = '保存后'
            if ($k -eq 1) {
                $wanted[0] = if ($restore) { -350 } else { -150 }
                $phase = '保存前'
            }
            for ($j = 0; $j -lt 3; $j++) {
                if ($j -eq 2 -and $kind -eq 'pave_move' -and -not $axes[6].Success) { continue }
                $v = [double]::Parse($axes[2*$j+2].Value, [Globalization.CultureInfo]::InvariantCulture)
                if ($axes[2*$j+1].Value -match '[WSD]') { $v = -$v }
                if ([math]::Abs($v - $wanted[$j]) -gt 0.5) {
                    return "$leaf $($phase)坐标不符，$($names[$i].Groups[1].Value) 应为 $($wanted -join ', ') mm"
                }
            }
        }
    }
}
