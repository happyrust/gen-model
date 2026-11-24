# 验收总控（acceptance.ps1）自己的检查，不起代理、不要编译产物，CI 的 deploy-dash-checks 里也跑：
#   1) 汇总与门禁的规则：用几份小的假矩阵和假结果，逐条核对每项的结论、计数和退出码；
#   2) 仓库里的 acceptance-matrix.json 本身：编号、子套件、接缝、分期都对得上；
#   3) 矩阵和规格文档（specs/049-deploy-dash-acceptance/spec.md）里的验收编号一一对应，谁多谁少都算失败。
#
# 用法：pwsh tests\acceptance-selftest.ps1        全部通过退出码 0，有一条不过退出码 1。
param(
    [string]$Matrix = (Join-Path $PSScriptRoot 'acceptance-matrix.json'),
    [string]$Spec = (Join-Path $PSScriptRoot '..\..\..\specs\049-deploy-dash-acceptance\spec.md')
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'acceptance-lib.ps1')

$script:ok = $true
$script:count = 0
function Check([string]$name, [bool]$cond, [string]$detail = '') {
    $script:count++
    if (-not $cond) { $script:ok = $false }
    Write-Output ("{0} {1}{2}" -f $(if ($cond) { 'ok  ' } else { 'FAIL' }), $name, $(if ($detail) { "  ($detail)" } else { '' }))
}

# 一份小矩阵：两道接缝、四个子套件（fast 一个、full 两个、real-sandbox 一个），基线四项、扩展一项
function New-TinyMatrix {
    [pscustomobject]@{
        schema = 1
        modes  = @('fast', 'full', 'real-sandbox')
        suites = @(
            [pscustomobject]@{ id = 'unit'; seam = 'A'; modes = @('fast', 'full', 'real-sandbox'); title = '单测' }
            [pscustomobject]@{ id = 'walk'; seam = 'B'; modes = @('full', 'real-sandbox'); title = '走查' }
            [pscustomobject]@{ id = 'e2e'; seam = 'A'; modes = @('full', 'real-sandbox'); title = '端到端' }
            [pscustomobject]@{ id = 'real'; seam = 'C'; modes = @('real-sandbox'); title = '真实栈'; optional = $true }
        )
        items  = @(
            [pscustomobject]@{ id = 'AC-01.1'; stage = 'baseline'; seams = @('A'); suites = @('unit'); coverage = 'full' }
            [pscustomobject]@{ id = 'AC-01.2'; stage = 'baseline'; seams = @('A', 'B'); suites = @('unit', 'walk'); coverage = 'full' }
            [pscustomobject]@{ id = 'AC-01.3'; stage = 'baseline'; seams = @('A'); suites = @('e2e'); coverage = 'partial'; gap = '少一半' }
            [pscustomobject]@{ id = 'AC-01.4'; stage = 'baseline'; seams = @('C'); suites = @(); coverage = 'none'; gap = '还没有自动用例' }
            [pscustomobject]@{ id = 'AC-EXT-01.1'; stage = 'staged'; seams = @('A'); suites = @('e2e'); coverage = 'none'; gap = '待分期合入' }
        )
    }
}

function Res([string]$status, [int]$code = 0) { [pscustomobject]@{ status = $status; exit_code = $code; elapsed_secs = 0.1; log = ''; detail = '' } }
function ItemOf($summary, [string]$id) { @($summary.items | Where-Object { $_.id -eq $id })[0] }

# ---------- 1. 计划：每种模式跑哪些子套件 ----------
$m = New-TinyMatrix
Check '计划 fast 只有 fast 的子套件' ((@(Get-AcceptancePlan $m 'fast') -join ',') -eq 'unit')
Check '计划 full 不含 real-sandbox 专用的' ((@(Get-AcceptancePlan $m 'full') -join ',') -eq 'unit,walk,e2e')
Check '计划 real-sandbox 全有' ((@(Get-AcceptancePlan $m 'real-sandbox') -join ',') -eq 'unit,walk,e2e,real')
Check '计划 -Only 只留点名的、顺序照矩阵' ((@(Get-AcceptancePlan $m 'full' @('e2e', 'unit')) -join ',') -eq 'unit,e2e')
$threw = $false
try { [void](Get-AcceptancePlan $m 'full' @('nope')) } catch { $threw = $true }
Check '计划 -Only 点了矩阵里没有的子套件就报错' $threw

