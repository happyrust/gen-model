#requires -Version 7
<#
.SYNOPSIS
    项目无关 PML 增量更新七段编排器（P0 预检 -> P1 init -> P2 baseline -> P3 apply -> P4 核对 -> P5 restore -> P6 核对 -> P7 teardown）。

.DESCRIPTION
    编排任意 E3D 项目（专用测试库或宿主库模式）的增量更新执行流程：
      - 调用 Invoke-SuiteMacro.ps1 -Target 统一执行 E3D 宏（绝不绕过排队锁），按 phase 编排 init / baseline / apply / restore / teardown。
      - 支持 -RunTier1Gate 先跑零编译第一层负向门禁（compare_attrs.py --run-tier1-gate，6/6 100% 击杀，0% 假红）。
      - 运行结束后按本人的便携运行目录执行保留策略清理（保留最近 5 次成功 + 10 次失败的 rocksdb / .dmp 大文件，默认不动既有 -Copy 副本与其他用户的产物）。
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Target,
    [Parameter(Mandatory)][string]$Who,
    [string]$Label = 'portable-run',
    [string[]]$ApplyMacros = @(),
    [string[]]$RestoreMacros = @(),
    [string[]]$Case = @(),
    [string[]]$Batch = @(),
    [switch]$RunProbes,
    [string]$LocalConfig = '',
    [switch]$ConfirmHostMode,
    [switch]$CheckOnly,
    [switch]$DryRun,
    [switch]$RunTier1Gate,
    [switch]$SkipTeardown,
    [switch]$VerifyBackend,
    [switch]$SkipBackendVerify,
    [switch]$SkipSemanticVerify,
    [string[]]$AssumeCapabilities = @(),
    [switch]$AssumeAllCapabilities,
    [switch]$FailOnEmptySelection,
    [int]$BackendTimeoutSec = 120,
    [double]$MinCommitGB = 8,
    [int]$KeepPassedRuns = 5,
    [int]$KeepFailedRuns = 10
)

