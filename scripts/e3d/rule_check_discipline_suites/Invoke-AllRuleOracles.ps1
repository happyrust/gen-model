#requires -Version 7
[CmdletBinding()]
param(
    [ValidateSet('all', 'layout', 'inst', 'elec', 'hvac', 'hyd')]
    [string]$Discipline = 'all',
    [string]$ReadbackSummary = '',
    [string]$ServerUrl = '',
    [string]$SnapshotDir = '',
    [string]$OutputDir = '',
    [switch]$CheckOnly,
    [switch]$VerifyOracleControls,
    [switch]$StrictTraps,
    [int]$TimeoutSecs = 120
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$suitesRoot = $PSScriptRoot
$repoRoot = (Resolve-Path -LiteralPath (Join-Path $suitesRoot '..\..\..')).Path
$layoutSuiteDir = Join-Path $repoRoot 'scripts\e3d\rule_check_layout_suite'

$suiteRegistry = [ordered]@{
    layout = @{ code = 'layout'; discipline = '布置'; dir = $layoutSuiteDir }
    inst   = @{ code = 'inst';   discipline = '仪控'; dir = (Join-Path $suitesRoot 'inst') }
    elec   = @{ code = 'elec';   discipline = '电气'; dir = (Join-Path $suitesRoot 'elec') }
    hvac   = @{ code = 'hvac';   discipline = '通风'; dir = (Join-Path $suitesRoot 'hvac') }
    hyd    = @{ code = 'hyd';    discipline = '水工'; dir = (Join-Path $suitesRoot 'hyd') }
}

function Write-Utf8NoBom([string]$Path, [string]$Text) {
    $parent = Split-Path -Parent $Path
    if ($parent) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
    [System.IO.File]::WriteAllText($Path, $Text, (New-Object System.Text.UTF8Encoding $false))
}

function Get-OptionalProp($Obj, [string]$Name, $Default = $null) {
    if ($null -eq $Obj) { return $Default }
    if ($Obj -is [System.Collections.IDictionary]) {
        if ($Obj.Contains($Name) -and $null -ne $Obj[$Name]) { return $Obj[$Name] }
        return $Default
    }
    $prop = $Obj.PSObject.Properties[$Name]
    if ($null -ne $prop -and $null -ne $prop.Value) { return $prop.Value }
    return $Default
}

function Get-OptionalArray($Obj, [string]$Name) {
    $val = Get-OptionalProp $Obj $Name $null
    if ($null -eq $val) { return @() }
    return @($val | Where-Object { $null -ne $_ })
}

function Normalize-Refno([string]$Raw) {
    if ([string]::IsNullOrWhiteSpace($Raw)) { return '' }
    $t = $Raw.Trim().TrimStart('=')
    if ($t -match '^(\d+)[/_](\d+)$') {
        return "$($Matches[1])_$($Matches[2])"
    }
    return $t
}

function Get-RustRuleCatalog([string]$RepoRootPath) {
    $rcDir = Join-Path $RepoRootPath 'src\fast_model\rule_check'
    $sources = @(
        @{ engine = 'spatial'; table = 'RULES';      path = (Join-Path $rcDir 'mod.rs') },
        @{ engine = 'bran';    table = 'BRAN_RULES'; path = (Join-Path $rcDir 'bran_rules.rs') },
        @{ engine = 'rooms';   table = 'ROOM_RULES'; path = (Join-Path $rcDir 'room_rules.rs') },
        @{ engine = 'attrs';   table = 'ATTR_RULES'; path = (Join-Path $rcDir 'attr_rules.rs') }
    )
    $catalog = [System.Collections.Generic.Dictionary[string, object]]::new([System.StringComparer]::Ordinal)
    $catalogErrors = New-Object System.Collections.Generic.List[string]

    foreach ($src in $sources) {
        if (-not (Test-Path -LiteralPath $src.path -PathType Leaf)) {
            $catalogErrors.Add("Missing Rust rule catalog source: $($src.path)")
            continue
        }
        $rawText = Get-Content -LiteralPath $src.path -Raw -Encoding UTF8
        $normalizedText = $rawText -replace "`r`n", "`n"
        $headerMatch = [regex]::Match($normalizedText, "pub static $($src.table):\s*&\[[^\]]+\]\s*=\s*&\[")
        if (-not $headerMatch.Success) {
            $catalogErrors.Add("Could not locate static table $($src.table) in $($src.path)")
            continue
        }
        $bodyStart = $headerMatch.Index + $headerMatch.Length
        $bodyEnd = $normalizedText.IndexOf("`n];", $bodyStart)
        if ($bodyEnd -lt 0) {
            $catalogErrors.Add("Could not locate closing ]; for static table $($src.table) in $($src.path)")
            continue
        }
        $tableText = $normalizedText.Substring($bodyStart, $bodyEnd - $bodyStart)
        $idMatches = [regex]::Matches($tableText, '(?m)^\s*id:\s*"([^"]+)"')
        for ($i = 0; $i -lt $idMatches.Count; $i++) {
            $m = $idMatches[$i]
            $rid = $m.Groups[1].Value
            $start = $m.Index
            $end = if ($i + 1 -lt $idMatches.Count) { $idMatches[$i + 1].Index } else { $tableText.Length }
            $chunk = $tableText.Substring($start, $end - $start)
            $im = [regex]::Match($chunk, '\bissue:\s*(\d+)')
            $dm = [regex]::Match($chunk, '\bdiscipline:\s*"([^"]+)"')
            if (-not $im.Success -or -not $dm.Success) {
                $catalogErrors.Add("Incomplete rule entry for '$rid' in $($src.path)")
                continue
            }
            if ($catalog.ContainsKey($rid)) {
                $catalogErrors.Add("Duplicate built-in rule id '$rid' detected across Rust catalogs")
                continue
            }
            $catalog[$rid] = [ordered]@{
                rule_id    = $rid
                issue      = [int]$im.Groups[1].Value
                engine     = $src.engine
                discipline = $dm.Groups[1].Value
            }
        }
    }
    return [ordered]@{
        catalog = $catalog
        errors  = @($catalogErrors.ToArray())
    }
}

function Get-PmlDeclaredNames([string]$PmlDir) {
    $names = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    if (-not (Test-Path -LiteralPath $PmlDir -PathType Container)) { return $names }
    foreach ($mac in Get-ChildItem -LiteralPath $PmlDir -Filter '*.mac' -File | Sort-Object Name) {
        foreach ($line in Get-Content -LiteralPath $mac.FullName -Encoding UTF8) {
            $trim = $line.Trim()
            if ($trim.StartsWith('--')) { continue }
            if ($trim -match '^NEW\s+[A-Z0-9]+\s+(/\S+)') {
                [void]$names.Add($Matches[1])
            }
        }
    }
    return $names
}

function Test-SuiteStatic([string]$Code, [string]$ExpectedDisc, $Spec, [string]$PmlDir) {
    $errors = New-Object System.Collections.Generic.List[string]
    if ((Get-OptionalProp $Spec 'schema_version') -ne 1) {
        $errors.Add("[$Code] Unsupported schema_version: $(Get-OptionalProp $Spec 'schema_version')")
    }
    $disc = [string](Get-OptionalProp $Spec 'discipline' '')
    if ($disc -cne $ExpectedDisc) {
        $errors.Add("[$Code] discipline='$disc', expected '$ExpectedDisc'")
    }
    $fixtureStatus = [string](Get-OptionalProp $Spec 'fixture_status' '')
    $hasPmlDir = (Test-Path -LiteralPath $PmlDir -PathType Container) -and (@(Get-ChildItem -LiteralPath $PmlDir -Filter '*.mac' -File).Count -gt 0)
    $checkPml = $hasPmlDir -or ($fixtureStatus -eq 'e3d_verified')
    $declared = if ($checkPml) { Get-PmlDeclaredNames $PmlDir } else { $null }
    if ($checkPml -and $declared.Count -eq 0) {
        $errors.Add("[$Code] fixture_status='$fixtureStatus' requires non-empty PML declarations in $PmlDir")
    }
    if (-not $checkPml -and $fixtureStatus -cne 'manifest_contract') {
        $errors.Add("[$Code] Suite without pml/*.mac must explicitly set fixture_status='manifest_contract'")
    }

    $siteList = @(Get-OptionalArray $Spec 'scope_sites')
    if ($siteList.Count -eq 0) {
        $errors.Add("[$Code] scope_sites must not be empty")
    }
    $pathSite = [string](Get-OptionalProp $Spec 'path_site' '')
    $struSite = [string](Get-OptionalProp $Spec 'stru_site' '')
    if ($checkPml) {
        $allSites = @($siteList)
        if ($pathSite) { $allSites += $pathSite }
        if ($struSite) { $allSites += $struSite }
        foreach ($site in $allSites) {
            if ($site -and -not $declared.Contains([string]$site)) {
                $errors.Add("[$Code] Site not declared in pml/*.mac: $site")
            }
        }
    }

    $seenRules = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    $seenCases = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    $validEngines = @('spatial', 'bran', 'rooms', 'attrs')
    $validExpects = @('must_trigger', 'must_pass', 'known_edge_trap')
    $validAttrsScopeModes = @('', 'none', 'path_site', 'explicit_refnos')

    $rulesArr = @(Get-OptionalArray $Spec 'rules')
    if ($rulesArr.Count -eq 0) {
        $errors.Add("[$Code] rules array must not be empty")
    }

    foreach ($r in $rulesArr) {
        $rid = [string](Get-OptionalProp $r 'rule_id' '')
        $eng = [string](Get-OptionalProp $r 'engine' '')
        $issueRaw = Get-OptionalProp $r 'issue' $null
        if (-not $rid) { $errors.Add("[$Code] Empty rule_id"); continue }
        if ($null -eq $issueRaw) { $errors.Add("[$Code] Rule $rid missing issue number") }
        if (-not $seenRules.Add($rid)) { $errors.Add("[$Code] Duplicate rule_id: $rid") }
        if ($validEngines -notcontains $eng) {
            $errors.Add("[$Code] Rule $rid has invalid engine: $eng")
        }
        $attrsScopeMode = [string](Get-OptionalProp $r 'attrs_scope_mode' '')
        if ($validAttrsScopeModes -notcontains $attrsScopeMode) {
            $errors.Add("[$Code] Rule $rid has invalid attrs_scope_mode: $attrsScopeMode")
        }
        if ($attrsScopeMode -eq 'path_site' -and -not $pathSite) {
            $errors.Add("[$Code] Rule $rid sets attrs_scope_mode='path_site' but suite does not declare top-level path_site")
        }

        $cases = @(Get-OptionalArray $r 'cases')
        $hasTrigger = $false
        $hasPass = $false
        foreach ($c in $cases) {
            $cid = [string](Get-OptionalProp $c 'case_id' '')
            if (-not $cid -or -not $seenCases.Add("$rid::$cid")) {
                $errors.Add("[$Code] Missing or duplicate case_id '$cid' in rule $rid")
            }
            $exp = [string](Get-OptionalProp $c 'expect' '')
            if ($validExpects -notcontains $exp) {
                $errors.Add("[$Code] Rule $rid case $cid has invalid expect: $exp")
            }
            if ($exp -eq 'must_trigger') { $hasTrigger = $true }
            if ($exp -eq 'must_pass') { $hasPass = $true }
            $ideal = [string](Get-OptionalProp $c 'ideal_expect' '')
            if ($exp -eq 'known_edge_trap' -and @('must_trigger', 'must_pass') -notcontains $ideal) {
                $errors.Add("[$Code] Rule $rid trap $cid missing valid ideal_expect")
            }
            $src = [string](Get-OptionalProp $c 'source' '')
            $tgt = [string](Get-OptionalProp $c 'target' '')
            $brn = [string](Get-OptionalProp $c 'branch' '')
            $rm  = [string](Get-OptionalProp $c 'room_num' '')
            $caseScopeRefs = @(Get-OptionalArray $c 'scope_refnos')

            if ($checkPml) {
                foreach ($pair in @(@('source', $src), @('target', $tgt), @('branch', $brn))) {
                    if ($pair[1] -and -not $declared.Contains($pair[1])) {
                        $errors.Add("[$Code] Rule $rid case $cid references undeclared PML name $($pair[0])=$($pair[1])")
                    }
                }
                foreach ($sr in $caseScopeRefs) {
                    if ($sr -and -not $declared.Contains([string]$sr)) {
                        $errors.Add("[$Code] Rule $rid case $cid references undeclared PML scope_refno=$sr")
                    }
                }
            }
            if ($eng -eq 'spatial' -and (-not $src -or -not $tgt)) {
                $errors.Add("[$Code] Spatial rule $rid case $cid must declare both source and target")
            }
            if ($eng -eq 'bran' -and (-not $brn -or -not $src)) {
                $errors.Add("[$Code] BRAN rule $rid case $cid must declare both branch and source")
            }
            if ($eng -eq 'rooms' -and (-not $rm -or -not $src)) {
                $errors.Add("[$Code] Rooms rule $rid case $cid must declare both room_num and source")
            }
            if ($eng -eq 'attrs' -and -not $src) {
                $errors.Add("[$Code] Attrs rule $rid case $cid must declare source")
            }
            if ($eng -eq 'attrs' -and $attrsScopeMode -eq 'explicit_refnos' -and $caseScopeRefs.Count -lt 2) {
                $errors.Add("[$Code] Attrs rule $rid case $cid with attrs_scope_mode=explicit_refnos must declare >=2 scope_refnos")
            }
        }
        if (-not $hasTrigger) { $errors.Add("[$Code] Rule $rid has no must_trigger case") }
        if (-not $hasPass) { $errors.Add("[$Code] Rule $rid has no must_pass case") }
    }
    return ,@($errors.ToArray())
}

function Test-CatalogParity($RustCatalog, $LoadedSpecs) {
    $errors = New-Object System.Collections.Generic.List[string]
    $covered = [System.Collections.Generic.Dictionary[string, string]]::new([System.StringComparer]::Ordinal)
    foreach ($code in $LoadedSpecs.Keys) {
        $spec = $LoadedSpecs[$code]
        $specDisc = [string](Get-OptionalProp $spec 'discipline' '')
        foreach ($r in @(Get-OptionalArray $spec 'rules')) {
            $rid = [string](Get-OptionalProp $r 'rule_id' '')
            if (-not $rid) { continue }
            if ($covered.ContainsKey($rid)) {
                $errors.Add("Rule $rid declared in multiple suites: $($covered[$rid]) and $code")
                continue
            }
            $covered[$rid] = $code
            if (-not $RustCatalog.ContainsKey($rid)) {
                $errors.Add("[$code] Oracle rule '$rid' does not exist (case-sensitive) in live Rust rule catalog")
                continue
            }
            $meta = $RustCatalog[$rid]
            $issueVal = Get-OptionalProp $r 'issue' $null
            $engVal = [string](Get-OptionalProp $r 'engine' '')
            if ($null -eq $issueVal -or [int]$issueVal -ne $meta.issue) {
                $errors.Add("[$code] Rule $rid issue=$issueVal mismatches Rust catalog issue=$($meta.issue)")
            }
            if ($engVal -cne $meta.engine) {
                $errors.Add("[$code] Rule $rid engine='$engVal' mismatches Rust catalog engine='$($meta.engine)'")
            }
            if ($specDisc -cne $meta.discipline) {
                $errors.Add("[$code] Rule $rid discipline='$specDisc' mismatches Rust catalog discipline='$($meta.discipline)'")
            }
        }
    }
    foreach ($rid in ($RustCatalog.Keys | Sort-Object)) {
        if (-not $covered.ContainsKey($rid)) {
            $meta = $RustCatalog[$rid]
            $errors.Add("Built-in Rust rule missing from oracle suites: $rid (#$($meta.issue), $($meta.discipline), $($meta.engine))")
        }
    }
    return ,@($errors.ToArray())
}

function Build-RefnoMap($ReadbackObj) {
    $map = @{}
    foreach ($el in @(Get-OptionalArray $ReadbackObj 'elements')) {
        $name = [string](Get-OptionalProp $el 'name' '')
        $ref = Normalize-Refno ([string](Get-OptionalProp $el 'refno' ''))
        if ($name -and $ref) { $map[$name] = $ref }
    }
    foreach ($st in @(Get-OptionalArray $ReadbackObj 'steps')) {
        $refsObj = Get-OptionalProp $st 'refs' $null
        if ($null -ne $refsObj) {
            foreach ($prop in $refsObj.PSObject.Properties) {
                $name = [string]$prop.Name
                $ref = Normalize-Refno ([string]$prop.Value)
                if ($name -and $ref -and -not $map.ContainsKey($name)) {
                    $map[$name] = $ref
                }
            }
        }
    }
    return $map
}

function Find-MatchingViolations(
    [string]$Engine,
    $RuleResult,
    [string]$SrcRef,
    [string]$TgtRef,
    [string]$BranRef,
    [string]$RoomNum,
    [bool]$Symmetric
) {
    $matched = New-Object System.Collections.Generic.List[object]
    if ($null -eq $RuleResult) { return ,@() }
    foreach ($v in @(Get-OptionalArray $RuleResult 'violations')) {
        $hl = @(@(Get-OptionalArray $v 'highlight_refnos') | ForEach-Object { Normalize-Refno ([string]$_) })
        if ($Engine -eq 'spatial') {
            $vs = Normalize-Refno ([string](Get-OptionalProp (Get-OptionalProp $v 'source') 'refno' ''))
            $vt = Normalize-Refno ([string](Get-OptionalProp (Get-OptionalProp $v 'target') 'refno' ''))
            $direct = ($vs -eq $SrcRef -and $vt -eq $TgtRef)
            $swapped = ($Symmetric -and $vs -eq $TgtRef -and $vt -eq $SrcRef)
            if ($direct -or $swapped) { $matched.Add($v) }
        } elseif ($Engine -eq 'bran') {
            $vb = Normalize-Refno ([string](Get-OptionalProp $v 'branch_refno' ''))
            if ($BranRef -and ($vb -ne $BranRef)) { continue }
            $vs = Normalize-Refno ([string](Get-OptionalProp (Get-OptionalProp $v 'source') 'refno' ''))
            $vt = Normalize-Refno ([string](Get-OptionalProp (Get-OptionalProp $v 'target') 'refno' ''))
            $srcHit = ($vs -eq $SrcRef -or $vt -eq $SrcRef -or ($hl -contains $SrcRef))
            if (-not $srcHit) { continue }
            if ($TgtRef) {
                $tgtHit = ($vt -eq $TgtRef -or $vs -eq $TgtRef -or ($hl -contains $TgtRef))
                if (-not $tgtHit) { continue }
            }
            $matched.Add($v)
        } elseif ($Engine -eq 'rooms') {
            $vr = [string](Get-OptionalProp $v 'room_num' '')
            if ($RoomNum -and ($vr.Trim().ToUpperInvariant() -cne $RoomNum.Trim().ToUpperInvariant())) { continue }
            $srcList = @(@(Get-OptionalArray $v 'source_refnos') | ForEach-Object { Normalize-Refno ([string]$_) })
            $tgtList = @(@(Get-OptionalArray $v 'target_refnos') | ForEach-Object { Normalize-Refno ([string]$_) })
            $srcHit = (($srcList -contains $SrcRef) -or ($hl -contains $SrcRef))
            if (-not $srcHit) { continue }
            if ($TgtRef) {
                $tgtHit = (($tgtList -contains $TgtRef) -or ($hl -contains $TgtRef))
                if (-not $tgtHit) { continue }
            }
            $matched.Add($v)
        } elseif ($Engine -eq 'attrs') {
            $vs = Normalize-Refno ([string](Get-OptionalProp $v 'source_refno' ''))
            $vt = Normalize-Refno ([string](Get-OptionalProp $v 'target_refno' ''))
            $vr = [string](Get-OptionalProp $v 'room_num' '')
            if ($RoomNum -and ($vr.Trim().ToUpperInvariant() -cne $RoomNum.Trim().ToUpperInvariant())) { continue }
            $srcHit = ($vs -eq $SrcRef -or ($hl -contains $SrcRef))
            if (-not $srcHit) { continue }
            if ($TgtRef -and $vt -ne $TgtRef -and ($hl -notcontains $TgtRef)) { continue }
            $matched.Add($v)
        }
    }
    return ,@($matched.ToArray())
}

function Evaluate-SuiteOracle([string]$Code, $Spec, $RefMap, $Payloads, [bool]$StrictTrapsFlag) {
    $missingNames = New-Object System.Collections.Generic.List[string]
    $warnings = New-Object System.Collections.Generic.List[string]
    $inconclusiveGlobal = $false

    foreach ($site in @(Get-OptionalArray $Spec 'scope_sites')) {
        if (-not $RefMap.ContainsKey([string]$site)) {
            $missingNames.Add([string]$site)
            $inconclusiveGlobal = $true
        }
    }

    $usedEngines = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    foreach ($r in @(Get-OptionalArray $Spec 'rules')) {
        [void]$usedEngines.Add([string](Get-OptionalProp $r 'engine' ''))
    }

    $requiredTreeKeys = New-Object System.Collections.Generic.List[string]
    if ($usedEngines.Contains('spatial')) {
        $requiredTreeKeys.Add('spatial_aabb')
        $requiredTreeKeys.Add('spatial_precise')
    }
    if ($usedEngines.Contains('rooms')) { $requiredTreeKeys.Add('rooms') }
    if ($usedEngines.Contains('attrs')) { $requiredTreeKeys.Add('attrs') }

    foreach ($tk in $requiredTreeKeys) {
        $resp = if ($Payloads.ContainsKey($tk)) { $Payloads[$tk] } else { $null }
        if ($null -eq $resp) {
            $inconclusiveGlobal = $true
            $warnings.Add("missing payload: $tk")
            continue
        }
        $ts = [string](Get-OptionalProp $resp 'tree_state' '')
        if ($ts -cne 'Ready') {
            $inconclusiveGlobal = $true
            $warnings.Add("$tk tree_state='$ts' (expected Ready)")
        }
    }

    if ($usedEngines.Contains('spatial')) {
        $precPayload = if ($Payloads.ContainsKey('spatial_precise')) { $Payloads['spatial_precise'] } else { $null }
        if ($null -ne $precPayload) {
            $isPrec = [bool](Get-OptionalProp $precPayload 'precise' $false)
            $pStatus = [string](Get-OptionalProp $precPayload 'precise_status' '')
            if (-not $isPrec) {
                $inconclusiveGlobal = $true
                $warnings.Add('spatial_precise.precise is false')
            }
            if ($pStatus -cne 'full') {
                $inconclusiveGlobal = $true
                $warnings.Add("spatial_precise.precise_status='$pStatus' (expected full)")
            }
        }
    }

    if ($usedEngines.Contains('bran')) {
        $branPayload = if ($Payloads.ContainsKey('bran')) { $Payloads['bran'] } else { $null }
        if ($null -eq $branPayload) {
            $inconclusiveGlobal = $true
            $warnings.Add('missing payload: bran')
        } else {
            $bf = [int](Get-OptionalProp $branPayload 'brans_failed' 0)
            $bm = [int](Get-OptionalProp $branPayload 'brans_missing_db' 0)
            $bc = [int](Get-OptionalProp $branPayload 'brans_checked' 0)
            if ($bf -gt 0) {
                $inconclusiveGlobal = $true
                $warnings.Add("bran brans_failed=$bf (expected 0)")
            }
            if ($bm -gt 0) {
                $inconclusiveGlobal = $true
                $warnings.Add("bran brans_missing_db=$bm (expected 0)")
            }
            if ($bc -le 0) {
                $inconclusiveGlobal = $true
                $warnings.Add("bran brans_checked=$bc (expected > 0)")
            }
        }
    }

    if ($usedEngines.Contains('rooms')) {
        $roomsPayload = if ($Payloads.ContainsKey('rooms')) { $Payloads['rooms'] } else { $null }
        if ($null -ne $roomsPayload) {
            $rc = [int](Get-OptionalProp $roomsPayload 'room_count' 0)
            if ($rc -le 0) {
                $inconclusiveGlobal = $true
                $warnings.Add("rooms room_count=$rc (expected > 0)")
            }
        }
    }

    $engineMaps = @{
        spatial_aabb    = [System.Collections.Generic.Dictionary[string, object]]::new([System.StringComparer]::Ordinal)
        spatial_precise = [System.Collections.Generic.Dictionary[string, object]]::new([System.StringComparer]::Ordinal)
        bran            = [System.Collections.Generic.Dictionary[string, object]]::new([System.StringComparer]::Ordinal)
        rooms           = [System.Collections.Generic.Dictionary[string, object]]::new([System.StringComparer]::Ordinal)
        attrs           = [System.Collections.Generic.Dictionary[string, object]]::new([System.StringComparer]::Ordinal)
    }
    foreach ($key in @('spatial_aabb', 'spatial_precise', 'bran', 'rooms', 'attrs')) {
        $resp = if ($Payloads.ContainsKey($key)) { $Payloads[$key] } else { $null }
        if ($null -ne $resp) {
            foreach ($rr in @(Get-OptionalArray $resp 'results')) {
                $rrId = [string](Get-OptionalProp $rr 'id' '')
                if ($rrId) { $engineMaps[$key][$rrId] = $rr }
            }
        }
    }

    $ruleReports = New-Object System.Collections.Generic.List[object]
    $counts = [ordered]@{
        rules_total              = 0
        cases_total              = 0
        pass                     = 0
        missed_trigger           = 0
        false_positive           = 0
        measurement_out_of_range = 0
        severity_mismatch        = 0
        aabb_trap_not_seen       = 0
        trap_reproduced          = 0
        trap_resolved            = 0
        inconclusive             = 0
        aabb_to_precise_cleared  = 0
    }

    foreach ($r in @(Get-OptionalArray $Spec 'rules')) {
        $counts.rules_total++
        $rid = [string](Get-OptionalProp $r 'rule_id' '')
        $engine = [string](Get-OptionalProp $r 'engine' '')
        $sym = [bool](Get-OptionalProp $r 'symmetric_pair' $false)
        $primaryMap = if ($engine -eq 'spatial') {
            if ($engineMaps.spatial_precise.ContainsKey($rid)) { $engineMaps.spatial_precise[$rid] } else { $null }
        } else {
            if ($engineMaps[$engine].ContainsKey($rid)) { $engineMaps[$engine][$rid] } else { $null }
        }
        $aabbMap = if ($engine -eq 'spatial' -and $engineMaps.spatial_aabb.ContainsKey($rid)) { $engineMaps.spatial_aabb[$rid] } else { $null }

        if ($null -ne $primaryMap -and [bool](Get-OptionalProp $primaryMap 'truncated' $false)) {
            $inconclusiveGlobal = $true
            $warnings.Add("rule $rid ($engine) truncated=true")
        }
        if ($null -ne $aabbMap -and [bool](Get-OptionalProp $aabbMap 'truncated' $false)) {
            $inconclusiveGlobal = $true
            $warnings.Add("rule $rid (spatial_aabb) truncated=true")
        }

        $caseReports = New-Object System.Collections.Generic.List[object]
        foreach ($c in @(Get-OptionalArray $r 'cases')) {
            $counts.cases_total++
            $cid = [string](Get-OptionalProp $c 'case_id' '')
            $exp = [string](Get-OptionalProp $c 'expect' '')
            $srcName = [string](Get-OptionalProp $c 'source' '')
            $tgtName = [string](Get-OptionalProp $c 'target' '')
            $branName = [string](Get-OptionalProp $c 'branch' '')
            $roomNum = [string](Get-OptionalProp $c 'room_num' '')
            $srcRef = if ($srcName -and $RefMap.ContainsKey($srcName)) { $RefMap[$srcName] } else { '' }
            $tgtRef = if ($tgtName -and $RefMap.ContainsKey($tgtName)) { $RefMap[$tgtName] } else { '' }
            $branRef = if ($branName -and $RefMap.ContainsKey($branName)) { $RefMap[$branName] } else { '' }

            $missingForCase = @()
            if ($srcName -and -not $srcRef) { $missingForCase += $srcName; $missingNames.Add($srcName) }
            if ($tgtName -and -not $tgtRef) { $missingForCase += $tgtName; $missingNames.Add($tgtName) }
            if ($branName -and -not $branRef) { $missingForCase += $branName; $missingNames.Add($branName) }

            if ($missingForCase.Count -gt 0) {
                $counts.inconclusive++
                $caseReports.Add([ordered]@{
                    case_id = $cid; expect = $exp; verdict = 'inconclusive_missing_refno'
                    reason = "missing readback refno: $($missingForCase -join ', ')"
                    matched_count = 0; measured_mm = $null
                })
                continue
            }

            if ($null -eq $primaryMap -or ($engine -eq 'spatial' -and $null -eq $aabbMap)) {
                $counts.inconclusive++
                $caseReports.Add([ordered]@{
                    case_id = $cid; expect = $exp; verdict = 'inconclusive_missing_rule'
                    reason = "rule $rid absent from $engine response"
                    matched_count = 0; measured_mm = $null
                })
                continue
            }

            $hits = Find-MatchingViolations $engine $primaryMap $srcRef $tgtRef $branRef $roomNum $sym
            $aabbHits = if ($null -ne $aabbMap) { Find-MatchingViolations $engine $aabbMap $srcRef $tgtRef $branRef $roomNum $sym } else { @() }
            $firstHit = if ($hits.Count -gt 0) { $hits[0] } else { $null }
            $rawMeasured = Get-OptionalProp $firstHit 'measured_mm' $null
            $measured = if ($null -ne $rawMeasured) { [double]$rawMeasured } else { $null }

            if ($engine -eq 'spatial' -and $aabbHits.Count -gt 0 -and $hits.Count -eq 0) {
                $counts.aabb_to_precise_cleared++
            }

            $verdict = 'pass'
            $reason = ''
            $clearedByPrecise = [bool](Get-OptionalProp $c 'cleared_by_precise' $false)
            $minMm = Get-OptionalProp $c 'measured_min_mm' $null
            $maxMm = Get-OptionalProp $c 'measured_max_mm' $null
            $expSev = [string](Get-OptionalProp $c 'expected_severity' '')

            if ($exp -eq 'must_trigger') {
                if ($hits.Count -eq 0) {
                    $verdict = 'missed_trigger'
                    $reason = "expected violation for $srcName ($roomNum), got 0"
                    $counts.missed_trigger++
                } else {
                    if ($null -ne $minMm -and $null -ne $maxMm) {
                        if ($null -eq $measured -or $measured -lt [double]$minMm -or $measured -gt [double]$maxMm) {
                            $verdict = 'measurement_out_of_range'
                            $reason = "measured_mm=$measured outside [$minMm, $maxMm]"
                            $counts.measurement_out_of_range++
                        }
                    }
                    if ($verdict -eq 'pass' -and $expSev) {
                        $actualSev = [string](Get-OptionalProp $firstHit 'severity' '')
                        if ($actualSev -cne $expSev) {
                            $verdict = 'severity_mismatch'
                            $reason = "severity='$actualSev', expected '$expSev'"
                            $counts.severity_mismatch++
                        }
                    }
                    if ($verdict -eq 'pass') { $counts.pass++ }
                }
            } elseif ($exp -eq 'must_pass') {
                if ($hits.Count -gt 0) {
                    $verdict = 'false_positive'
                    $reason = "unexpected violation ($($hits.Count) hits, measured_mm=$measured)"
                    $counts.false_positive++
                } elseif ($clearedByPrecise -and $aabbHits.Count -eq 0) {
                    $verdict = 'aabb_trap_not_seen'
                    $reason = 'expected AABB hit cleared by precise=1, but aabb_hits=0'
                    $counts.aabb_trap_not_seen++
                } else {
                    $counts.pass++
                }
            } elseif ($exp -eq 'known_edge_trap') {
                $ideal = [string](Get-OptionalProp $c 'ideal_expect' 'must_trigger')
                $matchesIdeal = (($ideal -eq 'must_trigger' -and $hits.Count -gt 0) -or ($ideal -eq 'must_pass' -and $hits.Count -eq 0))
                if ($matchesIdeal) {
                    $verdict = 'trap_resolved'
                    $counts.trap_resolved++
                } else {
                    $verdict = 'trap_reproduced'
                    $counts.trap_reproduced++
                }
            }

            $caseReports.Add([ordered]@{
                case_id       = $cid
                expect        = $exp
                verdict       = $verdict
                reason        = $reason
                matched_count = $hits.Count
                measured_mm   = $measured
            })
        }

        $ruleReports.Add([ordered]@{
            rule_id = $rid
            issue   = [int](Get-OptionalProp $r 'issue' 0)
            engine  = $engine
            cases   = @($caseReports.ToArray())
        })
    }

    $hasFail = (
        $counts.missed_trigger -gt 0 -or
        $counts.false_positive -gt 0 -or
        $counts.measurement_out_of_range -gt 0 -or
        $counts.severity_mismatch -gt 0 -or
        $counts.aabb_trap_not_seen -gt 0 -or
        ($StrictTrapsFlag -and $counts.trap_reproduced -gt 0)
    )
    $overall = if ($inconclusiveGlobal -or $counts.inconclusive -gt 0) {
        'inconclusive'
    } elseif ($hasFail) {
        'fail'
    } else {
        'pass'
    }

    return [ordered]@{
        suite         = $Code
        discipline    = [string](Get-OptionalProp $Spec 'discipline' '')
        verdict       = $overall
        summary       = $counts
        warnings      = @($warnings.ToArray())
        missing_names = @($missingNames | Sort-Object -Unique)
        rules         = @($ruleReports.ToArray())
    }
}

function New-CannedSuiteFixture($Spec, [int]$DbSeed) {
    $nameToRef = @{}
    $elements = New-Object System.Collections.Generic.List[object]
    $state = @{ seq = 1 }
    $addRef = {
        param([string]$Name)
        if (-not $Name -or $nameToRef.ContainsKey($Name)) { return }
        $ref = "${DbSeed}_$($state.seq)"
        $state.seq++
        $nameToRef[$Name] = $ref
        $elements.Add([ordered]@{ name = $Name; refno = $ref })
    }
    foreach ($s in @(Get-OptionalArray $Spec 'scope_sites')) { & $addRef ([string]$s) }
    $ps = [string](Get-OptionalProp $Spec 'path_site' '')
    if ($ps) { & $addRef $ps }
    foreach ($r in @(Get-OptionalArray $Spec 'rules')) {
        foreach ($c in @(Get-OptionalArray $r 'cases')) {
            & $addRef ([string](Get-OptionalProp $c 'source' ''))
            & $addRef ([string](Get-OptionalProp $c 'target' ''))
            & $addRef ([string](Get-OptionalProp $c 'branch' ''))
            foreach ($sr in @(Get-OptionalArray $c 'scope_refnos')) { & $addRef ([string]$sr) }
        }
    }

    $spAabb = New-Object System.Collections.Generic.List[object]
    $spPrec = New-Object System.Collections.Generic.List[object]
    $branRes = New-Object System.Collections.Generic.List[object]
    $roomRes = New-Object System.Collections.Generic.List[object]
    $attrRes = New-Object System.Collections.Generic.List[object]
    $roomCount = 0
    $branCount = 0

    foreach ($r in @(Get-OptionalArray $Spec 'rules')) {
        $rid = [string](Get-OptionalProp $r 'rule_id' '')
        $eng = [string](Get-OptionalProp $r 'engine' '')
        $th = [double](Get-OptionalProp $r 'threshold_mm' 100.0)
        $vAabb = New-Object System.Collections.Generic.List[object]
        $vPrec = New-Object System.Collections.Generic.List[object]
        $vOther = New-Object System.Collections.Generic.List[object]

        foreach ($c in @(Get-OptionalArray $r 'cases')) {
            $exp = [string](Get-OptionalProp $c 'expect' '')
            $srcName = [string](Get-OptionalProp $c 'source' '')
            $tgtName = [string](Get-OptionalProp $c 'target' '')
            $brnName = [string](Get-OptionalProp $c 'branch' '')
            $srcRef = if ($srcName) { $nameToRef[$srcName] } else { '' }
            $tgtRef = if ($tgtName) { $nameToRef[$tgtName] } else { '' }
            $brnRef = if ($brnName) { $nameToRef[$brnName] } else { '' }
            $rmNum  = [string](Get-OptionalProp $c 'room_num' '')
            if ($rmNum) { $roomCount++ }
            if ($brnRef) { $branCount++ }
            $minMm = Get-OptionalProp $c 'measured_min_mm' $null
            $maxMm = Get-OptionalProp $c 'measured_max_mm' $null
            $meas = if ($null -ne $minMm -and $null -ne $maxMm) { ([double]$minMm + [double]$maxMm) / 2.0 } else { [Math]::Max(10.0, $th * 0.5) }
            $expSev = [string](Get-OptionalProp $c 'expected_severity' 'error')
            $cleared = [bool](Get-OptionalProp $c 'cleared_by_precise' $false)
            $ideal = [string](Get-OptionalProp $c 'ideal_expect' 'must_trigger')

            $shouldEmitPrimary = ($exp -eq 'must_trigger') -or ($exp -eq 'known_edge_trap' -and $ideal -eq 'must_trigger')
            $shouldEmitAabb = $shouldEmitPrimary -or ($exp -eq 'must_pass' -and $cleared)

            if ($eng -eq 'spatial') {
                if ($shouldEmitAabb) {
                    $vAabb.Add([ordered]@{
                        source = [ordered]@{ refno = $srcRef; noun = 'ELBO' }
                        target = [ordered]@{ refno = $tgtRef; noun = 'WALL' }
                        measured_mm = if ($cleared) { 0.0 } else { $meas }
                        threshold_mm = $th; margin_mm = ($meas - $th)
                        highlight_refnos = @($srcRef, $tgtRef); accuracy = 'aabb'
                    })
                }
                if ($shouldEmitPrimary) {
                    $vPrec.Add([ordered]@{
                        source = [ordered]@{ refno = $srcRef; noun = 'ELBO' }
                        target = [ordered]@{ refno = $tgtRef; noun = 'WALL' }
                        measured_mm = $meas; threshold_mm = $th; margin_mm = ($meas - $th)
                        highlight_refnos = @($srcRef, $tgtRef); accuracy = 'exact-surface'
                    })
                }
            } elseif ($eng -eq 'bran' -and $shouldEmitPrimary) {
                $hl = @($srcRef)
                if ($tgtRef) { $hl += $tgtRef }
                $vOther.Add([ordered]@{
                    branch_refno = $brnRef
                    source = [ordered]@{ refno = $srcRef; noun = 'ELBO' }
                    target = if ($tgtRef) { [ordered]@{ refno = $tgtRef; noun = 'VALV' } } else { $null }
                    measured_mm = $meas; threshold_mm = $th; severity = $expSev
                    highlight_refnos = $hl; detail = 'canned bran violation'
                })
            } elseif ($eng -eq 'rooms' -and $shouldEmitPrimary) {
                $hl = @($srcRef)
                $tgtArr = @()
                if ($tgtRef) { $hl += $tgtRef; $tgtArr = @($tgtRef) }
                $vOther.Add([ordered]@{
                    room_num = $rmNum
                    source_refnos = @($srcRef)
                    target_refnos = $tgtArr
                    measured_mm = $meas; threshold_mm = $th; margin_mm = ($meas - $th)
                    has_column = $false; highlight_refnos = $hl; detail = 'canned room violation'
                })
            } elseif ($eng -eq 'attrs' -and $shouldEmitPrimary) {
                $hl = @($srcRef)
                if ($tgtRef) { $hl += $tgtRef }
                $vOther.Add([ordered]@{
                    source_refno = $srcRef; source_noun = 'EQUI'
                    target_refno = if ($tgtRef) { $tgtRef } else { $null }
                    room_num = if ($rmNum) { $rmNum } else { $null }
                    measured_mm = $meas; threshold_mm = $th
                    highlight_refnos = $hl; detail = 'canned attr violation'
                })
            }
        }

        if ($eng -eq 'spatial') {
            $spAabb.Add([ordered]@{ id = $rid; violation_total = $vAabb.Count; violations = @($vAabb.ToArray()); truncated = $false })
            $spPrec.Add([ordered]@{ id = $rid; violation_total = $vPrec.Count; violations = @($vPrec.ToArray()); truncated = $false })
        } elseif ($eng -eq 'bran') {
            $branRes.Add([ordered]@{ id = $rid; violation_total = $vOther.Count; violations = @($vOther.ToArray()); truncated = $false })
        } elseif ($eng -eq 'rooms') {
            $roomRes.Add([ordered]@{ id = $rid; rooms_checked = [Math]::Max(1, $roomCount); violation_total = $vOther.Count; violations = @($vOther.ToArray()); truncated = $false })
        } elseif ($eng -eq 'attrs') {
            $attrRes.Add([ordered]@{ id = $rid; checked_items = 2; violation_total = $vOther.Count; violations = @($vOther.ToArray()); truncated = $false })
        }
    }

    return [ordered]@{
        readback = [ordered]@{ elements = @($elements.ToArray()) }
        payloads = [ordered]@{
            spatial_aabb    = [ordered]@{ tree_state = 'Ready'; precise = $false; results = @($spAabb.ToArray()) }
            spatial_precise = [ordered]@{ tree_state = 'Ready'; precise = $true; precise_status = 'full'; results = @($spPrec.ToArray()) }
            bran            = [ordered]@{ brans_total = [Math]::Max(1, $branCount); brans_checked = [Math]::Max(1, $branCount); brans_missing_db = 0; brans_failed = 0; results = @($branRes.ToArray()) }
            rooms           = [ordered]@{ tree_state = 'Ready'; room_count = [Math]::Max(1, $roomCount); results = @($roomRes.ToArray()) }
            attrs           = [ordered]@{ tree_state = 'Ready'; results = @($attrRes.ToArray()) }
        }
    }
}

function Convert-ToUnifiedHtmlReport($UnifiedReport) {
    $enc = { param([string]$s) [System.Net.WebUtility]::HtmlEncode($s) }
    $rows = New-Object System.Text.StringBuilder
    foreach ($sr in $UnifiedReport.suites) {
        $s = $sr.summary
        [void]$rows.AppendLine(
            "<tr><td>$(& $enc $sr.suite)</td><td>$(& $enc $sr.discipline)</td><td><strong>$(& $enc $sr.verdict.ToUpper())</strong></td>" +
            "<td>$($s.rules_total)</td><td>$($s.cases_total)</td><td>$($s.pass)</td><td>$($s.missed_trigger)</td>" +
            "<td>$($s.false_positive)</td><td>$($s.measurement_out_of_range)</td><td>$($s.severity_mismatch)</td>" +
            "<td>$($s.aabb_trap_not_seen)</td><td>$($s.trap_reproduced)</td><td>$($s.inconclusive)</td></tr>"
        )
    }
    return @"
<!doctype html>
<html lang="zh-CN">
<head><meta charset="utf-8"><title>Rule-Check Multi-Discipline Oracle Report</title>
<style>body{font-family:system-ui,sans-serif;margin:24px}table{border-collapse:collapse;width:100%}th,td{border:1px solid #d0d7de;padding:6px 10px;text-align:left}th{background:#f6f8fa}</style>
</head>
<body>
<h1>Rule-Check All-Disciplines Oracle Report ($(& $enc $UnifiedReport.verdict.ToUpper()))</h1>
<p>Generated: $(& $enc $UnifiedReport.generated_at) | Total Rules: $($UnifiedReport.totals.rules_total) | Total Cases: $($UnifiedReport.totals.cases_total)</p>
<table>
<thead><tr><th>Suite</th><th>Discipline</th><th>Verdict</th><th>Rules</th><th>Cases</th><th>Pass</th><th>Missed</th><th>False Pos</th><th>Drift</th><th>Sev Mismatch</th><th>AABB Trap Miss</th><th>Traps Repro</th><th>Inconclusive</th></tr></thead>
<tbody>
$($rows.ToString())
</tbody>
</table>
</body></html>
"@
}

# 1. Load all 5 manifests and run static validation BEFORE catalog parity
$loadedSpecs = [ordered]@{}
$staticErrors = New-Object System.Collections.Generic.List[string]
foreach ($code in $suiteRegistry.Keys) {
    $entry = $suiteRegistry[$code]
    $manifestPath = Join-Path $entry.dir 'expected-cases.json'
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        $staticErrors.Add("[$code] Missing manifest: $manifestPath")
        continue
    }
    try {
        $spec = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    } catch {
        $staticErrors.Add("[$code] Invalid JSON in ${manifestPath}: $($_.Exception.Message)")
        continue
    }
    $loadedSpecs[$code] = $spec
    $errs = Test-SuiteStatic $code $entry.discipline $spec (Join-Path $entry.dir 'pml')
    foreach ($e in $errs) { $staticErrors.Add($e) }
}

$rustCatResult = Get-RustRuleCatalog $repoRoot
foreach ($e in $rustCatResult.errors) { $staticErrors.Add($e) }

if ($staticErrors.Count -gt 0) {
    $staticErrors | ForEach-Object { Write-Host "[ORACLE-STATIC FAIL] $_" }
    exit 2
}

$rustCatalog = $rustCatResult.catalog
$parityErrors = Test-CatalogParity $rustCatalog $loadedSpecs
if ($parityErrors.Count -gt 0) {
    $parityErrors | ForEach-Object { Write-Host "[ORACLE-CATALOG FAIL] $_" }
    exit 2
}

$totalRules = ($loadedSpecs.Values | ForEach-Object { @(Get-OptionalArray $_ 'rules').Count } | Measure-Object -Sum).Sum
$totalCases = ($loadedSpecs.Values | ForEach-Object { @(Get-OptionalArray $_ 'rules' | ForEach-Object { @(Get-OptionalArray $_ 'cases').Count }) } | Measure-Object -Sum).Sum
Write-Host "[ORACLE-STATIC OK] Verified $totalRules/$($rustCatalog.Count) built-in Rust rules ($totalCases cases) across 5 disciplines (layout/inst/elec/hvac/hyd)"
if ($CheckOnly) { exit 0 }

# 2. Seeded mutation controls across all 5 disciplines and all 4 engines (18 controls)
if ($VerifyOracleControls) {
    $fixtures = @{}
    $dbSeed = 7100
    foreach ($code in $loadedSpecs.Keys) {
        $fixtures[$code] = (New-CannedSuiteFixture $loadedSpecs[$code] $dbSeed) | ConvertTo-Json -Depth 12
        $dbSeed += 10
    }
    function Clone-SuiteFix([string]$Code) { return ($fixtures[$Code] | ConvertFrom-Json) }
    function Eval-SuiteFix([string]$Code, $Fix) {
        return Evaluate-SuiteOracle $Code $loadedSpecs[$Code] (Build-RefnoMap $Fix.readback) @{
            spatial_aabb    = $Fix.payloads.spatial_aabb
            spatial_precise = $Fix.payloads.spatial_precise
            bran            = $Fix.payloads.bran
            rooms           = $Fix.payloads.rooms
            attrs           = $Fix.payloads.attrs
        } $true
    }

    $controls = New-Object System.Collections.Generic.List[object]

    # 1. Clean baseline across all 5 suites + layout aabb_to_precise_cleared == 2
    $allCleanOk = $true
    $cleanRules = 0; $cleanCases = 0; $layoutCleared = 0
    foreach ($code in $loadedSpecs.Keys) {
        $r = Eval-SuiteFix $code (Clone-SuiteFix $code)
        $cleanRules += $r.summary.rules_total
        $cleanCases += $r.summary.cases_total
        if ($code -eq 'layout') { $layoutCleared = $r.summary.aabb_to_precise_cleared }
        if ($r.verdict -ne 'pass' -or $r.summary.missed_trigger -ne 0 -or $r.summary.false_positive -ne 0 -or $r.summary.inconclusive -ne 0) {
            $allCleanOk = $false
        }
    }
    $controls.Add([ordered]@{ name = 'all_5_suites_clean_baseline'; ok = ($allCleanOk -and $cleanRules -eq $rustCatalog.Count -and $layoutCleared -eq 2); verdict = $(if ($allCleanOk) { 'pass' } else { 'fail' }); detail = "rules=$cleanRules cases=$cleanCases layout_aabb_cleared=$layoutCleared" })

    # 2. spatial missed trigger (inst-001)
    $f2 = Clone-SuiteFix 'inst'
    $rInst = $f2.payloads.spatial_precise.results | Where-Object { $_.id -eq 'inst-001' }
    $rInst.violations = @(); $rInst.violation_total = 0
    $res2 = Eval-SuiteFix 'inst' $f2
    $controls.Add([ordered]@{ name = 'spatial_missed_trigger'; ok = ($res2.verdict -eq 'fail' -and $res2.summary.missed_trigger -eq 1); verdict = $res2.verdict; detail = "missed=$($res2.summary.missed_trigger)" })

    # 3. spatial false positive (hyd-001-1)
    $f3 = Clone-SuiteFix 'hyd'
    $m3 = Build-RefnoMap $f3.readback
    $rHyd = $f3.payloads.spatial_precise.results | Where-Object { $_.id -eq 'hyd-001-1' }
    $hydPassCase = ($loadedSpecs['hyd'].rules | Where-Object { $_.rule_id -eq 'hyd-001-1' }).cases | Where-Object { $_.expect -eq 'must_pass' } | Select-Object -First 1
    $rHyd.violations = @($rHyd.violations) + @([pscustomobject]@{
        source = [pscustomobject]@{ refno = $m3[$hydPassCase.source]; noun = 'ELBO' }
        target = [pscustomobject]@{ refno = $m3[$hydPassCase.target]; noun = 'WALL' }
        measured_mm = 10.0; threshold_mm = 100.0; margin_mm = -90.0
        highlight_refnos = @($m3[$hydPassCase.source], $m3[$hydPassCase.target]); accuracy = 'exact-surface'
    })
    $rHyd.violation_total = $rHyd.violations.Count
    $res3 = Eval-SuiteFix 'hyd' $f3
    $controls.Add([ordered]@{ name = 'spatial_false_positive'; ok = ($res3.verdict -eq 'fail' -and $res3.summary.false_positive -eq 1); verdict = $res3.verdict; detail = "fp=$($res3.summary.false_positive)" })

    # 4. spatial measurement drift (inst-001)
    $f4 = Clone-SuiteFix 'inst'
    $rInst4 = $f4.payloads.spatial_precise.results | Where-Object { $_.id -eq 'inst-001' }
    $rInst4.violations[0].measured_mm = 99999.0
    $res4 = Eval-SuiteFix 'inst' $f4
    $controls.Add([ordered]@{ name = 'spatial_measurement_drift'; ok = ($res4.verdict -eq 'fail' -and $res4.summary.measurement_out_of_range -eq 1); verdict = $res4.verdict; detail = "drift=$($res4.summary.measurement_out_of_range)" })

    # 5. layout aabb_trap_not_seen (clear AABB hit on layout-001 U-wrap trap)
    $f5 = Clone-SuiteFix 'layout'
    $rLay001Aabb = $f5.payloads.spatial_aabb.results | Where-Object { $_.id -eq 'layout-001' }
    $m5 = Build-RefnoMap $f5.readback
    $uWrapRef = $m5['/RC-A-BRAN-U-WRAP-TRAP']
    $rLay001Aabb.violations = @($rLay001Aabb.violations | Where-Object { $_.source.refno -ne $uWrapRef })
    $res5 = Eval-SuiteFix 'layout' $f5
    $controls.Add([ordered]@{ name = 'layout_aabb_trap_not_seen'; ok = ($res5.verdict -eq 'fail' -and $res5.summary.aabb_trap_not_seen -eq 1); verdict = $res5.verdict; detail = "aabb_trap_miss=$($res5.summary.aabb_trap_not_seen)" })

    # 6. bran missed trigger (hyd-007)
    $f6 = Clone-SuiteFix 'hyd'
    $rBran = $f6.payloads.bran.results | Where-Object { $_.id -eq 'hyd-007' }
    $rBran.violations = @(); $rBran.violation_total = 0
    $res6 = Eval-SuiteFix 'hyd' $f6
    $controls.Add([ordered]@{ name = 'bran_missed_trigger'; ok = ($res6.verdict -eq 'fail' -and $res6.summary.missed_trigger -eq 1); verdict = $res6.verdict; detail = "missed=$($res6.summary.missed_trigger)" })

    # 7. bran false positive (hyd-007 pass case violated)
    $f7 = Clone-SuiteFix 'hyd'
    $m7 = Build-RefnoMap $f7.readback
    $rBran7 = $f7.payloads.bran.results | Where-Object { $_.id -eq 'hyd-007' }
    $branPass = ($loadedSpecs['hyd'].rules | Where-Object { $_.rule_id -eq 'hyd-007' }).cases | Where-Object { $_.expect -eq 'must_pass' } | Select-Object -First 1
    $rBran7.violations = @($rBran7.violations) + @([pscustomobject]@{
        branch_refno = $m7[$branPass.branch]
        source = [pscustomobject]@{ refno = $m7[$branPass.source]; noun = 'ELBO' }
        target = $null; measured_mm = 10.0; threshold_mm = 100.0; severity = 'error'
        highlight_refnos = @($m7[$branPass.source]); detail = 'seeded bran fp'
    })
    $res7 = Eval-SuiteFix 'hyd' $f7
    $controls.Add([ordered]@{ name = 'bran_false_positive'; ok = ($res7.verdict -eq 'fail' -and $res7.summary.false_positive -eq 1); verdict = $res7.verdict; detail = "fp=$($res7.summary.false_positive)" })

    # 8. bran severity mismatch (inst-033 semi_auto -> error)
    $f8 = Clone-SuiteFix 'inst'
    $rInst33 = $f8.payloads.bran.results | Where-Object { $_.id -eq 'inst-033' }
    $rInst33.violations[0].severity = 'error'
    $res8 = Eval-SuiteFix 'inst' $f8
    $controls.Add([ordered]@{ name = 'bran_severity_mismatch'; ok = ($res8.verdict -eq 'fail' -and $res8.summary.severity_mismatch -eq 1); verdict = $res8.verdict; detail = "sev=$($res8.summary.severity_mismatch)" })

    # 9. rooms missed trigger (elec-b22)
    $f9 = Clone-SuiteFix 'elec'
    $rRm = $f9.payloads.rooms.results | Where-Object { $_.id -eq 'elec-b22' }
    $rRm.violations = @(); $rRm.violation_total = 0
    $res9 = Eval-SuiteFix 'elec' $f9
    $controls.Add([ordered]@{ name = 'rooms_missed_trigger'; ok = ($res9.verdict -eq 'fail' -and $res9.summary.missed_trigger -eq 1); verdict = $res9.verdict; detail = "missed=$($res9.summary.missed_trigger)" })

    # 10. rooms wrong room_num (elec-b22)
    $f10 = Clone-SuiteFix 'elec'
    $rRm10 = $f10.payloads.rooms.results | Where-Object { $_.id -eq 'elec-b22' }
    $rRm10.violations[0].room_num = 'WRONG-ROOM-999'
    $res10 = Eval-SuiteFix 'elec' $f10
    $controls.Add([ordered]@{ name = 'rooms_wrong_room_num'; ok = ($res10.verdict -eq 'fail' -and $res10.summary.missed_trigger -eq 1); verdict = $res10.verdict; detail = "missed=$($res10.summary.missed_trigger)" })

    # 11. rooms false positive (elec-033 pass room violated)
    $f11 = Clone-SuiteFix 'elec'
    $m11 = Build-RefnoMap $f11.readback
    $rRm11 = $f11.payloads.rooms.results | Where-Object { $_.id -eq 'elec-033' }
    $rmPass = ($loadedSpecs['elec'].rules | Where-Object { $_.rule_id -eq 'elec-033' }).cases | Where-Object { $_.expect -eq 'must_pass' } | Select-Object -First 1
    $rRm11.violations = @($rRm11.violations) + @([pscustomobject]@{
        room_num = $rmPass.room_num
        source_refnos = @($m11[$rmPass.source])
        target_refnos = @($m11[$rmPass.target])
        measured_mm = 0.0; threshold_mm = 0.0; margin_mm = -1.0
        has_column = $false; highlight_refnos = @($m11[$rmPass.source])
        detail = 'seeded room fp'
    })
    $res11 = Eval-SuiteFix 'elec' $f11
    $controls.Add([ordered]@{ name = 'rooms_false_positive'; ok = ($res11.verdict -eq 'fail' -and $res11.summary.false_positive -eq 1); verdict = $res11.verdict; detail = "fp=$($res11.summary.false_positive)" })

    # 12. attrs missed trigger (hvac-006)
    $f12 = Clone-SuiteFix 'hvac'
    $rAttr = $f12.payloads.attrs.results | Where-Object { $_.id -eq 'hvac-006' }
    $rAttr.violations = @(); $rAttr.violation_total = 0
    $res12 = Eval-SuiteFix 'hvac' $f12
    $controls.Add([ordered]@{ name = 'attrs_missed_trigger'; ok = ($res12.verdict -eq 'fail' -and $res12.summary.missed_trigger -eq 1); verdict = $res12.verdict; detail = "missed=$($res12.summary.missed_trigger)" })

    # 13. attrs false positive (elec-042 pass case violated)
    $f13 = Clone-SuiteFix 'elec'
    $m13 = Build-RefnoMap $f13.readback
    $rAttr13 = $f13.payloads.attrs.results | Where-Object { $_.id -eq 'elec-042' }
    $attrPass = ($loadedSpecs['elec'].rules | Where-Object { $_.rule_id -eq 'elec-042' }).cases | Where-Object { $_.expect -eq 'must_pass' } | Select-Object -First 1
    $rAttr13.violations = @($rAttr13.violations) + @([pscustomobject]@{
        source_refno = $m13[$attrPass.source]; source_noun = 'CWAY'; target_refno = $null; room_num = $null
        measured_mm = $null; threshold_mm = $null; highlight_refnos = @($m13[$attrPass.source]); detail = 'seeded attr fp'
    })
    $res13 = Eval-SuiteFix 'elec' $f13
    $controls.Add([ordered]@{ name = 'attrs_false_positive'; ok = ($res13.verdict -eq 'fail' -and $res13.summary.false_positive -eq 1); verdict = $res13.verdict; detail = "fp=$($res13.summary.false_positive)" })

    # 14. missing readback refno -> inconclusive
    $f14 = Clone-SuiteFix 'hvac'
    $firstHvacSrc = $loadedSpecs['hvac'].rules[0].cases[0].source
    $f14.readback.elements = @($f14.readback.elements | Where-Object { $_.name -ne $firstHvacSrc })
    $res14 = Eval-SuiteFix 'hvac' $f14
    $controls.Add([ordered]@{ name = 'missing_readback_refno'; ok = ($res14.verdict -eq 'inconclusive' -and ($res14.missing_names -contains $firstHvacSrc)); verdict = $res14.verdict; detail = "missing=$($res14.missing_names -join ',')" })

    # 15. precise_status partial -> inconclusive
    $f15 = Clone-SuiteFix 'inst'
    $f15.payloads.spatial_precise.precise_status = 'partial'
    $res15 = Eval-SuiteFix 'inst' $f15
    $controls.Add([ordered]@{ name = 'precise_status_partial'; ok = ($res15.verdict -eq 'inconclusive' -and ($res15.warnings -join ' ') -match 'precise_status'); verdict = $res15.verdict; detail = "warnings=$($res15.warnings.Count)" })

    # 16. bran brans_failed > 0 and brans_missing_db > 0 -> inconclusive
    $f16 = Clone-SuiteFix 'hyd'
    $f16.payloads.bran.brans_failed = 1
    $f16.payloads.bran.brans_missing_db = 2
    $res16 = Eval-SuiteFix 'hyd' $f16
    $controls.Add([ordered]@{ name = 'bran_failed_and_missing_db'; ok = ($res16.verdict -eq 'inconclusive' -and ($res16.warnings -join ' ') -match 'brans_missing_db'); verdict = $res16.verdict; detail = "warnings=$($res16.warnings.Count)" })

    # 17. rooms room_count == 0 and truncated == true -> inconclusive
    $f17 = Clone-SuiteFix 'elec'
    $f17.payloads.rooms.room_count = 0
    $f17.payloads.rooms.results[0].truncated = $true
    $res17 = Eval-SuiteFix 'elec' $f17
    $controls.Add([ordered]@{ name = 'rooms_zero_and_truncated'; ok = ($res17.verdict -eq 'inconclusive' -and ($res17.warnings -join ' ') -match 'room_count=0' -and ($res17.warnings -join ' ') -match 'truncated=true'); verdict = $res17.verdict; detail = "warnings=$($res17.warnings.Count)" })

    # 18. explicit JSON null results array safe under Set-StrictMode -Version Latest
    $f18 = Clone-SuiteFix 'hyd'
    $f18.payloads.spatial_precise.results = $null
    $res18 = Eval-SuiteFix 'hyd' $f18
    $controls.Add([ordered]@{ name = 'json_null_results_strictmode'; ok = ($res18.verdict -eq 'inconclusive' -and $res18.summary.inconclusive -gt 0); verdict = $res18.verdict; detail = "inconclusive=$($res18.summary.inconclusive)" })

    $failed = @($controls | Where-Object { -not $_.ok })
    foreach ($ctrl in $controls) {
        $tag = if ($ctrl.ok) { 'PASS' } else { 'FAIL' }
        Write-Host ("  [CONTROL {0}] {1,-30} verdict={2,-12} {3}" -f $tag, $ctrl.name, $ctrl.verdict, $ctrl.detail)
    }
    if ($failed.Count -gt 0) { exit 1 }
    Write-Host "[ORACLE-CONTROLS OK] All $($controls.Count) multi-discipline / 4-engine mutation controls verified"
    exit 0
}

# 3. Live / Snapshot replay mode
if (-not $SnapshotDir -and -not $ServerUrl) {
    Write-Host "[ORACLE-USAGE ERROR] Specify -CheckOnly, -VerifyOracleControls, -ServerUrl <url>, or -SnapshotDir <dir>"
    exit 2
}
$targetCodes = if ($Discipline -eq 'all') { @($suiteRegistry.Keys) } else { @($Discipline) }
if (-not $ReadbackSummary) {
    Write-Host "[ORACLE INCONCLUSIVE] Specify -ReadbackSummary <path> when running live or snapshot replay"
    exit 3
}
if (-not (Test-Path -LiteralPath $ReadbackSummary -PathType Leaf)) {
    Write-Host "[ORACLE INCONCLUSIVE] Missing readback summary: $ReadbackSummary"
    exit 3
}
$readbackObj = Get-Content -LiteralPath $ReadbackSummary -Raw -Encoding UTF8 | ConvertFrom-Json
$refMap = Build-RefnoMap $readbackObj

$suiteReports = New-Object System.Collections.Generic.List[object]
foreach ($code in $targetCodes) {
    $spec = $loadedSpecs[$code]
    $spatialIds = @(@(Get-OptionalArray $spec 'rules') | Where-Object { $_.engine -eq 'spatial' } | ForEach-Object { $_.rule_id }) -join ','
    $branIds    = @(@(Get-OptionalArray $spec 'rules') | Where-Object { $_.engine -eq 'bran' }    | ForEach-Object { $_.rule_id }) -join ','
    $roomIds    = @(@(Get-OptionalArray $spec 'rules') | Where-Object { $_.engine -eq 'rooms' }   | ForEach-Object { $_.rule_id }) -join ','
    $attrRules  = @(@(Get-OptionalArray $spec 'rules') | Where-Object { $_.engine -eq 'attrs' })

    $payloads = @{}
    if ($SnapshotDir) {
        $subDir = Join-Path $SnapshotDir $code
        $srcDir = if (Test-Path -LiteralPath $subDir -PathType Container) { $subDir } else { $SnapshotDir }
        foreach ($pair in @(
            @('spatial_aabb', 'spatial_aabb.json'),
            @('spatial_precise', 'spatial_precise.json'),
            @('bran', 'bran.json'),
            @('rooms', 'rooms.json'),
            @('attrs', 'attrs.json')
        )) {
            $fp = Join-Path $srcDir $pair[1]
            if (Test-Path -LiteralPath $fp -PathType Leaf) {
                $payloads[$pair[0]] = Get-Content -LiteralPath $fp -Raw -Encoding UTF8 | ConvertFrom-Json
            }
        }
    } else {
        # Pre-flight: abort with exit 3 before issuing ANY HTTP query if required scope_sites or path_site are absent
        $missingScopes = @(@(Get-OptionalArray $spec 'scope_sites') | Where-Object { -not $refMap.ContainsKey([string]$_) })
        $pathSiteName = [string](Get-OptionalProp $spec 'path_site' '')
        if ($pathSiteName -and -not $refMap.ContainsKey($pathSiteName)) {
            $missingScopes += $pathSiteName
        }
        if ($missingScopes.Count -gt 0) {
            Write-Host "[ORACLE INCONCLUSIVE] [$code] Missing required scope site refnos in readback summary (refusing unscoped full-DB query): $($missingScopes -join ', ')"
            exit 3
        }

        $scopeCsv = (@(Get-OptionalArray $spec 'scope_sites' | ForEach-Object { $refMap[[string]$_] })) -join ','
        $escScope = [Uri]::EscapeDataString($scopeCsv)
        $base = $ServerUrl.TrimEnd('/')

        $endpoints = New-Object System.Collections.Generic.List[object]
        if ($spatialIds) {
            $escSp = [Uri]::EscapeDataString($spatialIds)
            $endpoints.Add(@('spatial_aabb', "$base/api/v1/rule-check/run?rules=$escSp&scope=$escScope&precise=0"))
            $endpoints.Add(@('spatial_precise', "$base/api/v1/rule-check/run?rules=$escSp&scope=$escScope&precise=1"))
        }
        if ($branIds) {
            $escBr = [Uri]::EscapeDataString($branIds)
            $endpoints.Add(@('bran', "$base/api/v1/rule-check/bran/run-all?rules=$escBr&scope=$escScope"))
        }
        if ($roomIds) {
            $escRm = [Uri]::EscapeDataString($roomIds)
            $endpoints.Add(@('rooms', "$base/api/v1/rule-check/rooms/run?rules=$escRm"))
        }
        foreach ($ep in $endpoints) {
            try {
                $payloads[$ep[0]] = Invoke-RestMethod -Uri $ep[1] -TimeoutSec $TimeoutSecs
            } catch {
                Write-Host "[ORACLE INCONCLUSIVE] [$code] HTTP request failed for $($ep[0]) ($($ep[1])): $($_.Exception.Message)"
                exit 3
            }
        }

        # Group attrs/run calls by attrs_scope_mode so elec-042/043 never receive a SITE refno and hvac-006 receives ordered support refnos
        if ($attrRules.Count -gt 0) {
            $mergedAttrResults = [System.Collections.Generic.Dictionary[string, object]]::new([System.StringComparer]::Ordinal)
            $attrTreeState = 'Ready'

            $pathScopedIds = New-Object System.Collections.Generic.List[string]
            $unscopedIds   = New-Object System.Collections.Generic.List[string]
            $explicitRules = New-Object System.Collections.Generic.List[object]
            foreach ($ar in $attrRules) {
                $mode = [string](Get-OptionalProp $ar 'attrs_scope_mode' '')
                if (-not $mode) {
                    $mode = if ($pathSiteName) { 'path_site' } else { 'none' }
                }
                if ($mode -eq 'path_site') { $pathScopedIds.Add([string]$ar.rule_id) }
                elseif ($mode -eq 'explicit_refnos') { $explicitRules.Add($ar) }
                else { $unscopedIds.Add([string]$ar.rule_id) }
            }

            $attrCalls = New-Object System.Collections.Generic.List[string]
            if ($pathScopedIds.Count -gt 0) {
                $escIds = [Uri]::EscapeDataString(($pathScopedIds.ToArray() -join ','))
                $escRef = [Uri]::EscapeDataString($refMap[$pathSiteName])
                $attrCalls.Add("$base/api/v1/rule-check/attrs/run?rules=$escIds&refno=$escRef")
            }
            if ($unscopedIds.Count -gt 0) {
                $escIds = [Uri]::EscapeDataString(($unscopedIds.ToArray() -join ','))
                $attrCalls.Add("$base/api/v1/rule-check/attrs/run?rules=$escIds")
            }
            foreach ($er in $explicitRules) {
                $escId = [Uri]::EscapeDataString([string]$er.rule_id)
                foreach ($c in @(Get-OptionalArray $er 'cases')) {
                    $caseRefs = @(@(Get-OptionalArray $c 'scope_refnos') | ForEach-Object {
                        if ($refMap.ContainsKey([string]$_)) { $refMap[[string]$_] } else { '' }
                    })
                    if (@($caseRefs | Where-Object { -not $_ }).Count -gt 0) {
                        Write-Host "[ORACLE INCONCLUSIVE] [$code] Missing explicit scope_refnos for $($er.rule_id) case $($c.case_id)"
                        exit 3
                    }
                    $escCaseRef = [Uri]::EscapeDataString(($caseRefs -join ','))
                    $attrCalls.Add("$base/api/v1/rule-check/attrs/run?rules=$escId&refno=$escCaseRef")
                }
            }

            foreach ($uri in $attrCalls) {
                try {
                    $resp = Invoke-RestMethod -Uri $uri -TimeoutSec $TimeoutSecs
                } catch {
                    Write-Host "[ORACLE INCONCLUSIVE] [$code] HTTP request failed for attrs ($uri): $($_.Exception.Message)"
                    exit 3
                }
                $ts = [string](Get-OptionalProp $resp 'tree_state' '')
                if ($ts -cne 'Ready') { $attrTreeState = $ts }
                foreach ($rr in @(Get-OptionalArray $resp 'results')) {
                    $rrId = [string](Get-OptionalProp $rr 'id' '')
                    if (-not $rrId) { continue }
                    if (-not $mergedAttrResults.ContainsKey($rrId)) {
                        $mergedAttrResults[$rrId] = [ordered]@{
                            id              = $rrId
                            violation_total = [int](Get-OptionalProp $rr 'violation_total' 0)
                            violations      = New-Object System.Collections.Generic.List[object]
                            truncated       = [bool](Get-OptionalProp $rr 'truncated' $false)
                        }
                    } else {
                        $mergedAttrResults[$rrId].violation_total += [int](Get-OptionalProp $rr 'violation_total' 0)
                        if ([bool](Get-OptionalProp $rr 'truncated' $false)) { $mergedAttrResults[$rrId].truncated = $true }
                    }
                    foreach ($v in @(Get-OptionalArray $rr 'violations')) {
                        $mergedAttrResults[$rrId].violations.Add($v)
                    }
                }
            }
            $finalAttrList = @($mergedAttrResults.Values | ForEach-Object {
                [ordered]@{
                    id = $_.id; violation_total = $_.violation_total
                    violations = @($_.violations.ToArray()); truncated = $_.truncated
                }
            })
            $payloads['attrs'] = [ordered]@{ tree_state = $attrTreeState; results = $finalAttrList }
        }
    }

    $suiteReports.Add((Evaluate-SuiteOracle $code $spec $refMap $payloads ([bool]$StrictTraps)))
}

$totals = [ordered]@{
    rules_total              = 0
    cases_total              = 0
    pass                     = 0
    missed_trigger           = 0
    false_positive           = 0
    measurement_out_of_range = 0
    severity_mismatch        = 0
    aabb_trap_not_seen       = 0
    trap_reproduced          = 0
    inconclusive             = 0
}
$overallVerdict = 'pass'
foreach ($sr in $suiteReports) {
    foreach ($k in @($totals.Keys)) { $totals[$k] += $sr.summary[$k] }
    if ($sr.verdict -eq 'inconclusive') { $overallVerdict = 'inconclusive' }
    elseif ($sr.verdict -eq 'fail' -and $overallVerdict -ne 'inconclusive') { $overallVerdict = 'fail' }
}

$unified = [ordered]@{
    schema_version = 1
    generated_at   = (Get-Date).ToUniversalTime().ToString('o')
    discipline     = $Discipline
    verdict        = $overallVerdict
    totals         = $totals
    suites         = @($suiteReports.ToArray())
}

if (-not $OutputDir) {
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $OutputDir = Join-Path $repoRoot ".agent-tmp\e3d-rule-check-oracles\$stamp"
}
New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
$jsonOut = Join-Path $OutputDir 'all_oracles_report.json'
$htmlOut = Join-Path $OutputDir 'all_oracles_report.html'
Write-Utf8NoBom $jsonOut (($unified | ConvertTo-Json -Depth 12) + "`n")
Write-Utf8NoBom $htmlOut (Convert-ToUnifiedHtmlReport $unified)

Write-Host ("[ORACLE-ALL {0}] suites={1} rules={2} cases={3} pass={4} missed={5} fp={6} drift={7} sev={8} aabb_trap={9} traps={10} inconclusive={11}" -f `
    $overallVerdict.ToUpper(), $suiteReports.Count, $totals.rules_total, $totals.cases_total, $totals.pass, `
    $totals.missed_trigger, $totals.false_positive, $totals.measurement_out_of_range, $totals.severity_mismatch, `
    $totals.aabb_trap_not_seen, $totals.trap_reproduced, $totals.inconclusive)
Write-Host "  JSON: $jsonOut"
Write-Host "  HTML: $htmlOut"

switch ($overallVerdict) {
    'pass' { exit 0 }
    'inconclusive' { exit 3 }
    default { exit 1 }
}