# ---------- 2. 全部通过 ----------
$res = @{ unit = (Res passed); walk = (Res passed); e2e = (Res passed) }
$s = Get-AcceptanceSummary -Matrix $m -Mode full -Results $res
Check '全过：overall passed' ($s.overall -eq 'passed') $s.overall
Check '全过：退出码 0' ((Get-AcceptanceExitCode $s) -eq 0)
Check '全过：基线三项通过' ($s.counts.passed -eq 3) "passed=$($s.counts.passed)"
Check '全过：没自动用例的那项记 uncovered，不算通过也不算失败' ((ItemOf $s 'AC-01.4').status -eq 'uncovered' -and $s.counts.uncovered -eq 1)
Check '全过：部分覆盖的照样按子套件判，带着缺口说明' ((ItemOf $s 'AC-01.3').status -eq 'passed' -and (ItemOf $s 'AC-01.3').gap -eq '少一半')
Check '全过：扩展项记 staged，不看子套件结果' ((ItemOf $s 'AC-EXT-01.1').status -eq 'staged' -and $s.counts.staged_extension -eq 1)
Check '全过：接缝 A 汇总' (($s.seams | Where-Object id -eq 'A').ok -and ($s.seams | Where-Object id -eq 'A').items_passed -eq 3)

# ---------- 3. 一个子套件失败 ----------
$res = @{ unit = (Res passed); walk = (Res failed 1); e2e = (Res passed) }
$s = Get-AcceptanceSummary -Matrix $m -Mode full -Results $res
Check '走查失败：overall failed' ($s.overall -eq 'failed')
Check '走查失败：退出码 1' ((Get-AcceptanceExitCode $s) -eq 1)
Check '走查失败：挂在它上面的基线项失败' ((ItemOf $s 'AC-01.2').status -eq 'failed')
Check '走查失败：不挂它的项照样通过' ((ItemOf $s 'AC-01.1').status -eq 'passed')
Check '走查失败：failures 里点名子套件' (@($s.failures | Where-Object { $_.suite -eq 'walk' }).Count -eq 1)
Check '走查失败：接缝 B 不 ok' (-not ($s.seams | Where-Object id -eq 'B').ok)

# ---------- 4. 前置条件缺失（blocked）和没跑完（没有结果）都算失败，不能静默跳过 ----------
$res = @{ unit = (Res passed); walk = (Res blocked 0); e2e = (Res passed) }
$s = Get-AcceptanceSummary -Matrix $m -Mode full -Results $res
Check '缺浏览器（blocked）：退出码非 0' ((Get-AcceptanceExitCode $s) -ne 0)
Check '缺浏览器（blocked）：项记 failed' ((ItemOf $s 'AC-01.2').status -eq 'failed')
$res = @{ unit = (Res passed); walk = (Res passed) }
$s = Get-AcceptanceSummary -Matrix $m -Mode full -Results $res
Check '计划里的子套件没有结果：算没跑完，退出码非 0' ((Get-AcceptanceExitCode $s) -ne 0 -and (ItemOf $s 'AC-01.3').status -eq 'failed')
Check '没跑完：failures 里写 not_run' (@($s.failures | Where-Object { $_.suite -eq 'e2e' -and $_.status -eq 'not_run' }).Count -eq 1)

# ---------- 5. 扩展项的子套件失败不挡门禁 ----------
# e2e 只挂着 AC-01.3（基线）和扩展项；单独看扩展：把 AC-01.3 换掉再判
$m2 = New-TinyMatrix
$m2.items = @($m2.items | Where-Object { $_.id -ne 'AC-01.3' })
$res = @{ unit = (Res passed); walk = (Res passed); e2e = (Res failed 1) }
$s = Get-AcceptanceSummary -Matrix $m2 -Mode full -Results $res
Check '只挂扩展项的子套件失败：扩展项仍是 staged' ((ItemOf $s 'AC-EXT-01.1').status -eq 'staged')
Check '只挂扩展项的子套件失败：子套件失败本身照样挡（跑了就得过）' ((Get-AcceptanceExitCode $s) -eq 1)

# ---------- 6. fast 模式：没进计划的子套件不算失败 ----------
$res = @{ unit = (Res passed) }
$s = Get-AcceptanceSummary -Matrix $m -Mode fast -Results $res
Check 'fast：退出码 0' ((Get-AcceptanceExitCode $s) -eq 0)
Check 'fast：只挂 e2e 的项记 not_in_mode' ((ItemOf $s 'AC-01.3').status -eq 'not_in_mode' -and $s.counts.not_in_mode -eq 1)
Check 'fast：挂 unit+walk 的项按 unit 判通过，并列出没跑的 walk' ((ItemOf $s 'AC-01.2').status -eq 'passed' -and (@((ItemOf $s 'AC-01.2').not_run_suites) -join ',') -eq 'walk')

# ---------- 7. -StrictCoverage：没自动用例的基线项也挡 ----------
$res = @{ unit = (Res passed); walk = (Res passed); e2e = (Res passed) }
$s = Get-AcceptanceSummary -Matrix $m -Mode full -Results $res -StrictCoverage
Check 'StrictCoverage：有 uncovered 时退出码 1' ((Get-AcceptanceExitCode $s) -eq 1 -and $s.overall -eq 'failed')