$ErrorActionPreference = 'Stop'
if ($Who -notmatch '^[A-Za-z0-9_-]+\z') { throw "-Who 只允许字母、数字、下划线、短横：$Who" }
if ($KeepPassedRuns -lt 0 -or $KeepFailedRuns -lt 0) { throw '-KeepPassedRuns 与 -KeepFailedRuns 必须为非负整数' }
if ($BackendTimeoutSec -lt 1) { throw "-BackendTimeoutSec 必须 >= 1，当前为 $BackendTimeoutSec" }
$assumeCapsList = @($AssumeCapabilities | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
if (($assumeCapsList.Count -gt 0 -or $AssumeAllCapabilities) -and -not $CheckOnly) {
    throw '-AssumeCapabilities 与 -AssumeAllCapabilities 仅允许与 -CheckOnly 搭配用于静态全量渲染校验'
}
$suiteDir = $PSScriptRoot
$repo = (Resolve-Path -LiteralPath (Join-Path $suiteDir '..\..\..')).Path
. (Join-Path $suiteDir 'SuitePortable.ps1')

function Invoke-RunRetentionCleanup {
    param(
        [Parameter(Mandatory)][string]$RunsRoot,
        [Parameter(Mandatory)][string]$OwnerWho,
        [int]$KeepPass = 5,
        [int]$KeepFail = 10
    )
    $whoRoot = Join-Path $RunsRoot $OwnerWho
    if (-not (Test-Path -LiteralPath $whoRoot -PathType Container)) { return [pscustomobject]@{ pruned_dirs = 0; freed_bytes = 0 } }
    $passDirs = @()
    $failDirs = @()
    foreach ($resFile in (Get-ChildItem -LiteralPath $whoRoot -Recurse -Filter 'result.json' -File -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending)) {
        $dir = $resFile.Directory
        $meta = try { Get-Content -LiteralPath $resFile.FullName -Raw -Encoding UTF8 | ConvertFrom-Json } catch { $null }
        if (-not $meta -or -not $meta.PSObject.Properties['target_mode'] -or ([string]$meta.target_mode -notin @('host', 'dedicated'))) { continue }
        if ([string]$meta.verdict -eq 'pass') { $passDirs += $dir } else { $failDirs += $dir }
    }
    $toPrune = @()
    if ($passDirs.Count -gt $KeepPass) { $toPrune += $passDirs[$KeepPass..($passDirs.Count - 1)] }
    if ($failDirs.Count -gt $KeepFail) { $toPrune += $failDirs[$KeepFail..($failDirs.Count - 1)] }
    $freed = 0L
    foreach ($d in $toPrune) {
        foreach ($big in (Get-ChildItem -LiteralPath $d.FullName -Recurse -File -ErrorAction SilentlyContinue | Where-Object { $_.Extension -in @('.sst', '.ldb', '.dmp') })) {
            $freed += $big.Length
            Remove-Item -LiteralPath $big.FullName -Force -ErrorAction SilentlyContinue
        }
    }
    return [pscustomobject]@{ pruned_dirs = $toPrune.Count; freed_bytes = $freed }
}

function Update-RunResultForGateFailure {
    param(
        [Parameter(Mandatory)][string]$RunDir,
        [Parameter(Mandatory)][ValidateSet('semantic', 'backend')][string]$FailedGate
    )
    $resPath = Join-Path $RunDir 'result.json'
    if (-not (Test-Path -LiteralPath $resPath -PathType Leaf)) { return }
    $obj = Get-Content -LiteralPath $resPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($null -eq $obj) { return }
    if (-not $obj.PSObject.Properties['stage_a_verdict']) {
        $obj | Add-Member -MemberType NoteProperty -Name 'stage_a_verdict' -Value ([string]$obj.verdict)
    }
    $obj.verdict = 'fail'
    if ($obj.PSObject.Properties['failed_gate']) {
        $obj.failed_gate = $FailedGate
    } else {
        $obj | Add-Member -MemberType NoteProperty -Name 'failed_gate' -Value $FailedGate
    }
    [IO.File]::WriteAllText($resPath, (($obj | ConvertTo-Json -Depth 10) + "`n"), (New-Object Text.UTF8Encoding($false)))
}

$LocalConfig = Resolve-SuiteLocalConfigPath -LocalConfig $LocalConfig -RepoRoot $repo
if (-not (Test-Path -LiteralPath $LocalConfig -PathType Leaf)) {
    throw "缺少本机配置：$LocalConfig（可传 -LocalConfig 或设置 INCR_SUITE_LOCAL_CONFIG）"
}
$cfg = Get-Content -LiteralPath $LocalConfig -Raw -Encoding UTF8 | ConvertFrom-Json
$ctx = Resolve-TargetExecutionContext -Config $cfg -TargetName $Target -ConfirmHostMode:$ConfirmHostMode -CheckOnly:$CheckOnly
if ($VerifyBackend -and -not $ctx.backend_url) {
    throw "已启用 -VerifyBackend，但目标 '$Target' 未配置 backend_url"
}
if ($DryRun -and $ctx.mode -eq 'dedicated') {
    throw "专用库目标 '$Target' 的 ADMIN 建库/删库步直接落盘，不支持 -DryRun（静态审宏请用 -CheckOnly）"
}

if ($RunTier1Gate) {
    Write-Host '[P0] 运行第一层负向门禁（compare_attrs.py --run-tier1-gate）...'
    $gateOut = & python -I (Join-Path $suiteDir 'compare_attrs.py') --run-tier1-gate 2>&1
    if ($LASTEXITCODE -ne 0) {
        Write-Host ($gateOut -join "`n")
        throw "第一层负向门禁未通过（exit=$LASTEXITCODE）"
    }
    Write-Host '[P0] 第一层负向门禁通过（6/6 击杀，0 假红）。'
}

$steps = [System.Collections.Generic.List[string]]::new()
$dbTag = if ($ctx.default_dbnum) { "@$($ctx.default_dbnum)" } else { '' }
$probeVars = [ordered]@{}
$probedCaps = @()
$skippedCases = @()
$selectedCases = @()

$caseList = @($Case | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
$batchList = @($Batch | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })

$manifest = $null
$preCheck = $null
$baseCaps = if ($ctx.has_dual_db) { @('dual_db') } else { @() }
if ($caseList.Count -gt 0 -or $batchList.Count -gt 0) {
    $manifest = Read-PortableManifest -SuiteDir $suiteDir
    $preCheck = Resolve-PortableCaseSelection -Manifest $manifest -CaseIds $caseList -Batches $batchList -Capabilities $baseCaps
}

$shouldProbe = ($RunProbes -or ($null -ne $preCheck -and $preCheck.needs_probe))
$needStruProbe = $false
$needSuppProbe = $false
$needCableProbe = $false
if ($null -ne $preCheck -and $preCheck.skipped) {
    $missingReqs = @($preCheck.skipped | ForEach-Object { $_.missing } | Where-Object { $_ })
    $needStruProbe = [bool]($missingReqs | Where-Object { $_ -like 'stru_*' } | Select-Object -First 1)
    $needSuppProbe = [bool]($missingReqs | Where-Object { $_ -like 'supp_*' } | Select-Object -First 1)
    $needCableProbe = [bool]($missingReqs | Where-Object { $_ -like 'cable_*' } | Select-Object -First 1)
    $needsCatalogueOrUda = [bool]($missingReqs | Where-Object { $_ -ne 'dual_db' } | Select-Object -First 1)
    if (-not $RunProbes -and -not $needsCatalogueOrUda) {
        $shouldProbe = $false
    }
}
if ($shouldProbe -and -not $CheckOnly -and -not $DryRun) {
    if (-not $cfg.PSObject.Properties['runs_dir'] -or -not $cfg.runs_dir) {
        throw "启用运行时探针需要本机配置提供 runs_dir"
    }
    $probeMacros = [System.Collections.Generic.List[string]]@(
        'portable/probe_catalogue.mac',
        'portable/probe_uda.mac'
    )
    if ($needStruProbe) { $probeMacros.Add('portable/probe_stru.mac') }
    if ($needSuppProbe) { $probeMacros.Add('portable/probe_supp.mac') }
    if ($needCableProbe) { $probeMacros.Add('portable/probe_cable.mac') }
    $probeMacroSpecs = @($probeMacros | ForEach-Object { "phase=probe:$_" }) -join ','
    $probeNamesSummary = @($probeMacros | ForEach-Object { [IO.Path]::GetFileNameWithoutExtension($_) }) -join ' + '
    Write-Host "[P0] 运行只读目录/UDA 运行时探针（$probeNamesSummary）..."
    $probeLabel = "$Label-probes"
    $probeStartUtc = [DateTime]::UtcNow.AddSeconds(-2)
    $probeArgs = @(
        '-NoProfile', '-NonInteractive', '-File', (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1'),
        '-Who', $Who,
        '-Label', $probeLabel,
        '-Target', $Target,
        '-Mdb', $ctx.probe_mdb,
        '-LocalConfig', $LocalConfig,
        '-MinCommitGB', ([string]$MinCommitGB),
        '-Macro', $probeMacroSpecs
    )
    if ($ConfirmHostMode) { $probeArgs += '-ConfirmHostMode' }
    & pwsh @probeArgs
    if ($LASTEXITCODE -ne 0) {
        throw "运行时探针会话失败（exit=$LASTEXITCODE），拒绝将探测失败误判为项目无目录"
    }
    $whoDir = Join-Path ([string]$cfg.runs_dir) $Who
    $dirPattern = "^\d{8}-\d{6}-$([regex]::Escape($probeLabel))\z"
    $latestProbeDir = Get-ChildItem -LiteralPath $whoDir -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match $dirPattern -and $_.LastWriteTimeUtc -ge $probeStartUtc } |
        Sort-Object LastWriteTimeUtc -Descending |
        Select-Object -First 1
    if (-not $latestProbeDir) {
        throw "运行时探针会话未产生匹配的证据目录（label=$probeLabel）"
    }
    $probeLines = @()
    for ($pi = 0; $pi -lt $probeMacros.Count; $pi++) {
        $stem = [IO.Path]::GetFileNameWithoutExtension($probeMacros[$pi])
        $lf = '{0:D2}-{1}.log' -f ($pi + 1), $stem
        $lp = Join-Path $latestProbeDir.FullName $lf
        if (-not (Test-Path -LiteralPath $lp -PathType Leaf)) {
            throw "运行时探针缺少必需日志：$lp"
        }
        $probeLines += Get-Content -LiteralPath $lp -Encoding UTF8
    }
    $parsed = Parse-PortableProbeLog -LogLines $probeLines -RequireComplete -RequireStru:$needStruProbe -RequireSupp:$needSuppProbe -RequireCable:$needCableProbe
    $probedCaps = @($parsed.capabilities)
    $probeVars = $parsed.vars
    Write-Host "[P0] 探针识别能力：$(if ($probedCaps.Count) { $probedCaps -join ', ' } else { '无（纯自建模式）' })"
}

if ($null -ne $manifest) {
    $assumed = [System.Collections.Generic.List[string]]::new()
    if ($CheckOnly -and $AssumeAllCapabilities) {
        foreach ($mc in @($manifest.cases)) {
            if ($mc.PSObject.Properties['requires'] -and $mc.requires) {
                foreach ($req in @($mc.requires)) {
                    $rs = [string]$req
                    if ($rs -and ($rs -ne 'dual_db' -or $ctx.has_dual_db)) {
                        $assumed.Add($rs)
                    }
                }
            }
        }
    }
    foreach ($ac in $assumeCapsList) { $assumed.Add($ac) }
    if ($CheckOnly -and $assumed.Count -gt 0) {
        $assumedCapVars = @{
            pipe_spec            = @{ CATA_PSPE = '/CHK-PSPE'; CATA_HSTU = '/CHK-HSTU' }
            pipe_hstu_swap       = @{ CATA_PSPE = '/CHK-PSPE'; CATA_HSTU = '/CHK-HSTU'; CATA_HSTU_2 = '/CHK-HSTU2' }
            pipe_elbo            = @{ CATA_ELBO_SPRE = '/CHK-ELBO' }
            pipe_elbo_swap       = @{ CATA_ELBO_SPRE = '/CHK-ELBO'; CATA_ELBO_SPRE_2 = '/CHK-ELBO2' }
            pipe_tee             = @{ CATA_TEE_SPRE = '/CHK-TEE' }
            pipe_nozz_conn       = @{ CATA_NOZZ_CATR = '/CHK-NCATR'; CATA_NOZZ_PSPE = '/CHK-NPSPE'; CATA_FLAN_SPRE = '/CHK-FLAN' }
            stru_spec            = @{ CATA_STRU_PROF_SPRE = '/CHK-PROF' }
            stru_joint           = @{ CATA_STRU_JOIN_SPRE = '/CHK-JOIN' }
            stru_joint_swap      = @{ CATA_STRU_JOIN_SPRE = '/CHK-JOIN'; CATA_STRU_JOIN_SPRE_2 = '/CHK-JOIN2' }
            stru_joint_cut       = @{ CATA_STRU_JOIN_CUT_SPRE = '/CHK-JCUT' }
            stru_pjoi            = @{ CATA_STRU_PJOI_SPRE = '/CHK-PJOI' }
            stru_pjoi_swap       = @{ CATA_STRU_PJOI_SPRE = '/CHK-PJOI'; CATA_STRU_PJOI_SPRE_2 = '/CHK-PJOI2' }
            stru_pjoi_cut        = @{ CATA_STRU_PJOI_CUT_SPRE = '/CHK-PCUT' }
            stru_pjoi_free       = @{ CATA_STRU_PJOI_FREE_SPRE = '/CHK-PFREE' }
            stru_pjoi_loose      = @{ CATA_STRU_PJOI_LOOSE_SPRE = '/CHK-PLOOSE' }
            stru_fixing          = @{ CATA_STRU_FIXI_SPRE = '/CHK-FIXI' }
            stru_fixing_swap     = @{ CATA_STRU_FIXI_SPRE = '/CHK-FIXI'; CATA_STRU_FIXI_SPRE_2 = '/CHK-FIXI2' }
            stru_fixing_end      = @{ CATA_STRU_FIXI_END_SPRE = '/CHK-FEND' }
            stru_fixing_end_swap = @{ CATA_STRU_FIXI_END_SPRE = '/CHK-FEND'; CATA_STRU_FIXI_END_SPRE_2 = '/CHK-FEND2' }
            stru_sbfi            = @{ CATA_STRU_SBFI_SPRE = '/CHK-SBFI' }
            supp_spec            = @{ CATA_SUPP_ANCI_SPRE = '/CHK-ANCI'; CATA_SUPP_ANCI_SPRE_2 = '/CHK-ANCI2' }
            supp_plat            = @{ CATA_SUPP_PLAT_SPRE = '/CHK-PLAT' }
            cable_spec           = @{ CATA_CABLE_SPEC = '/CHK-CABLE'; CWAY_SPEC = '/CHK-CWAY'; CATA_CWAY_SPEC = '/CHK-CWAY' }
            uda                  = @{ UDA_EQUI_NAME = ':CHK_UDA_EQUI' }
            uda_text             = @{ UDA_EQUI_NAME = ':CHK_UDA_EQUI'; UDA_EQUI_TYPE = 'TEXT' }
            uda_bend_text        = @{ UDA_BEND_NAME = ':CHK_UDA_BEND' }
            uda_zone_text        = @{ UDA_ZONE_NAME = ':CHK_UDA_ZONE' }
            uda_zone_text_2      = @{ UDA_ZONE_NAME = ':CHK_UDA_ZONE'; UDA_ZONE_NAME_2 = ':CHK_UDA_ZONE2' }
        }
        foreach ($capName in @($assumed | Select-Object -Unique)) {
            if ($assumedCapVars.ContainsKey($capName)) {
                foreach ($vk in $assumedCapVars[$capName].Keys) {
                    if (-not $probeVars.Contains($vk)) { $probeVars[$vk] = $assumedCapVars[$capName][$vk] }
                }
            }
        }
    }
    $effectiveCaps = @($probedCaps) + @($baseCaps) + @($assumed) | Select-Object -Unique
    $sel = Resolve-PortableCaseSelection -Manifest $manifest -CaseIds $caseList -Batches $batchList -Capabilities $effectiveCaps
    $selectedCases = @($sel.runnable)
    $skippedCases = @($sel.skipped)
    foreach ($sk in $skippedCases) {
        Write-Host "[P0] SKIP $($sk.id) ($($sk.batch)): $($sk.reason)"
    }
    if ($selectedCases.Count -eq 0) {
        if ($FailOnEmptySelection) {
            Write-Host "[P0] 错误：选中批次中可运行用例数为 0（已启用 -FailOnEmptySelection）。"
            exit 1
        }
        Write-Host "[P0] 全部 $($skippedCases.Count) 条选中用例均因缺少目标项目能力干净跳过，无需写入 E3D。"
        exit 0
    }
}

$usesDualDb = $false
if ($ctx.has_dual_db -and $selectedCases.Count -gt 0) {
    foreach ($c in $selectedCases) {
        if ($c.PSObject.Properties['requires'] -and $c.requires -and (@($c.requires) -contains 'dual_db')) {
            $usesDualDb = $true
            break
        }
    }
}

if ($ctx.mode -eq 'dedicated') {
    if ($usesDualDb) {
        $steps.Add('phase=init:adm:portable/init_dedicated_admin_dual.mac')
        $steps.Add('phase=probe:portable/probe_world_dual.mac')
        $steps.Add('phase=init:portable/init_dedicated_design_dual.mac@both')
    }
    else {
        $steps.Add('phase=init:adm:portable/init_dedicated_admin.mac')
        $steps.Add("phase=init:portable/init_dedicated_design.mac$dbTag")
    }
}
else {
    $steps.Add("phase=init:portable/init_host.mac$dbTag")
}

function Strip-LegacyNumericRouteTag([string]$SpecText) {
    return ($SpecText -replace '@[0-9+]+$', '')
}

function Resolve-StepWithDbTag([string]$NormalizedSpec, [string]$DefaultTag) {
    if ($NormalizedSpec -match '@(?:primary|secondary|both|[0-9+]+)$') {
        return $NormalizedSpec
    }
    return "${NormalizedSpec}${DefaultTag}"
}

function Get-CaseExportRoots($CaseObj) {
    if ($CaseObj.PSObject.Properties['export_root'] -and $CaseObj.export_root) {
        $vals = @($CaseObj.export_root | ForEach-Object { [string]$_ } | Where-Object { $_ })
        if ($vals.Count -gt 0) { return $vals }
    }
    return @('{{RUN_PREFIX}}-ROOT')
}

$extraSetups = [System.Collections.Generic.List[string]]::new()
$seenSetups = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
$exportRoots = [System.Collections.Generic.List[string]]::new()
$seenRoots = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
if ($selectedCases.Count -gt 0) {
    foreach ($c in $selectedCases) {
        if ($c.PSObject.Properties['setup'] -and $c.setup) {
            foreach ($setupRaw in @($c.setup)) {
                $sp = Strip-LegacyNumericRouteTag ([string]$setupRaw)
                if ($sp -and $seenSetups.Add($sp)) { $extraSetups.Add($sp) }
            }
        }
        foreach ($er in (Get-CaseExportRoots $c)) {
            if ($seenRoots.Add($er)) { $exportRoots.Add($er) }
        }
    }
}
if ($exportRoots.Count -eq 0) { $exportRoots.Add('{{RUN_PREFIX}}-ROOT') }

foreach ($sp in $extraSetups) {
    $steps.Add("phase=init:$(Resolve-StepWithDbTag $sp $dbTag)")
}
foreach ($er in $exportRoots) {
    $steps.Add("phase=baseline:exportnp:$er")
}

if ($selectedCases.Count -gt 0) {
    foreach ($c in $selectedCases) {
        $legs = @($c.legs | ForEach-Object { [string]$_ })
        $restoreProp = if ($c.PSObject.Properties['restore'] -and $c.restore) { Strip-LegacyNumericRouteTag ([string]$c.restore) } else { '' }
        $caseRoots = @(Get-CaseExportRoots $c)
        $noopPrefix = if ($c.PSObject.Properties['allow_noop_savework'] -and [bool]$c.allow_noop_savework) { 'noop:' } else { '' }
        $multiSaveSet = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
        if ($c.PSObject.Properties['multi_save_legs'] -and $c.multi_save_legs) {
            foreach ($msRaw in @($c.multi_save_legs)) {
                $msNorm = (Strip-LegacyNumericRouteTag ([string]$msRaw)) -replace '@(?:primary|secondary|both)$', ''
                if ($msNorm) { $null = $multiSaveSet.Add($msNorm) }
            }
        }
        for ($li = 0; $li -lt $legs.Count; $li++) {
            $legSpec = Strip-LegacyNumericRouteTag $legs[$li]
            $legPathOnly = $legSpec -replace '@(?:primary|secondary|both)$', ''
            $restorePathOnly = $restoreProp -replace '@(?:primary|secondary|both)$', ''
            $isRestore = ($restorePathOnly -and $legPathOnly -eq $restorePathOnly) -or ($legPathOnly -match '(?:_restore|_teardown)\.mac$' -or $legPathOnly -match 'teardown_')
            $ph = if ($isRestore) { 'restore' } else { 'apply' }
            $isMultiSaveLeg = $multiSaveSet.Contains($legPathOnly)
            if ($noopPrefix -and $isMultiSaveLeg) {
                throw "便携清单用例 '$($c.id)' 的腿 $legPathOnly 同时声明了 allow_noop_savework 与 multi_save_legs"
            }
            $legMod = if ($noopPrefix) { $noopPrefix } elseif ($isMultiSaveLeg) { 'multisave:' } else { '' }
            $steps.Add("phase=${ph}:${legMod}$(Resolve-StepWithDbTag $legSpec $dbTag)")
            foreach ($cr in $caseRoots) {
                $steps.Add("phase=${ph}:exportnp:${cr}")
            }
        }
    }
}
else {
    for ($i = 0; $i -lt $ApplyMacros.Count; $i++) {
        $ap = $ApplyMacros[$i]
        $steps.Add("phase=apply:$ap")
        $steps.Add('phase=apply:exportnp:{{RUN_PREFIX}}-ROOT')
        if ($i -lt $RestoreMacros.Count -and $RestoreMacros[$i]) {
            $steps.Add("phase=restore:$($RestoreMacros[$i])")
            $steps.Add('phase=restore:exportnp:{{RUN_PREFIX}}-ROOT')
        }
    }
}

if (-not $SkipTeardown) {
    if ($ctx.mode -eq 'dedicated') {
        if ($usesDualDb) {
            $steps.Add('phase=teardown:portable/teardown_dedicated_design_dual.mac@both')
            if (-not $ctx.dedicated.keep_db) {
                $steps.Add('phase=teardown:adm:portable/teardown_dedicated_admin_dual.mac')
            }
        }
        else {
            $steps.Add("phase=teardown:portable/teardown_dedicated_design.mac$dbTag")
            if (-not $ctx.dedicated.keep_db) {
                $steps.Add('phase=teardown:adm:portable/teardown_dedicated_admin.mac')
            }
        }
    }
    else {
        $steps.Add("phase=teardown:portable/teardown_host.mac$dbTag")
        $steps.Add('phase=teardown:portable/probe_residue.mac')
    }
}

$invokeArgs = @(
    '-NoProfile', '-NonInteractive', '-File', (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1'),
    '-Who', $Who,
    '-Label', $Label,
    '-Target', $Target,
    '-LocalConfig', $LocalConfig,
    '-MinCommitGB', ([string]$MinCommitGB),
    '-Macro', ($steps -join ',')
)
if ($probeVars.Count -gt 0) {
    $varPairs = @($probeVars.Keys | ForEach-Object { "$_=$($probeVars[$_])" })
    $invokeArgs += '-Var'
    $invokeArgs += ($varPairs -join ',')
}
if (-not $SkipTeardown) { $invokeArgs += '-AlwaysRunTeardown' }
if ($ConfirmHostMode) { $invokeArgs += '-ConfirmHostMode' }
if ($CheckOnly) { $invokeArgs += '-CheckOnly' }
if ($DryRun) { $invokeArgs += '-DryRun' }

$runStartUtc = [DateTime]::UtcNow.AddSeconds(-2)
& pwsh @invokeArgs
$rc = $LASTEXITCODE
$latestRunDir = $null
if (-not $CheckOnly -and -not $DryRun -and $cfg.PSObject.Properties['runs_dir'] -and $cfg.runs_dir) {
    $whoDir = Join-Path ([string]$cfg.runs_dir) $Who
    $runDirPattern = "^\d{8}-\d{6}-$([regex]::Escape($Label))\z"
    $latestRunDir = Get-ChildItem -LiteralPath $whoDir -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match $runDirPattern -and $_.LastWriteTimeUtc -ge $runStartUtc } |
        Sort-Object LastWriteTimeUtc -Descending |
        Select-Object -First 1
}

if (-not $CheckOnly -and -not $DryRun -and $rc -eq 0) {
    $manifestFile = Join-Path $suiteDir 'portable\portable-manifest.json'
    if ($selectedCases.Count -gt 0 -and -not $SkipSemanticVerify) {
        if (-not $latestRunDir) {
            Write-Host "[P4] 失败：未找到本轮运行证据目录（label=$Label），拒绝跳过语义核对"
            $rc = 1
        }
        else {
            Write-Host "[P4] 运行 RVM/日志语义核对（verify_portable_run_semantics.py）..."
            $semReport = Join-Path $latestRunDir.FullName 'semantic-verify-report.json'
            $semOut = & python -I (Join-Path $suiteDir 'tools\verify_portable_run_semantics.py') --run-dir $latestRunDir.FullName --manifest $manifestFile --report $semReport 2>&1
            if ($LASTEXITCODE -ne 0) {
                Write-Host "[P4] 语义核对未通过（exit=$LASTEXITCODE）："
                Write-Host ($semOut -join "`n")
                Update-RunResultForGateFailure -RunDir $latestRunDir.FullName -FailedGate 'semantic'
                $rc = 1
            }
            else {
                Write-Host "[P4] 语义核对通过。"
            }
        }
    }

    $shouldVerifyBackend = $VerifyBackend -or ([bool]$ctx.backend_url -and -not $SkipBackendVerify)
    if ($rc -eq 0 -and $shouldVerifyBackend) {
        if (-not $latestRunDir) {
            Write-Host "[Stage B] 失败：未找到本轮运行证据目录（label=$Label），拒绝跳过后端裁判"
            $rc = 1
        }
        else {
            Write-Host "[Stage B] 运行后端裁判核对（verify_portable_backend.py）..."
            $beReport = Join-Path $latestRunDir.FullName 'backend-verify-report.json'
            $beArgs = @(
                (Join-Path $suiteDir 'verify_portable_backend.py'),
                '--run-dir', $latestRunDir.FullName,
                '--manifest', $manifestFile,
                '--backend-url', $ctx.backend_url,
                '--project', $ctx.project_code,
                '--mdb', $ctx.mdb,
                '--timeout-sec', ([string]$BackendTimeoutSec),
                '--report', $beReport
            )
            if ($ctx.surreal_url) { $beArgs += @('--surreal-url', $ctx.surreal_url) }
            if ($ctx.surreal_ns) { $beArgs += @('--surreal-ns', $ctx.surreal_ns) }
            if ($ctx.surreal_db) { $beArgs += @('--surreal-db', $ctx.surreal_db) }
            if ($ctx.dboption_path) { $beArgs += @('--dboption', $ctx.dboption_path) }
            if ($ctx.rvm_verify_exe) { $beArgs += @('--rvm-verify-exe', $ctx.rvm_verify_exe) }
            if ($selectedCases.Count -eq 0) { $beArgs += '--allow-zero-cases' }
            $beOut = & python -I @beArgs 2>&1
            if ($LASTEXITCODE -ne 0) {
                Write-Host "[Stage B] 后端裁判未通过（exit=$LASTEXITCODE）："
                Write-Host ($beOut -join "`n")
                Update-RunResultForGateFailure -RunDir $latestRunDir.FullName -FailedGate 'backend'
                $rc = 1
            }
            else {
                Write-Host "[Stage B] 后端裁判全部通过（报告：$beReport）。"
            }
        }
    }
}

if (-not $CheckOnly -and $rc -notin @(2, 6, 7, 8) -and $cfg.PSObject.Properties['runs_dir'] -and $cfg.runs_dir) {
    $pruned = Invoke-RunRetentionCleanup -RunsRoot ([string]$cfg.runs_dir) -OwnerWho $Who -KeepPass $KeepPassedRuns -KeepFail $KeepFailedRuns
    if ($pruned.pruned_dirs -gt 0) {
        Write-Host "[P7] 保留策略已清理 $($pruned.pruned_dirs) 个旧目录的大文件，释放 $([math]::Round($pruned.freed_bytes / 1MB, 2)) MB。"
    }
}
exit $rc
