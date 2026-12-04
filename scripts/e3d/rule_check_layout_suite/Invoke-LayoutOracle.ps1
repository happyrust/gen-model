#requires -Version 7
[CmdletBinding()]
param(
    [string]$ExpectedCasesPath = '',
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
$suiteDir = $PSScriptRoot
$repoRoot = (Resolve-Path -LiteralPath (Join-Path $suiteDir '..\..\..')).Path

if (-not $ExpectedCasesPath) {
    $ExpectedCasesPath = Join-Path $suiteDir 'expected-cases.json'
}
if (-not (Test-Path -LiteralPath $ExpectedCasesPath -PathType Leaf)) {
    throw "Missing expected cases file: $ExpectedCasesPath"
}

function Write-Utf8NoBom([string]$Path, [string]$Text) {
    $parent = Split-Path -Parent $Path
    if ($parent) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
    [System.IO.File]::WriteAllText($Path, $Text, (New-Object System.Text.UTF8Encoding $false))
}

function Get-OptionalProp($Obj, [string]$Name, $Default = $null) {
    if ($null -eq $Obj) { return $Default }
    if ($Obj -is [System.Collections.IDictionary]) {
        if ($Obj.Contains($Name)) { return $Obj[$Name] }
        return $Default
    }
    $prop = $Obj.PSObject.Properties[$Name]
    if ($null -ne $prop) { return $prop.Value }
    return $Default
}

function Normalize-Refno([string]$Raw) {
    if ([string]::IsNullOrWhiteSpace($Raw)) { return '' }
    $t = $Raw.Trim().TrimStart('=')
    if ($t -match '^(\d+)[/_](\d+)$') {
        return "$($Matches[1])_$($Matches[2])"
    }
    return $t
}

function Get-PmlDeclaredNames([string]$PmlDir) {
    $names = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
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

function Test-ExpectedCasesStatic($Spec, [string]$PmlDir) {
    $errors = New-Object System.Collections.Generic.List[string]
    if ((Get-OptionalProp $Spec 'schema_version') -ne 1) {
        $errors.Add("Unsupported schema_version: $(Get-OptionalProp $Spec 'schema_version')")
    }
    $rules = @(Get-OptionalProp $Spec 'rules' @())
    if ($rules.Count -ne 24) {
        $errors.Add("Expected exactly 24 layout rules (#178-#201), found $($rules.Count)")
    }
    $declared = Get-PmlDeclaredNames $PmlDir
    $siteList = @()
    $siteList += @(Get-OptionalProp $Spec 'scope_sites' @())
    $pathSite = [string](Get-OptionalProp $Spec 'path_site' '')
    $struSite = [string](Get-OptionalProp $Spec 'stru_site' '')
    if ($pathSite) { $siteList += $pathSite }
    if ($struSite) { $siteList += $struSite }
    foreach ($site in $siteList) {
        if ($site -and -not $declared.Contains([string]$site)) {
            $errors.Add("Site not declared in pml/*.mac: $site")
        }
    }

    $seenRules = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    $seenCases = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    $validEngines = @('spatial', 'bran', 'attrs')
    $validExpects = @('must_trigger', 'must_pass', 'known_edge_trap')

    foreach ($r in $rules) {
        $rid = [string](Get-OptionalProp $r 'rule_id' '')
        $eng = [string](Get-OptionalProp $r 'engine' '')
        if (-not $seenRules.Add($rid)) { $errors.Add("Duplicate rule_id: $rid") }
        if ($validEngines -notcontains $eng) {
            $errors.Add("Rule $rid has invalid engine: $eng")
        }
        $cases = @(Get-OptionalProp $r 'cases' @())
        $hasTrigger = $false
        $hasPass = $false
        foreach ($c in $cases) {
            $cid = [string](Get-OptionalProp $c 'case_id' '')
            if (-not $seenCases.Add("$rid::$cid")) {
                $errors.Add("Duplicate case_id $cid in rule $rid")
            }
            $exp = [string](Get-OptionalProp $c 'expect' '')
            if ($validExpects -notcontains $exp) {
                $errors.Add("Rule $rid case $cid has invalid expect: $exp")
            }
            if ($exp -eq 'must_trigger') { $hasTrigger = $true }
            if ($exp -eq 'must_pass') { $hasPass = $true }
            $ideal = [string](Get-OptionalProp $c 'ideal_expect' '')
            if ($exp -eq 'known_edge_trap' -and @('must_trigger', 'must_pass') -notcontains $ideal) {
                $errors.Add("Rule $rid trap $cid missing valid ideal_expect")
            }
            $src = [string](Get-OptionalProp $c 'source' '')
            $tgt = [string](Get-OptionalProp $c 'target' '')
            $brn = [string](Get-OptionalProp $c 'branch' '')
            foreach ($pair in @(@('source', $src), @('target', $tgt), @('branch', $brn))) {
                if ($pair[1] -and -not $declared.Contains($pair[1])) {
                    $errors.Add("Rule $rid case $cid references undeclared PML name $($pair[0])=$($pair[1])")
                }
            }
            if ($eng -eq 'spatial' -and (-not $src -or -not $tgt)) {
                $errors.Add("Spatial rule $rid case $cid must declare both source and target")
            }
            if ($eng -eq 'bran' -and (-not $brn -or -not $src)) {
                $errors.Add("BRAN rule $rid case $cid must declare both branch and source")
            }
            if ($eng -eq 'attrs' -and -not $src) {
                $errors.Add("Attr rule $rid case $cid must declare source")
            }
        }
        if (-not $hasTrigger) { $errors.Add("Rule $rid has no must_trigger case") }
        if (-not $hasPass) { $errors.Add("Rule $rid has no must_pass case") }
    }
    return ,@($errors.ToArray())
}

function Build-RefnoMap($ReadbackObj) {
    $map = @{}
    foreach ($el in @(Get-OptionalProp $ReadbackObj 'elements' @())) {
        $name = [string](Get-OptionalProp $el 'name' '')
        $ref = Normalize-Refno ([string](Get-OptionalProp $el 'refno' ''))
        if ($name -and $ref) { $map[$name] = $ref }
    }
    foreach ($st in @(Get-OptionalProp $ReadbackObj 'steps' @())) {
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

function Find-MatchingViolations([string]$Engine, $RuleResult, [string]$SrcRef, [string]$TgtRef, [string]$BranRef, [bool]$Symmetric) {
    $matched = New-Object System.Collections.Generic.List[object]
    if ($null -eq $RuleResult) { return ,@() }
    foreach ($v in @(Get-OptionalProp $RuleResult 'violations' @())) {
        $hlRaw = @(Get-OptionalProp $v 'highlight_refnos' @())
        $hl = @($hlRaw | ForEach-Object { Normalize-Refno ([string]$_) })
        if ($Engine -eq 'spatial') {
            $vs = Normalize-Refno ([string](Get-OptionalProp (Get-OptionalProp $v 'source') 'refno' ''))
            $vt = Normalize-Refno ([string](Get-OptionalProp (Get-OptionalProp $v 'target') 'refno' ''))
            $direct = ($vs -eq $SrcRef -and $vt -eq $TgtRef)
            $swapped = ($Symmetric -and $vs -eq $TgtRef -and $vt -eq $SrcRef)
            if ($direct -or $swapped) { $matched.Add($v) }
        } elseif ($Engine -eq 'bran') {
            $vb = Normalize-Refno ([string](Get-OptionalProp $v 'branch_refno' ''))
            if ($vb -and $BranRef -and $vb -ne $BranRef) { continue }
            $vs = Normalize-Refno ([string](Get-OptionalProp (Get-OptionalProp $v 'source') 'refno' ''))
            $vt = Normalize-Refno ([string](Get-OptionalProp (Get-OptionalProp $v 'target') 'refno' ''))
            $srcHit = ($vs -eq $SrcRef -or $vt -eq $SrcRef -or ($hl -contains $SrcRef))
            if (-not $srcHit) { continue }
            if ($TgtRef) {
                $tgtHit = ($vt -eq $TgtRef -or $vs -eq $TgtRef -or ($hl -contains $TgtRef))
                if (-not $tgtHit) { continue }
            }
            $matched.Add($v)
        } elseif ($Engine -eq 'attrs') {
            $vs = Normalize-Refno ([string](Get-OptionalProp $v 'source_refno' ''))
            $vt = Normalize-Refno ([string](Get-OptionalProp $v 'target_refno' ''))
            $srcHit = ($vs -eq $SrcRef -or ($hl -contains $SrcRef))
            if (-not $srcHit) { continue }
            if ($TgtRef -and $vt -ne $TgtRef -and ($hl -notcontains $TgtRef)) { continue }
            $matched.Add($v)
        }
    }
    return ,@($matched.ToArray())
}

function Evaluate-Oracle($Spec, $RefMap, $Payloads, [bool]$StrictTrapsFlag) {
    $missingNames = New-Object System.Collections.Generic.List[string]
    $warnings = New-Object System.Collections.Generic.List[string]
    $inconclusiveGlobal = $false

    foreach ($site in @(Get-OptionalProp $Spec 'scope_sites' @())) {
        if (-not $RefMap.ContainsKey([string]$site)) {
            $missingNames.Add([string]$site)
            $inconclusiveGlobal = $true
        }
    }

    foreach ($tk in @('spatial_aabb', 'spatial_precise', 'attrs')) {
        $resp = if ($Payloads.ContainsKey($tk)) { $Payloads[$tk] } else { $null }
        if ($null -eq $resp) {
            $inconclusiveGlobal = $true
            $warnings.Add("missing payload: $tk")
            continue
        }
        $ts = [string](Get-OptionalProp $resp 'tree_state' '')
        if ($ts -ne 'Ready') {
            $inconclusiveGlobal = $true
            $warnings.Add("$tk tree_state='$ts' (expected Ready)")
        }
    }

    $precPayload = if ($Payloads.ContainsKey('spatial_precise')) { $Payloads['spatial_precise'] } else { $null }
    if ($null -ne $precPayload) {
        $isPrec = [bool](Get-OptionalProp $precPayload 'precise' $false)
        $pStatus = [string](Get-OptionalProp $precPayload 'precise_status' '')
        if (-not $isPrec) {
            $inconclusiveGlobal = $true
            $warnings.Add('spatial_precise.precise is false')
        }
        if ($pStatus -ne 'full') {
            $inconclusiveGlobal = $true
            $warnings.Add("spatial_precise.precise_status='$pStatus' (expected full)")
        }
    }

    $branPayload = if ($Payloads.ContainsKey('bran')) { $Payloads['bran'] } else { $null }
    if ($null -eq $branPayload) {
        $inconclusiveGlobal = $true
        $warnings.Add('missing payload: bran')
    } else {
        $bf = [int](Get-OptionalProp $branPayload 'brans_failed' 0)
        if ($bf -gt 0) {
            $inconclusiveGlobal = $true
            $warnings.Add("bran brans_failed=$bf (expected 0)")
        }
    }

    $engineMaps = @{
        spatial_aabb    = @{}
        spatial_precise = @{}
        bran            = @{}
        attrs           = @{}
    }
    foreach ($key in @('spatial_aabb', 'spatial_precise', 'bran', 'attrs')) {
        $resp = if ($Payloads.ContainsKey($key)) { $Payloads[$key] } else { $null }
        if ($null -ne $resp) {
            foreach ($rr in @(Get-OptionalProp $resp 'results' @())) {
                $engineMaps[$key][[string]$rr.id] = $rr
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

    foreach ($r in @(Get-OptionalProp $Spec 'rules' @())) {
        $counts.rules_total++
        $rid = [string]$r.rule_id
        $engine = [string]$r.engine
        $sym = [bool](Get-OptionalProp $r 'symmetric_pair' $false)
        $primaryMap = if ($engine -eq 'spatial') {
            if ($engineMaps.spatial_precise.ContainsKey($rid)) { $engineMaps.spatial_precise[$rid] } else { $null }
        } else {
            if ($engineMaps[$engine].ContainsKey($rid)) { $engineMaps[$engine][$rid] } else { $null }
        }
        $aabbMap = if ($engine -eq 'spatial' -and $engineMaps.spatial_aabb.ContainsKey($rid)) { $engineMaps.spatial_aabb[$rid] } else { $null }

        if ($null -ne $primaryMap -and [bool](Get-OptionalProp $primaryMap 'truncated' $false)) {
            $inconclusiveGlobal = $true
            $warnings.Add("rule $rid ($engine) truncated=true (500-item cap may hide false positives)")
        }
        if ($null -ne $aabbMap -and [bool](Get-OptionalProp $aabbMap 'truncated' $false)) {
            $inconclusiveGlobal = $true
            $warnings.Add("rule $rid (spatial_aabb) truncated=true")
        }

        $caseReports = New-Object System.Collections.Generic.List[object]
        foreach ($c in @(Get-OptionalProp $r 'cases' @())) {
            $counts.cases_total++
            $cid = [string]$c.case_id
            $exp = [string]$c.expect
            $srcName = [string](Get-OptionalProp $c 'source' '')
            $tgtName = [string](Get-OptionalProp $c 'target' '')
            $branName = [string](Get-OptionalProp $c 'branch' '')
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
                    case_id       = $cid
                    expect        = $exp
                    verdict       = 'inconclusive_missing_refno'
                    reason        = "missing readback refno: $($missingForCase -join ', ')"
                    matched_count = 0
                    aabb_matched  = $null
                    measured_mm   = $null
                    accuracy      = $null
                })
                continue
            }

            if ($null -eq $primaryMap -or ($engine -eq 'spatial' -and $null -eq $aabbMap)) {
                $counts.inconclusive++
                $caseReports.Add([ordered]@{
                    case_id       = $cid
                    expect        = $exp
                    verdict       = 'inconclusive_missing_rule'
                    reason        = "rule $rid absent from $engine response"
                    matched_count = 0
                    aabb_matched  = $null
                    measured_mm   = $null
                    accuracy      = $null
                })
                continue
            }

            $hits = Find-MatchingViolations $engine $primaryMap $srcRef $tgtRef $branRef $sym
            $aabbHits = if ($null -ne $aabbMap) { Find-MatchingViolations $engine $aabbMap $srcRef $tgtRef $branRef $sym } else { @() }
            $firstHit = if ($hits.Count -gt 0) { $hits[0] } else { $null }
            $rawMeasured = Get-OptionalProp $firstHit 'measured_mm' $null
            $measured = if ($null -ne $rawMeasured) { [double]$rawMeasured } else { $null }
            $accuracy = Get-OptionalProp $firstHit 'accuracy' $null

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
                    $reason = "expected violation for $srcName -> $tgtName, got 0"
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
                        if ($actualSev -ne $expSev) {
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
                    $reason = 'expected AABB union-box hit cleared by precise=1, but aabb_hits=0'
                    $counts.aabb_trap_not_seen++
                } else {
                    $counts.pass++
                }
            } elseif ($exp -eq 'known_edge_trap') {
                $ideal = [string](Get-OptionalProp $c 'ideal_expect' '')
                $idealSatisfied = ($ideal -eq 'must_pass' -and $hits.Count -eq 0) -or ($ideal -eq 'must_trigger' -and $hits.Count -gt 0)
                if ($idealSatisfied) {
                    $verdict = 'trap_resolved'
                    $reason = "ideal_expect=$ideal satisfied (aabb_hits=$($aabbHits.Count), primary_hits=$($hits.Count))"
                    $counts.trap_resolved++
                } else {
                    $verdict = 'trap_reproduced'
                    $reason = "known gap active: ideal_expect=$ideal, actual_hits=$($hits.Count)"
                    $counts.trap_reproduced++
                }
            }

            $caseReports.Add([ordered]@{
                case_id       = $cid
                expect        = $exp
                ideal_expect  = Get-OptionalProp $c 'ideal_expect' $null
                verdict       = $verdict
                reason        = $reason
                matched_count = $hits.Count
                aabb_matched  = if ($engine -eq 'spatial') { $aabbHits.Count } else { $null }
                measured_mm   = $measured
                accuracy      = $accuracy
            })
        }

        $ruleReports.Add([ordered]@{
            rule_id         = $rid
            issue           = [int]$r.issue
            engine          = $engine
            violation_total = if ($null -ne $primaryMap) { [int](Get-OptionalProp $primaryMap 'violation_total' 0) } else { $null }
            cases           = @($caseReports.ToArray())
        })
    }

    $overall = 'pass'
    if ($inconclusiveGlobal -or $counts.inconclusive -gt 0 -or $missingNames.Count -gt 0) {
        $overall = 'inconclusive'
    } elseif ($counts.missed_trigger -gt 0 -or $counts.false_positive -gt 0 -or $counts.measurement_out_of_range -gt 0 -or $counts.severity_mismatch -gt 0 -or $counts.aabb_trap_not_seen -gt 0) {
        $overall = 'fail'
    } elseif ($StrictTrapsFlag -and $counts.trap_reproduced -gt 0) {
        $overall = 'fail'
    }

    return [ordered]@{
        suite         = [string]$Spec.suite
        verdict       = $overall
        strict_traps  = $StrictTrapsFlag
        summary       = $counts
        warnings      = @($warnings.ToArray())
        missing_names = @($missingNames | Sort-Object -Unique)
        rules         = @($ruleReports.ToArray())
    }
}

function New-CannedCleanFixture($Spec) {
    $elements = New-Object System.Collections.Generic.List[object]
    $nameToRef = @{}
    $counter = @{ seq = 1000 }
    $ensureRef = {
        param([string]$Name)
        if (-not $Name) { return '' }
        if ($nameToRef.ContainsKey($Name)) { return $nameToRef[$Name] }
        $counter.seq++
        $r = "250132/$($counter.seq)"
        $nameToRef[$Name] = $r
        $elements.Add([ordered]@{ category = 'DESI-ITEM'; refno = $r; name = $Name; type = 'MOCK' })
        return $r
    }

    foreach ($site in @(Get-OptionalProp $Spec 'scope_sites' @()) + @([string](Get-OptionalProp $Spec 'path_site' ''), [string](Get-OptionalProp $Spec 'stru_site' ''))) {
        [void](& $ensureRef ([string]$site))
    }

    $spatialAabbResults = New-Object System.Collections.Generic.List[object]
    $spatialPreciseResults = New-Object System.Collections.Generic.List[object]
    $branResults = New-Object System.Collections.Generic.List[object]
    $attrResults = New-Object System.Collections.Generic.List[object]

    foreach ($r in @(Get-OptionalProp $Spec 'rules' @())) {
        $rid = [string]$r.rule_id
        $eng = [string]$r.engine
        $aabbViols = New-Object System.Collections.Generic.List[object]
        $precViols = New-Object System.Collections.Generic.List[object]
        $branViols = New-Object System.Collections.Generic.List[object]
        $attrViols = New-Object System.Collections.Generic.List[object]

        foreach ($c in @(Get-OptionalProp $r 'cases' @())) {
            $sRef = Normalize-Refno (& $ensureRef ([string](Get-OptionalProp $c 'source' '')))
            $tRef = Normalize-Refno (& $ensureRef ([string](Get-OptionalProp $c 'target' '')))
            $bRef = Normalize-Refno (& $ensureRef ([string](Get-OptionalProp $c 'branch' '')))
            $minMm = Get-OptionalProp $c 'measured_min_mm' $null
            $maxMm = Get-OptionalProp $c 'measured_max_mm' $null
            $hasBounds = ($null -ne $minMm -and $null -ne $maxMm)
            $mid = if ($hasBounds) { [math]::Round((([double]$minMm + [double]$maxMm) / 2.0), 2) } else { 10.0 }
            $exp = [string]$c.expect
            $clearedByPrecise = [bool](Get-OptionalProp $c 'cleared_by_precise' $false)

            if ($exp -eq 'must_trigger') {
                if ($eng -eq 'spatial') {
                    $aabbViols.Add([ordered]@{
                        source           = [ordered]@{ refno = $sRef; noun = 'TUBI' }
                        target           = [ordered]@{ refno = $tRef; noun = 'WALL' }
                        measured_mm      = $mid
                        threshold_mm     = [double]$r.threshold_mm
                        margin_mm        = [math]::Round($mid - [double]$r.threshold_mm, 2)
                        highlight_refnos = @($sRef, $tRef)
                        accuracy         = 'aabb'
                    })
                    $precViols.Add([ordered]@{
                        source           = [ordered]@{ refno = $sRef; noun = 'TUBI' }
                        target           = [ordered]@{ refno = $tRef; noun = 'WALL' }
                        measured_mm      = $mid
                        threshold_mm     = [double]$r.threshold_mm
                        margin_mm        = [math]::Round($mid - [double]$r.threshold_mm, 2)
                        highlight_refnos = @($sRef, $tRef)
                        accuracy         = 'exact-surface'
                        exact_surface_mm = $mid
                    })
                } elseif ($eng -eq 'bran') {
                    $bv = [ordered]@{
                        branch_refno     = $bRef
                        source           = [ordered]@{ refno = $sRef; noun = 'INST'; order = 1 }
                        target           = [ordered]@{ refno = $(if ($tRef) { $tRef } else { $sRef }); noun = 'ELBO'; order = 2 }
                        measured_mm      = $mid
                        threshold_mm     = [double]$r.threshold_mm
                        margin_mm        = [math]::Round($mid - [double]$r.threshold_mm, 2)
                        highlight_refnos = @($sRef)
                        detail           = 'canned control hit'
                    }
                    $expSev = [string](Get-OptionalProp $c 'expected_severity' '')
                    if ($expSev) { $bv['severity'] = $expSev }
                    $branViols.Add($bv)
                } elseif ($eng -eq 'attrs') {
                    # Omit optional keys when absent to match Rust #[serde(skip_serializing_if = "Option::is_none")].
                    $av = [ordered]@{
                        source_refno     = $sRef
                        source_noun      = 'BOX'
                        highlight_refnos = @($sRef)
                        detail           = 'canned control hit'
                    }
                    if ($tRef) { $av['target_refno'] = $tRef }
                    if ($hasBounds) {
                        $av['measured_mm'] = $mid
                        $av['threshold_mm'] = [double]$r.threshold_mm
                    }
                    $attrViols.Add($av)
                }
            } elseif ($clearedByPrecise -and $eng -eq 'spatial') {
                $aabbViols.Add([ordered]@{
                    source           = [ordered]@{ refno = $sRef; noun = 'TUBI' }
                    target           = [ordered]@{ refno = $tRef; noun = 'SCTN' }
                    measured_mm      = 0.0
                    threshold_mm     = [double]$r.threshold_mm
                    margin_mm        = -([double]$r.threshold_mm)
                    highlight_refnos = @($sRef, $tRef)
                    accuracy         = 'aabb'
                })
            }
        }

        if ($eng -eq 'spatial') {
            $spatialAabbResults.Add([ordered]@{ id = $rid; violation_total = $aabbViols.Count; violations = @($aabbViols.ToArray()); truncated = $false })
            $spatialPreciseResults.Add([ordered]@{ id = $rid; violation_total = $precViols.Count; violations = @($precViols.ToArray()); truncated = $false })
        } elseif ($eng -eq 'bran') {
            $branResults.Add([ordered]@{ id = $rid; violation_total = $branViols.Count; violations = @($branViols.ToArray()); truncated = $false })
        } elseif ($eng -eq 'attrs') {
            $attrResults.Add([ordered]@{ id = $rid; violation_total = $attrViols.Count; violations = @($attrViols.ToArray()); truncated = $false })
        }
    }

    return [ordered]@{
        readback = [ordered]@{ suite = [string]$Spec.suite; elements = @($elements.ToArray()); steps = @() }
        payloads = [ordered]@{
            spatial_aabb    = [ordered]@{ tree_state = 'Ready'; precise = $false; results = @($spatialAabbResults.ToArray()) }
            spatial_precise = [ordered]@{ tree_state = 'Ready'; precise = $true; precise_status = 'full'; results = @($spatialPreciseResults.ToArray()) }
            bran            = [ordered]@{ brans_total = 15; brans_checked = 15; brans_failed = 0; results = @($branResults.ToArray()) }
            attrs           = [ordered]@{ tree_state = 'Ready'; results = @($attrResults.ToArray()) }
        }
    }
}

function Convert-ToHtmlReport($Report) {
    $enc = { param($v) [System.Net.WebUtility]::HtmlEncode([string]$v) }
    $rows = foreach ($r in $Report.rules) {
        foreach ($c in $r.cases) {
            $cls = switch ($c.verdict) {
                'pass' { 'ok' }
                'trap_resolved' { 'ok' }
                'trap_reproduced' { 'warn' }
                default { 'fail' }
            }
            "<tr class=`"$cls`"><td>$(& $enc $r.rule_id)</td><td>#$(& $enc $r.issue)</td><td>$(& $enc $r.engine)</td><td>$(& $enc $c.case_id)</td><td>$(& $enc $c.expect)</td><td>$(& $enc $c.verdict)</td><td>$(& $enc $c.measured_mm)</td><td>$(& $enc $c.aabb_matched)</td><td>$(& $enc $c.reason)</td></tr>"
        }
    }
    $s = $Report.summary
    $warnHtml = ''
    $allWarns = @($Report.warnings) + @($Report.missing_names | ForEach-Object { "missing readback element: $_" })
    if ($allWarns.Count -gt 0) {
        $items = ($allWarns | ForEach-Object { "<li>$(& $enc $_)</li>" }) -join "`n"
        $warnHtml = "<div class=`"warnings`"><strong>Warnings / Missing Inputs ($($allWarns.Count))</strong><ul>$items</ul></div>"
    }
    return @"
<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<title>Layout Rule Check Oracle Report</title>
<style>
body { font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; margin: 24px; color: #1f2937; }
h1 { margin-bottom: 8px; }
.cards { display: flex; gap: 10px; flex-wrap: wrap; margin: 16px 0; }
.card { border: 1px solid #d1d5db; border-radius: 8px; padding: 10px 14px; min-width: 110px; background: #f9fafb; }
.warnings { border: 1px solid #f59e0b; background: #fffbeb; border-radius: 8px; padding: 10px 14px; margin: 12px 0; font-size: 13px; }
table { border-collapse: collapse; width: 100%; font-size: 13px; }
th, td { border: 1px solid #e5e7eb; padding: 6px 8px; text-align: left; }
th { background: #f3f4f6; }
tr.ok td:nth-child(6) { color: #047857; font-weight: 600; }
tr.warn td:nth-child(6) { color: #b45309; font-weight: 600; }
tr.fail td:nth-child(6) { color: #b91c1c; font-weight: 700; background: #fef2f2; }
</style>
</head>
<body>
<h1>Layout Rule Check Oracle Report ($(& $enc $Report.verdict.ToUpper()))</h1>
<div class="cards">
  <div class="card"><strong>Rules</strong><br/>$($s.rules_total)</div>
  <div class="card"><strong>Cases</strong><br/>$($s.cases_total)</div>
  <div class="card"><strong>Pass</strong><br/>$($s.pass)</div>
  <div class="card"><strong>Missed</strong><br/>$($s.missed_trigger)</div>
  <div class="card"><strong>False Pos</strong><br/>$($s.false_positive)</div>
  <div class="card"><strong>Drift</strong><br/>$($s.measurement_out_of_range)</div>
  <div class="card"><strong>Sev Mismatch</strong><br/>$($s.severity_mismatch)</div>
  <div class="card"><strong>Inconclusive</strong><br/>$($s.inconclusive)</div>
  <div class="card"><strong>AABB->Precise</strong><br/>$($s.aabb_to_precise_cleared)</div>
</div>
$warnHtml
<table>
<thead><tr><th>Rule</th><th>Issue</th><th>Engine</th><th>Case</th><th>Expect</th><th>Verdict</th><th>Measured (mm)</th><th>AABB Hits</th><th>Detail</th></tr></thead>
<tbody>
$($rows -join "`n")
</tbody>
</table>
</body>
</html>
"@
}

$spec = Get-Content -LiteralPath $ExpectedCasesPath -Raw -Encoding UTF8 | ConvertFrom-Json
$pmlDir = Join-Path $suiteDir 'pml'
$staticErrors = Test-ExpectedCasesStatic $spec $pmlDir
if ($staticErrors.Count -gt 0) {
    $staticErrors | ForEach-Object { Write-Host "[ORACLE-STATIC FAIL] $_" }
    exit 2
}
Write-Host "[ORACLE-STATIC OK] 24 layout rules and all PML references verified ($ExpectedCasesPath)"
if ($CheckOnly) { exit 0 }

if ($VerifyOracleControls) {
    $baseObj = New-CannedCleanFixture $spec
    $baseJson = $baseObj | ConvertTo-Json -Depth 12
    function Clone-Fixture { return ($baseJson | ConvertFrom-Json) }
    function Eval-Fixture($Fix) {
        return Evaluate-Oracle $spec (Build-RefnoMap $Fix.readback) @{
            spatial_aabb    = $Fix.payloads.spatial_aabb
            spatial_precise = $Fix.payloads.spatial_precise
            bran            = $Fix.payloads.bran
            attrs           = $Fix.payloads.attrs
        } $true
    }

    $controls = New-Object System.Collections.Generic.List[object]

    $f1 = Clone-Fixture
    $r1 = Eval-Fixture $f1
    $ok1 = ($r1.verdict -eq 'pass' -and $r1.summary.aabb_to_precise_cleared -eq 2 -and $r1.summary.missed_trigger -eq 0 -and $r1.summary.false_positive -eq 0 -and $r1.summary.inconclusive -eq 0)
    $controls.Add([ordered]@{ name = 'clean_baseline'; ok = $ok1; verdict = $r1.verdict; detail = "pass=$($r1.summary.pass) aabb_cleared=$($r1.summary.aabb_to_precise_cleared)" })

    $f2 = Clone-Fixture
    $r001 = $f2.payloads.spatial_precise.results | Where-Object { $_.id -eq 'layout-001' }
    $r001.violations = @()
    $r001.violation_total = 0
    $r2 = Eval-Fixture $f2
    $ok2 = ($r2.verdict -eq 'fail' -and $r2.summary.missed_trigger -eq 1)
    $controls.Add([ordered]@{ name = 'seeded_missed_trigger'; ok = $ok2; verdict = $r2.verdict; detail = "missed_trigger=$($r2.summary.missed_trigger)" })

    $f3 = Clone-Fixture
    $m3 = Build-RefnoMap $f3.readback
    $r001_3 = $f3.payloads.spatial_precise.results | Where-Object { $_.id -eq 'layout-001' }
    $r001_3.violations = @($r001_3.violations) + @([pscustomobject]@{
        source = [pscustomobject]@{ refno = $m3['/RC-A-BRAN-001-004-PASS']; noun = 'TUBI' }
        target = [pscustomobject]@{ refno = $m3['/RC-WALL-NORTH']; noun = 'STWALL' }
        measured_mm = 20.0; threshold_mm = 100.0; margin_mm = -80.0
        highlight_refnos = @($m3['/RC-A-BRAN-001-004-PASS'], $m3['/RC-WALL-NORTH']); accuracy = 'exact-surface'
    })
    $r001_3.violation_total = $r001_3.violations.Count
    $r3 = Eval-Fixture $f3
    $ok3 = ($r3.verdict -eq 'fail' -and $r3.summary.false_positive -eq 1)
    $controls.Add([ordered]@{ name = 'seeded_false_positive'; ok = $ok3; verdict = $r3.verdict; detail = "false_positive=$($r3.summary.false_positive)" })

    $f4 = Clone-Fixture
    $m4 = Build-RefnoMap $f4.readback
    $r001_4 = $f4.payloads.spatial_precise.results | Where-Object { $_.id -eq 'layout-001' }
    $r001_4.violations = @([pscustomobject]@{
        source = [pscustomobject]@{ refno = $m4['/RC-A-BRAN-001-004-PASS']; noun = 'TUBI' }
        target = [pscustomobject]@{ refno = $m4['/RC-WALL-NORTH']; noun = 'STWALL' }
        measured_mm = 60.0; threshold_mm = 100.0; margin_mm = -40.0
        highlight_refnos = @($m4['/RC-A-BRAN-001-004-PASS'], $m4['/RC-WALL-NORTH']); accuracy = 'exact-surface'
    })
    $r001_4.violation_total = 1
    $r4 = Eval-Fixture $f4
    $ok4 = ($r4.verdict -eq 'fail' -and $r4.summary.missed_trigger -eq 1 -and $r4.summary.false_positive -eq 1)
    $controls.Add([ordered]@{ name = 'seeded_swapped_assignment'; ok = $ok4; verdict = $r4.verdict; detail = "missed=$($r4.summary.missed_trigger), fp=$($r4.summary.false_positive)" })

    $f5 = Clone-Fixture
    $r001_5 = $f5.payloads.spatial_precise.results | Where-Object { $_.id -eq 'layout-001' }
    $r001_5.violations[0].measured_mm = 85.0
    $r5 = Eval-Fixture $f5
    $ok5 = ($r5.verdict -eq 'fail' -and $r5.summary.measurement_out_of_range -eq 1)
    $controls.Add([ordered]@{ name = 'seeded_measurement_drift'; ok = $ok5; verdict = $r5.verdict; detail = "out_of_range=$($r5.summary.measurement_out_of_range)" })

    $f6 = Clone-Fixture
    $r036 = $f6.payloads.bran.results | Where-Object { $_.id -eq 'layout-036' }
    $r036.violations[0].severity = 'error'
    $r6 = Eval-Fixture $f6
    $ok6 = ($r6.verdict -eq 'fail' -and $r6.summary.severity_mismatch -eq 1)
    $controls.Add([ordered]@{ name = 'seeded_severity_mismatch'; ok = $ok6; verdict = $r6.verdict; detail = "sev_mismatch=$($r6.summary.severity_mismatch)" })

    $f7 = Clone-Fixture
    $f7.readback.elements = @($f7.readback.elements | Where-Object { $_.name -ne '/RC-A-BRAN-001-WALL-FAIL' })
    $r7 = Eval-Fixture $f7
    $ok7 = ($r7.verdict -eq 'inconclusive' -and ($r7.missing_names -contains '/RC-A-BRAN-001-WALL-FAIL'))
    $controls.Add([ordered]@{ name = 'seeded_missing_input'; ok = $ok7; verdict = $r7.verdict; detail = "missing=$($r7.missing_names -join ',')" })

    $f8 = Clone-Fixture
    $f8.payloads.spatial_precise.tree_state = 'Building'
    $r8 = Eval-Fixture $f8
    $ok8 = ($r8.verdict -eq 'inconclusive' -and $r8.warnings.Count -ge 1)
    $controls.Add([ordered]@{ name = 'seeded_tree_not_ready'; ok = $ok8; verdict = $r8.verdict; detail = "warnings=$($r8.warnings -join '; ')" })

    $f9 = Clone-Fixture
    $r001_9 = $f9.payloads.spatial_precise.results | Where-Object { $_.id -eq 'layout-001' }
    $r001_9.truncated = $true
    $r9 = Eval-Fixture $f9
    $ok9 = ($r9.verdict -eq 'inconclusive' -and ($r9.warnings -join ' ') -match 'truncated=true')
    $controls.Add([ordered]@{ name = 'seeded_truncated_rule'; ok = $ok9; verdict = $r9.verdict; detail = "warnings=$($r9.warnings -join '; ')" })

    $f10 = Clone-Fixture
    $f10.payloads.spatial_precise.precise_status = 'partial'
    $r10 = Eval-Fixture $f10
    $ok10 = ($r10.verdict -eq 'inconclusive' -and ($r10.warnings -join ' ') -match 'precise_status')
    $controls.Add([ordered]@{ name = 'seeded_precise_partial'; ok = $ok10; verdict = $r10.verdict; detail = "warnings=$($r10.warnings -join '; ')" })

    $failed = @($controls | Where-Object { -not $_.ok })
    foreach ($ctrl in $controls) {
        $tag = if ($ctrl.ok) { 'PASS' } else { 'FAIL' }
        Write-Host ("  [CONTROL {0}] {1,-26} verdict={2,-12} {3}" -f $tag, $ctrl.name, $ctrl.verdict, $ctrl.detail)
    }
    if ($failed.Count -gt 0) { exit 1 }
    Write-Host "[ORACLE-CONTROLS OK] All $($controls.Count) seeded mutation controls verified"
    exit 0
}

if (-not $ReadbackSummary) {
    $ReadbackSummary = Join-Path $repoRoot '.agent-tmp\e3d-rule-check-layout\latest_readback_summary.json'
}
if (-not (Test-Path -LiteralPath $ReadbackSummary -PathType Leaf)) {
    Write-Host "[ORACLE INCONCLUSIVE] Missing readback summary: $ReadbackSummary"
    exit 3
}
$readbackObj = Get-Content -LiteralPath $ReadbackSummary -Raw -Encoding UTF8 | ConvertFrom-Json
$refMap = Build-RefnoMap $readbackObj

$missingScopes = @($spec.scope_sites | Where-Object { -not $refMap.ContainsKey([string]$_) })
$pathSiteName = [string](Get-OptionalProp $spec 'path_site' '/RC-LAYOUT-D-PATH')
if ($pathSiteName -and -not $refMap.ContainsKey($pathSiteName)) {
    $missingScopes += $pathSiteName
}
if ($missingScopes.Count -gt 0) {
    Write-Host "[ORACLE INCONCLUSIVE] Missing required scope site refnos in readback summary: $($missingScopes -join ', ')"
    exit 3
}

$spatialIds = @($spec.rules | Where-Object { $_.engine -eq 'spatial' } | ForEach-Object { $_.rule_id }) -join ','
$branIds = @($spec.rules | Where-Object { $_.engine -eq 'bran' } | ForEach-Object { $_.rule_id }) -join ','
$attrIds = @($spec.rules | Where-Object { $_.engine -eq 'attrs' } | ForEach-Object { $_.rule_id }) -join ','
$scopeCsv = (@($spec.scope_sites | ForEach-Object { $refMap[[string]$_] })) -join ','
$pathSiteRef = $refMap[$pathSiteName]

$payloads = @{}
if ($SnapshotDir) {
    foreach ($pair in @(
        @('spatial_aabb', 'spatial_aabb.json'),
        @('spatial_precise', 'spatial_precise.json'),
        @('bran', 'bran.json'),
        @('attrs', 'attrs.json')
    )) {
        $fp = Join-Path $SnapshotDir $pair[1]
        if (Test-Path -LiteralPath $fp -PathType Leaf) {
            $payloads[$pair[0]] = Get-Content -LiteralPath $fp -Raw -Encoding UTF8 | ConvertFrom-Json
        }
    }
} elseif ($ServerUrl) {
    $base = $ServerUrl.TrimEnd('/')
    $endpoints = @(
        @('spatial_aabb', "$base/api/v1/rule-check/run?rules=$spatialIds&scope=$scopeCsv&precise=0"),
        @('spatial_precise', "$base/api/v1/rule-check/run?rules=$spatialIds&scope=$scopeCsv&precise=1"),
        @('bran', "$base/api/v1/rule-check/bran/run-all?rules=$branIds&scope=$scopeCsv"),
        @('attrs', "$base/api/v1/rule-check/attrs/run?rules=$attrIds&refno=$pathSiteRef")
    )
    foreach ($ep in $endpoints) {
        try {
            $payloads[$ep[0]] = Invoke-RestMethod -Uri $ep[1] -TimeoutSec $TimeoutSecs
        } catch {
            Write-Host "[ORACLE INCONCLUSIVE] HTTP request failed for $($ep[0]) ($($ep[1])): $($_.Exception.Message)"
            exit 3
        }
    }
} else {
    throw 'Specify either -ServerUrl <http://127.0.0.1:port> or -SnapshotDir <dir>'
}

$report = Evaluate-Oracle $spec $refMap $payloads ([bool]$StrictTraps)
if (-not $OutputDir) {
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $OutputDir = Join-Path $repoRoot ".agent-tmp\e3d-rule-check-layout\oracle\$stamp"
}
New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null

foreach ($k in @('spatial_aabb', 'spatial_precise', 'bran', 'attrs')) {
    if ($payloads.ContainsKey($k) -and $null -ne $payloads[$k]) {
        Write-Utf8NoBom (Join-Path $OutputDir "$k.json") (($payloads[$k] | ConvertTo-Json -Depth 12) + "`n")
    }
}
$reportJsonPath = Join-Path $OutputDir 'oracle_report.json'
$reportHtmlPath = Join-Path $OutputDir 'oracle_report.html'
Write-Utf8NoBom $reportJsonPath (($report | ConvertTo-Json -Depth 12) + "`n")
Write-Utf8NoBom $reportHtmlPath (Convert-ToHtmlReport $report)

$s = $report.summary
Write-Host ("[ORACLE {0}] rules={1} cases={2} pass={3} missed={4} fp={5} drift={6} sev={7} aabb_trap_miss={8} inconclusive={9} aabb_cleared={10}" -f `
    $report.verdict.ToUpper(), $s.rules_total, $s.cases_total, $s.pass, $s.missed_trigger, $s.false_positive, `
    $s.measurement_out_of_range, $s.severity_mismatch, $s.aabb_trap_not_seen, $s.inconclusive, $s.aabb_to_precise_cleared)
if ($report.warnings.Count -gt 0) {
    Write-Host "  WARNINGS: $($report.warnings -join '; ')"
}
Write-Host "  JSON: $reportJsonPath"
Write-Host "  HTML: $reportHtmlPath"

switch ($report.verdict) {
    'pass' { exit 0 }
    'inconclusive' { exit 3 }
    default { exit 1 }
}