# ---------- 8. Markdown 报告 ----------
$s = Get-AcceptanceSummary -Matrix $m -Mode full -Results @{ unit = (Res passed); walk = (Res failed 1); e2e = (Res passed) }
$md = ConvertTo-AcceptanceMarkdown $s
Check 'Markdown：写总结论' ($md -match '结论：\*\*failed\*\*')
Check 'Markdown：每个编号一行' (([regex]::Matches($md, '\| AC-(EXT-)?\d\d\.\d+ \|')).Count -eq 5)
Check 'Markdown：扩展项单列一节' ($md -match '## 分期扩展')

# ---------- 9. 矩阵校验规则（用坏矩阵） ----------
function ProblemsOf($mx) { @(Test-AcceptanceMatrix $mx) }
$bad = New-TinyMatrix; $bad.items += [pscustomobject]@{ id = 'AC-01.1'; stage = 'baseline'; seams = @('A'); suites = @('unit'); coverage = 'full' }
Check '校验：编号重复' ((ProblemsOf $bad) -match '重复' | Select-Object -First 1)
$bad = New-TinyMatrix; $bad.items[0].suites = @('ghost')
Check '校验：引用不存在的子套件' ((ProblemsOf $bad) -match 'ghost' | Select-Object -First 1)
$bad = New-TinyMatrix; $bad.items[0].stage = 'staged'
Check '校验：基线编号（AC-0x）不能是 staged' ((ProblemsOf $bad) -match 'AC-01.1' | Select-Object -First 1)
$bad = New-TinyMatrix; $bad.items[4].stage = 'baseline'
Check '校验：扩展项转基线要写 enabled_by' ((ProblemsOf $bad) -match 'enabled_by' | Select-Object -First 1)
$bad = New-TinyMatrix; $bad.items[4] | Add-Member enabled_by '某分期合入' ; $bad.items[4].stage = 'baseline'
Check '校验：写了 enabled_by 的扩展项可以转基线' ((ProblemsOf $bad).Count -eq 0) ((ProblemsOf $bad) -join '; ')
$bad = New-TinyMatrix; $bad.suites[0].modes = @('fast')
Check '校验：fast 里的子套件 full 也要跑' ((ProblemsOf $bad) -match 'unit' | Select-Object -First 1)
$bad = New-TinyMatrix; $bad.items[0].seams = @('Z')
Check '校验：接缝只能是 A/B/C' ((ProblemsOf $bad) -match 'Z' | Select-Object -First 1)
$bad = New-TinyMatrix; $bad.items[3].coverage = 'full'
Check '校验：没挂子套件却写 full 覆盖' ((ProblemsOf $bad) -match 'AC-01.4' | Select-Object -First 1)
$bad = New-TinyMatrix; $bad.items[2].PSObject.Properties.Remove('gap')
Check '校验：partial 覆盖要写缺口' ((ProblemsOf $bad) -match 'AC-01.3' | Select-Object -First 1)
Check '校验：好矩阵没有问题' ((ProblemsOf (New-TinyMatrix)).Count -eq 0) ((ProblemsOf (New-TinyMatrix)) -join '; ')

# ---------- 10. 仓库里的矩阵和规格文档 ----------
$real = Read-AcceptanceMatrix $Matrix
$probs = @(Test-AcceptanceMatrix $real)
Check '仓库矩阵：校验通过' ($probs.Count -eq 0) ($probs -join '; ')
$base = @($real.items | Where-Object { $_.id -notlike 'AC-EXT-*' })
$ext = @($real.items | Where-Object { $_.id -like 'AC-EXT-*' })
Check '仓库矩阵：AC-01 到 AC-11 每组都有' ((@($base | ForEach-Object { $_.id.Substring(0, 5) } | Sort-Object -Unique) -join ',') -eq 'AC-01,AC-02,AC-03,AC-04,AC-05,AC-06,AC-07,AC-08,AC-09,AC-10,AC-11')
Check '仓库矩阵：扩展两组都在且全是 staged' ($ext.Count -gt 0 -and @($ext | Where-Object stage -ne 'staged').Count -eq 0 -and (@($ext | ForEach-Object { $_.id.Substring(0, 9) } | Sort-Object -Unique) -join ',') -eq 'AC-EXT-01,AC-EXT-02')
$ids = @($real.items | ForEach-Object id)
if (Test-Path -LiteralPath $Spec) {
    $docIds = @(Get-SpecAcceptanceIds (Get-Content -Raw -LiteralPath $Spec))
    $missDoc = @($ids | Where-Object { $_ -notin $docIds })
    $missMx = @($docIds | Where-Object { $_ -notin $ids })
    Check '规格文档：矩阵里的编号文档里都有' ($missDoc.Count -eq 0) ($missDoc -join ',')
    Check '规格文档：文档清单里的编号矩阵里都有' ($missMx.Count -eq 0) ($missMx -join ',')
} else {
    Check "规格文档存在：$Spec" $false
}

Write-Output ''
if ($script:ok) { Write-Output "== 全部通过（$script:count 条）"; exit 0 }
Write-Output "== 有失败（共 $script:count 条）"
exit 1
