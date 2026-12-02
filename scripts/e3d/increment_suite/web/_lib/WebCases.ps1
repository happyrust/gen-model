#requires -Version 7
<#
.SYNOPSIS
    网页验收用例表（web-cases.json）的公共函数（只供 web/ 下的脚本点源引用，自己不做任何事）：
    读表、静态核对（不要 E3D、不要后端）、把表里的名字在隔离后端的模型树上对到参考号、按表生成页面那一侧 runner 的运行配置。

    为什么单独一份：资产检查（Test-WebAssets.ps1）和编排（Invoke-SuiteWeb.ps1）要用同一套「这张表写得对不对」的判断。
    各写一遍的话，资产检查放过去的表到了编排那里才报错（那时已经动过副本、起过后端），资产检查就白查了。

    表里只写名字和宏本身的改动，不写参考号、会话号、本机路径：参考号每次从后端的树上现取（删掉重建之后同一个名字的参考号会变），
    本机路径只从本机配置来。套件用例的腿（哪份宏、写哪个库）也不在表里重写一遍，去套件的主清单里取。

    静态核对的每条问题带一个固定的代号（required-missing、suite-case-missing、name-not-in-setup……），反例按代号断言。
#>

$script:WebCaseSchema = 'increment-web-cases/1'
# 几何改动的种类。X（和用例表写明的改动对得上）现在只会核对 translate；其余几种写在表里给人看，由 W3（场景 = 后端）、W4（场景 = E3D）判。
$script:WebCaseGeometryKinds = @('translate', 'rotate', 'resize', 'add', 'remove', 'reparent', 'respec', 'members', 'none')
$script:WebCaseTruthModes = @('per-item', 'count-union')
# 表里 restore 的写法 → 页面那一侧 W7 的比法
$script:WebCaseRestoreModes = [ordered]@{ same_as_before = 'identical'; rebuild = 'rebuild' }
$script:WebCaseRunModes = @('auto', 'manual')
$script:WebCaseTreeLists = @('added', 'deleted', 'renamed', 'moved')
$script:WebCaseNameShape = '^/[A-Za-z0-9_.-]+$'
# hold_before_click_s 最多写到多少秒（写大了一条腿白等；页面最慢每 60 秒重新核对一次行的状态，等两个这样的间隔就到头了）
$script:WebCaseHoldMaxSecs = 120
# 管道逐件比对还不能交给页面 judge（它的 per-item 只认参考号，匿名管段会进 unplaced）。
# 这四条保持 count-union，同时必须声明 w4_per_item，离线契约才认。
$script:WebCasePipePerItemIds = @('K24', 'K25', 'K26', 'K27')
$script:WebCasePipeRoot = '/AIOS-SUITE-PIPE-P'

function Test-WebCaseKey($Object, [string]$Name) {
    # JSON 对象里有没有这个键（值是 null、空数组也算有：「没写」和「写了空的」是两回事）。
    return ($Object -is [pscustomobject] -and $null -ne $Object.PSObject.Properties[$Name])
}

function Get-WebCaseList($Value) {
    # JSON 里的一个值当列表用：null → 空；单个值 → 一项；数组 → 逐项。调用处用 @(...) 收（函数回空列表时调用方拿到的是 $null）。
    if ($null -eq $Value) { return }
    foreach ($item in @($Value)) { $item }
}

function Read-WebCaseTable {
    # 读用例表。只管读得出来；写得对不对由 Test-WebCaseTable 判。
    param([Parameter(Mandatory)][string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "没有用例表：$Path" }
    try { $doc = Get-Content -LiteralPath $Path -Raw -Encoding UTF8 | ConvertFrom-Json }
    catch { throw "用例表不是合法的 JSON（$Path）：$($_.Exception.Message)" }
    if ($doc -isnot [pscustomobject]) { throw "用例表的顶层不是对象：$Path" }
    return [pscustomobject]@{
        path   = (Resolve-Path -LiteralPath $Path).Path
        sha256 = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
        doc    = $doc
    }
}

function Get-WebSuiteFacts {
    # 套件的主清单加片段合成的用例表（用套件自己的读法 SuiteManifest.ps1，不另写一遍）：用例号 → 腿、库、setup。只读清单文件，不碰 E3D。
    param([Parameter(Mandatory)][string]$SuiteDir)
    . (Join-Path $SuiteDir 'SuiteManifest.ps1')
    $merged = Read-SuiteManifest -SuiteDir $SuiteDir
    $byId = [Collections.Generic.Dictionary[string, object]]::new([StringComparer]::Ordinal)
    foreach ($c in $merged.cases) { $byId[[string]$c.id] = $c }
    return [pscustomobject]@{ dir = (Resolve-Path -LiteralPath $SuiteDir).Path; cases = $byId; problems = @($merged.problems) }
}

function Get-WebMacroNames {
    <#
        一份宏会建出哪些名字：写死的（NEW <类型> /名字、NAME /名字），加上循环里拼出来的（!nm = '/前缀$!i' 这种，记成一条模式，变量的位置认数字）。
        注释行不算。只看宏的字面：用它判断「表里写的节点名字是不是 setup 会建的」，挡的是写错名字，不是证明元素真的在。
    #>
    param([Parameter(Mandatory)][string]$Path)
    $literal = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $patterns = [Collections.Generic.List[string]]::new()
    foreach ($line in [IO.File]::ReadAllLines($Path)) {
        if ($line -match '^\s*--') { continue }
        if ($line -cmatch '^\s*(?:NEW\s+[A-Za-z]+|NAME)\s+(/[A-Za-z0-9_.-]+)\s*$') { [void]$literal.Add($Matches[1]) }
        elseif ($line -cmatch "^\s*!\w+\s*=\s*'(/[^']+)'\s*`$") {
            $parts = [regex]::Split($Matches[1], '\$!\w+')
            if ($parts.Count -gt 1) { $patterns.Add('^' + ((@($parts | ForEach-Object { [regex]::Escape($_) })) -join '[0-9]+') + '$') }
        }
    }
    return [pscustomobject]@{ literal = $literal; patterns = $patterns.ToArray() }
}

function Test-WebCaseTable {
    <#
        静态核对一张用例表（不要 E3D、不要后端）：表的格式；每条引用的套件用例在主清单里、正好 apply / restore 两条腿、宏文件在；
        表里写的节点名字是 setup 宏会建的（apply 之后才有的名字，要在 apply 宏里找得到）。
        回问题清单，每条 { code； where； text }。空清单 = 过了。

        -Suite 是 Get-WebSuiteFacts 的结果；反例可以往它的 cases 里塞一条假的套件用例（比如宏文件不存在的）。
    #>
    param([Parameter(Mandatory)]$Doc, [Parameter(Mandatory)]$Suite)
    $problems = [Collections.Generic.List[object]]::new()
    $add = { param([string]$code, [string]$where, [string]$text) $problems.Add([pscustomobject]@{ code = $code; where = $where; text = $text }) }
    $macroPath = { param([string]$rel) Join-Path $Suite.dir ((($rel -replace '@[0-9+]+$', '')) -replace '/', '\') }
    $namesOf = @{}
    $created = {
        # 一份宏建出来的名字（读过的记着，不重复读）；宏文件不在回 $null
        param([string]$rel)
        $key = $rel -replace '@[0-9+]+$', ''
        if (-not $namesOf.ContainsKey($key)) {
            $p = & $macroPath $key
            $namesOf[$key] = if (Test-Path -LiteralPath $p -PathType Leaf) { Get-WebMacroNames -Path $p } else { $null }
        }
        return $namesOf[$key]
    }
    $madeBy = {
        # 这个名字是不是这几份宏里的某一份建的
        param([string]$name, [string[]]$macros)
        foreach ($m in $macros) {
            $n = & $created $m
            if (-not $n) { continue }
            if ($n.literal.Contains($name)) { return $true }
            foreach ($pattern in $n.patterns) { if ($name -cmatch $pattern) { return $true } }
        }
        return $false
    }
    $isName = { param($value) ($value -is [string]) -and ($value -cmatch $script:WebCaseNameShape) }
    $nameList = {
        # 一项要是「名字的数组」：不是就记一条问题，回其中写对了的名字
        param($value, [string]$where, [string]$what)
        if ($null -eq $value) { & $add 'name-list-bad' $where "$what 要写成名字的数组（没有就写 []）"; return }
        foreach ($item in @($value)) {
            if (& $isName $item) { $item } else { & $add 'name-bad' $where "$what 里的 $item 不是「/名字」的写法" }
        }
    }

    # ── 表头 ──
    if (-not (Test-WebCaseKey $Doc 'schema') -or [string]$Doc.schema -cne $script:WebCaseSchema) {
        & $add 'schema-bad' '表头' "schema 要是 $($script:WebCaseSchema)"
    }
    $defaults = if (Test-WebCaseKey $Doc 'defaults') { $Doc.defaults } else { $null }
    if ($defaults -isnot [pscustomobject]) {
        & $add 'required-missing' '表头' '少 defaults（缺省装哪些节点、展开哪几层、每个库导哪个元素、哪些节点拿去和 E3D 比）'
        $defaults = [pscustomobject]@{}
    }
    else {
        foreach ($need in 'load', 'expand', 'truth_export', 'truth_compare', 'signal', 'scene_to_mm') {
            if (-not (Test-WebCaseKey $defaults $need)) { & $add 'required-missing' 'defaults' "少 $need" }
        }
    }
    $cases = @(if (Test-WebCaseKey $Doc 'cases') { Get-WebCaseList $Doc.cases })
    if (-not $cases.Count) { & $add 'required-missing' '表头' '没有用例（cases）' }

    # ── 先过一遍：每条引用的套件用例；顺手收齐这张表用到的 setup 宏 ──
    # 「名字是不是 setup 会建的」按整张表用到的 setup 合起来判：起始数据包是这几份 setup 都跑过之后定的，
    # 一条只写 8000 库的用例也会装上另一个库的节点作对照。
    $setups = [Collections.Generic.List[string]]::new()
    $suiteOf = @{}
    $index = 0
    foreach ($case in $cases) {
        $index++
        $id = if (Test-WebCaseKey $case 'id') { [string]$case.id } else { '' }
        $where = "用例 $(if ($id) { $id } else { "（第 $index 条，没写 id）" })"
        $sc = if (Test-WebCaseKey $case 'suite_case') { [string]$case.suite_case } else { '' }
        if (-not $sc) { continue }
        if (-not $Suite.cases.ContainsKey($sc)) { & $add 'suite-case-missing' $where "套件的主清单和片段里都没有用例 $sc"; continue }
        $suiteCase = $Suite.cases[$sc]
        $suiteOf[$index] = $suiteCase
        if ([string]$suiteCase.copy -cne 'ams') { & $add 'suite-case-copy' $where "套件用例 $sc 用的副本是 $($suiteCase.copy)，这条轨道只有 ams" }
        $legs = @($suiteCase.legs)
        if ($legs.Count -ne 2) { & $add 'suite-case-legs' $where "套件用例 $sc 有 $($legs.Count) 条腿；这条轨道要正好两条（apply、restore）" }
        $dbs = @()
        foreach ($leg in $legs) {
            if ([string]$leg -notmatch '^[^@]+@([0-9]+)$') { & $add 'suite-case-legs' $where "腿 $leg 没有写明单独一个库（宏@库号）"; continue }
            $dbs += $Matches[1]
            if (-not (Test-Path -LiteralPath (& $macroPath $leg) -PathType Leaf)) { & $add 'macro-missing' $where "宏文件不在：$($leg -replace '@[0-9]+$', '')" }
        }
        if ($dbs.Count -eq 2 -and $dbs[0] -ne $dbs[1]) { & $add 'suite-case-legs' $where "两条腿写的不是同一个库：$($legs -join '、')" }
        foreach ($s in @($suiteCase.setup)) {
            if (-not (Test-Path -LiteralPath (& $macroPath $s) -PathType Leaf)) { & $add 'macro-missing' $where "setup 宏不在：$($s -replace '@[0-9+]+$', '')" }
            if ($setups -notcontains [string]$s) { $setups.Add([string]$s) }
        }
    }
    $inSetup = { param([string]$name) & $madeBy $name $setups.ToArray() }
    $needSetup = {
        param([string[]]$names, [string]$where, [string]$what)
        if (-not $setups.Count) { return }
        foreach ($name in $names) { if (-not (& $inSetup $name)) { & $add 'name-not-in-setup' $where "$what 里的 $name 不是 setup 宏会建的名字（查的是 $($setups -join '、')）" } }
    }

    # ── defaults ──
    $defaultLoad = @()
    if (Test-WebCaseKey $defaults 'load') {
        $defaultLoad = @(& $nameList $defaults.load 'defaults' 'load')
        if (-not $defaultLoad.Count) { & $add 'load-empty' 'defaults' 'load 是空的：至少要装一个节点' }
        & $needSetup $defaultLoad 'defaults' 'load'
    }
    if (Test-WebCaseKey $defaults 'expand') { & $needSetup @(& $nameList $defaults.expand 'defaults' 'expand') 'defaults' 'expand' }
    $exportOf = @{}
    if (Test-WebCaseKey $defaults 'truth_export') {
        if ($defaults.truth_export -isnot [pscustomobject]) { & $add 'truth-export-bad' 'defaults' 'truth_export 要写成 { "库号": "/元素名" }' }
        else {
            foreach ($p in $defaults.truth_export.PSObject.Properties) {
                if ($p.Name -notmatch '^[0-9]+$' -or -not (& $isName $p.Value)) { & $add 'truth-export-bad' 'defaults' "truth_export 的 $($p.Name) 这一项要是 库号 → /元素名"; continue }
                $exportOf[$p.Name] = [string]$p.Value
                & $needSetup @([string]$p.Value) 'defaults' 'truth_export'
            }
        }
    }
    $compareOf = @{}
    $readCompare = {
        # truth_compare：名字 → 比法。回写对了的那几项（名字 → 比法）
        param($value, [string]$where)
        $out = @{}
        if ($value -isnot [pscustomobject]) { & $add 'truth-compare-bad' $where 'truth_compare 要写成 { "/节点名": "per-item" 或 "count-union" }'; return $out }
        foreach ($p in $value.PSObject.Properties) {
            if (-not (& $isName $p.Name) -or $script:WebCaseTruthModes -cnotcontains [string]$p.Value) {
                & $add 'truth-compare-bad' $where "truth_compare 的 $($p.Name) 这一项要是 /节点名 → $($script:WebCaseTruthModes -join ' 或 ')"
                continue
            }
            $out[$p.Name] = [string]$p.Value
        }
        return $out
    }
    if (Test-WebCaseKey $defaults 'truth_compare') {
        $compareOf = & $readCompare $defaults.truth_compare 'defaults'
        & $needSetup @($compareOf.Keys) 'defaults' 'truth_compare'
    }
    if (Test-WebCaseKey $defaults 'signal') {
        $auto = if (Test-WebCaseKey $defaults.signal 'auto') { @(Get-WebCaseList $defaults.signal.auto) } else { @() }
        if (-not $auto.Count -or @($auto | Where-Object { $_ -isnot [string] -or -not $_ }).Count) { & $add 'signal-bad' 'defaults' 'signal.auto 要写成行上该出现的标记的数组（如 ["lagging", "reloadable"]）' }
        # 手动路径的两段标记（点行上的「更新」之前、后端追上之后）：写了就要写对；表里有手动路径的用例就必须写
        $marksOk = { param($value) $list = @(Get-WebCaseList $value); [bool]($list.Count -and -not @($list | Where-Object { $_ -isnot [string] -or -not $_ }).Count) }
        $manualCases = @($cases | Where-Object { (Test-WebCaseKey $_ 'mode') -and [string]$_.mode -ceq 'manual' })
        if (Test-WebCaseKey $defaults.signal 'manual') {
            $manualSignal = $defaults.signal.manual
            if (-not ((Test-WebCaseKey $manualSignal 'first') -and (Test-WebCaseKey $manualSignal 'then') -and (& $marksOk $manualSignal.first) -and (& $marksOk $manualSignal.then))) {
                & $add 'signal-bad' 'defaults' 'signal.manual 要写成 { "first": [点行上的「更新」之前该有的标记], "then": [后端追上之后该有的标记] }'
            }
        }
        elseif ($manualCases.Count) { & $add 'signal-bad' 'defaults' '表里有手动路径（mode 是 manual）的用例，signal 里要写 manual（first、then 两段标记）' }
    }
    if (Test-WebCaseKey $defaults 'scene_to_mm') {
        $scale = $defaults.scene_to_mm
        if (-not ($scale -is [ValueType] -and $scale -isnot [bool] -and [double]$scale -gt 0)) { & $add 'scale-bad' 'defaults' 'scene_to_mm 要是正数（场景的一个单位是多少毫米）' }
    }
    if (Test-WebCaseKey $defaults 'ignore_errors') {
        foreach ($rule in @(Get-WebCaseList $defaults.ignore_errors)) {
            $pattern = if (Test-WebCaseKey $rule 'pattern') { [string]$rule.pattern } else { '' }
            $reason = if (Test-WebCaseKey $rule 'reason') { [string]$rule.reason } else { '' }
            if (-not $pattern -or -not $reason) { & $add 'ignore-bad' 'defaults' 'ignore_errors 的每一条要有 pattern 和 reason（为什么不算报错）'; continue }
            try { [void][regex]::new($pattern) } catch { & $add 'ignore-bad' 'defaults' "ignore_errors 的 pattern 不是合法的正则：$pattern" }
        }
    }

    # 名字是哪几份 setup、在哪个库建出来的。零信号专例要核对「改的和对照的在同一个库」。
    $setupDbsOf = {
        param([string]$name)
        $found = @()
        foreach ($macro in $setups) {
            $names = & $created $macro
            if (-not $names) { continue }
            $hit = $names.literal.Contains($name)
            if (-not $hit) { foreach ($pattern in $names.patterns) { if ($name -cmatch $pattern) { $hit = $true; break } } }
            if ($hit -and [string]$macro -match '@([0-9]+)') { $found += $Matches[1] }
        }
        @($found | Select-Object -Unique)
    }

    # ── 逐条用例 ──
    $seen = @{}
    $zeroSignalCases = 0
    $pipePerItemSeen = @{}
    $index = 0
    foreach ($case in $cases) {
        $index++
        if ($case -isnot [pscustomobject]) { & $add 'case-bad' "第 $index 条" '用例要写成一个对象'; continue }
        $id = if (Test-WebCaseKey $case 'id') { [string]$case.id } else { '' }
        $where = "用例 $(if ($id) { $id } else { "（第 $index 条，没写 id）" })"
        foreach ($need in 'id', 'suite_case', 'title', 'apply', 'restore') {
            if (-not (Test-WebCaseKey $case $need) -or $null -eq $case.$need -or "$($case.$need)" -eq '') { & $add 'required-missing' $where "少必填项 $need" }
        }
        if ($id) {
            if ($id -cnotmatch '^K[0-9]+$') { & $add 'id-bad' $where 'id 要是 K 加数字（如 K16）' }
            if ($seen.ContainsKey($id)) { & $add 'id-duplicate' $where 'id 重复' } else { $seen[$id] = $true }
        }
        if ((Test-WebCaseKey $case 'mode') -and $script:WebCaseRunModes -cnotcontains [string]$case.mode) {
            & $add 'mode-bad' $where "mode 要是 $($script:WebCaseRunModes -join ' 或 ')（不写就是 auto）"
        }
        if (Test-WebCaseKey $case 'hold_before_click_s') {
            $hold = $case.hold_before_click_s
            $isNumber = $hold -is [int] -or $hold -is [long] -or $hold -is [double] -or $hold -is [decimal]
            if (-not ($isNumber -and [double]$hold -ge 0 -and [double]$hold -le $script:WebCaseHoldMaxSecs)) {
                & $add 'hold-bad' $where "hold_before_click_s 要是 0 到 $($script:WebCaseHoldMaxSecs) 之间的秒数（后端跟上之后再等多久才点取最新）"
            }
        }
        $suiteCase = $suiteOf[$index]
        $applyMacro = if ($suiteCase -and @($suiteCase.legs).Count -ge 1) { [string]@($suiteCase.legs)[0] } else { '' }
        $db = if ($applyMacro -match '@([0-9]+)$') { $Matches[1] } else { '' }

        $load = $defaultLoad
        if (Test-WebCaseKey $case 'load') {
            $load = @(& $nameList $case.load $where 'load')
            if (-not $load.Count) { & $add 'load-empty' $where 'load 是空的：至少要装一个节点' }
            & $needSetup $load $where 'load'
        }
        if (Test-WebCaseKey $case 'expand') { & $needSetup @(& $nameList $case.expand $where 'expand') $where 'expand' }
        $compare = $compareOf
        if (Test-WebCaseKey $case 'truth_compare') {
            $own = & $readCompare $case.truth_compare $where
            & $needSetup @($own.Keys) $where 'truth_compare'
            $compare = @{}
            foreach ($key in $compareOf.Keys) { $compare[$key] = $compareOf[$key] }
            foreach ($key in $own.Keys) { $compare[$key] = $own[$key] }
        }
        $loaded = {
            # 这几个名字要在这条用例装的节点里：行上的信号、重载、和 E3D 比，说的都是装着的节点
            param([string[]]$names, [string]$what)
            foreach ($name in $names) { if ($load -cnotcontains $name) { & $add 'not-loaded' $where "$what 里的 $name 不在这条用例装的节点里" } }
        }

        $apply = if (Test-WebCaseKey $case 'apply') { $case.apply } else { $null }
        if ($null -ne $apply -and $apply -isnot [pscustomobject]) { & $add 'apply-bad' $where 'apply 要写成一个对象（tree、reload、geometry、e3d_truth）' }
        elseif ($apply) {
            foreach ($need in 'tree', 'reload', 'e3d_truth') {
                if (-not (Test-WebCaseKey $apply $need)) { & $add 'required-missing' $where "apply 少必填项 $need" }
            }
            # 树该怎样
            if (Test-WebCaseKey $apply 'tree') {
                $tree = $apply.tree
                if ($tree -is [string]) {
                    if ($tree -cne 'unchanged') { & $add 'tree-bad' $where 'tree 要么写 "unchanged"，要么写一个对象（added / deleted / renamed / moved）' }
                }
                elseif ($tree -is [pscustomobject]) {
                    $keys = @($tree.PSObject.Properties.Name)
                    if (-not $keys.Count) { & $add 'tree-bad' $where 'tree 写成了空对象：树不变就写 "unchanged"' }
                    foreach ($key in $keys) { if ($script:WebCaseTreeLists -cnotcontains $key) { & $add 'tree-bad' $where "tree 里不认识的一项 $key（认 $($script:WebCaseTreeLists -join ' / ')）" } }
                    if (Test-WebCaseKey $tree 'added') {
                        foreach ($name in @(& $nameList $tree.added $where 'tree.added')) {
                            if ($applyMacro -and -not (& $madeBy $name @($applyMacro))) { & $add 'name-not-in-apply' $where "tree.added 里的 $name 在 apply 宏里找不到（$($applyMacro -replace '@[0-9]+$', '')）" }
                        }
                    }
                    if (Test-WebCaseKey $tree 'deleted') { & $needSetup @(& $nameList $tree.deleted $where 'tree.deleted') $where 'tree.deleted' }
                    if (Test-WebCaseKey $tree 'renamed') {
                        foreach ($item in @(Get-WebCaseList $tree.renamed)) {
                            $from = if (Test-WebCaseKey $item 'from') { $item.from } else { $null }
                            $to = if (Test-WebCaseKey $item 'to') { $item.to } else { $null }
                            if (-not (& $isName $from) -or -not (& $isName $to)) { & $add 'tree-bad' $where 'tree.renamed 的每一项要写 { "from": "/原名", "to": "/新名" }'; continue }
                            & $needSetup @([string]$from) $where 'tree.renamed 的 from'
                            if ($applyMacro -and -not (& $madeBy ([string]$to) @($applyMacro))) { & $add 'name-not-in-apply' $where "tree.renamed 的新名 $to 在 apply 宏里找不到（$($applyMacro -replace '@[0-9]+$', '')）" }
                        }
                    }
                    if (Test-WebCaseKey $tree 'moved') {
                        foreach ($item in @(Get-WebCaseList $tree.moved)) {
                            $parts = @(foreach ($key in 'name', 'from', 'to') { if (Test-WebCaseKey $item $key) { $item.$key } else { $null } })
                            if (@($parts | Where-Object { -not (& $isName $_) }).Count) { & $add 'tree-bad' $where 'tree.moved 的每一项要写 { "name": "/谁", "from": "/原来的上级", "to": "/新的上级" }'; continue }
                            & $needSetup @($parts | ForEach-Object { [string]$_ }) $where 'tree.moved'
                        }
                    }
                }
                else { & $add 'tree-bad' $where 'tree 要么写 "unchanged"，要么写一个对象（added / deleted / renamed / moved）' }
            }
            # 哪些根该重载、哪些根名下的模型该没了
            $reload = @()
            if (Test-WebCaseKey $apply 'reload') {
                $reload = @(& $nameList $apply.reload $where 'apply.reload')
                & $loaded $reload 'apply.reload'
            }
            $withdrawn = @()
            if (Test-WebCaseKey $apply 'withdrawn') {
                $withdrawn = @(& $nameList $apply.withdrawn $where 'apply.withdrawn')
                & $loaded $withdrawn 'apply.withdrawn'
            }
            # 手动路径：「更新」是在一个受影响的节点的行上点的，没有受影响的节点就没处点
            if ((Test-WebCaseKey $case 'mode') -and [string]$case.mode -ceq 'manual' -and -not ($reload.Count + $withdrawn.Count)) {
                & $add 'manual-no-row' $where '手动路径要在一个受影响的节点的行上点「更新」，但 apply.reload 和 apply.withdrawn 都是空的'
            }
            # 几何怎么变
            if (Test-WebCaseKey $apply 'geometry') {
                $geometry = $apply.geometry
                $kind = if (Test-WebCaseKey $geometry 'kind') { [string]$geometry.kind } else { '' }
                if ($script:WebCaseGeometryKinds -cnotcontains $kind) { & $add 'geometry-bad' $where "geometry.kind 要是 $($script:WebCaseGeometryKinds -join ' / ') 之一" }
                $geometryRoots = $reload
                if (Test-WebCaseKey $geometry 'roots') {
                    $geometryRoots = @(& $nameList $geometry.roots $where 'geometry.roots')
                    & $loaded $geometryRoots 'geometry.roots'
                }
                if ($kind -ceq 'translate') {
                    $by = if (Test-WebCaseKey $geometry 'by_mm') { @(Get-WebCaseList $geometry.by_mm) } else { @() }
                    if ($by.Count -ne 3 -or @($by | Where-Object { -not ($_ -is [ValueType] -and $_ -isnot [bool]) }).Count) {
                        & $add 'geometry-bad' $where 'geometry 是平移时 by_mm 要写三个数（东、北、上，mm）'
                    }
                    if (-not $geometryRoots.Count) { & $add 'geometry-bad' $where 'geometry 是平移，但没说是哪几个根（roots 没写，reload 也是空的）' }
                }
            }
            # E3D 真值比哪几个节点
            if (Test-WebCaseKey $apply 'e3d_truth') {
                $truth = @()
                if ($null -ne $apply.e3d_truth) { $truth = @(& $nameList $apply.e3d_truth $where 'apply.e3d_truth') }
                & $loaded $truth 'apply.e3d_truth'
                foreach ($name in $truth) {
                    if (-not $compare.ContainsKey($name)) { & $add 'truth-no-mode' $where "apply.e3d_truth 里的 $name 没有写比法（truth_compare 里没有它）" }
                }
                if ($truth.Count -and $db -and -not $exportOf.ContainsKey($db)) { & $add 'truth-no-export' $where "这条用例写的是库 $db，defaults.truth_export 里没有写这个库导哪个元素" }
            }
            # 加装（可选）：apply 腿点完「取最新」之后，在同一个页面里再装上的节点——起点时它们是空的、装不进场景，apply 把几何搬到了它们名下。
            # 装上之后拿它们和这条腿的 E3D 导出比，所以要有比法、这条用例要有导出；它们不在 load 里（在的话开头就装上了）
            if (Test-WebCaseKey $apply 'then_load') {
                $thenLoad = @(& $nameList $apply.then_load $where 'apply.then_load')
                if (-not $thenLoad.Count) { & $add 'then-load-bad' $where 'apply.then_load 是空的：不加装就不写这一项' }
                if (@($thenLoad | Select-Object -Unique).Count -ne $thenLoad.Count) { & $add 'then-load-bad' $where 'apply.then_load 里有重复的名字' }
                & $needSetup $thenLoad $where 'apply.then_load'
                foreach ($name in $thenLoad) {
                    if ($load -ccontains $name) { & $add 'then-load-bad' $where "apply.then_load 里的 $name 已经在这条用例装的节点里（load），开头就装上了" }
                    if (-not $compare.ContainsKey($name)) { & $add 'truth-no-mode' $where "apply.then_load 里的 $name 没有写比法（truth_compare 里没有它）：装上之后要拿它和 E3D 比" }
                }
                $exports = (Test-WebCaseKey $apply 'e3d_truth') -and @(Get-WebCaseList $apply.e3d_truth).Count -gt 0
                if (-not $exports) { & $add 'then-load-bad' $where 'apply.then_load 装上之后要和这条腿的 E3D 导出比，但 apply.e3d_truth 是空的（这条用例不导出）' }
                if ((Test-WebCaseKey $case 'mode') -and [string]$case.mode -ceq 'manual') { & $add 'then-load-bad' $where '手动路径（mode 是 manual）的用例不支持 apply.then_load' }
            }
            # 管道逐件（WEB-3）：活路径必须仍是 count-union。页面 judge 的 per-item 不认匿名管段，改过去真机会把 W4 判红。
            if ((Test-WebCaseKey $case 'w4_per_item') -and $case.w4_per_item -eq $true) {
                if ($id) { $pipePerItemSeen[$id] = $true }
                $pipeMode = if ($compare.ContainsKey($script:WebCasePipeRoot)) { [string]$compare[$script:WebCasePipeRoot] } else { '' }
                if ($pipeMode -cne 'count-union') {
                    & $add 'pipe-live-mode' $where "声明了 w4_per_item，但 $script:WebCasePipeRoot 的活路径比法是 $(if ($pipeMode) { $pipeMode } else { '（没写）' })。页面 judge 只按参考号做 per-item，匿名管段会进 unplaced；活路径保持 count-union，逐件比由离线 compare_key 契约守"
                }
            }
            # 同库零信号（WEB-2）：改一个装着的节点，另一个同库已装节点不得被重载。W5 不放行 KG3。
            if (Test-WebCaseKey $case 'zero_signal') {
                $zero = $case.zero_signal
                if ($zero -isnot [pscustomobject]) { & $add 'zero-signal-bad' $where 'zero_signal 要写成 { changed, control, w5: "strict" }' }
                else {
                    $changed = if (Test-WebCaseKey $zero 'changed') { [string]$zero.changed } else { '' }
                    $control = if (Test-WebCaseKey $zero 'control') { [string]$zero.control } else { '' }
                    $w5 = if (Test-WebCaseKey $zero 'w5') { [string]$zero.w5 } else { '' }
                    if (-not (& $isName $changed) -or -not (& $isName $control)) { & $add 'zero-signal-bad' $where 'zero_signal.changed 和 control 都要是 /节点名' }
                    elseif ($changed -ceq $control) { & $add 'zero-signal-bad' $where 'zero_signal 的 changed 和 control 是同一个节点' }
                    else {
                        & $loaded @($changed, $control) 'zero_signal'
                        if ($reload -cnotcontains $changed) { & $add 'zero-signal-control' $where "zero_signal.changed $changed 不在 apply.reload 里：这条专例要真的改一个装着的节点" }
                        if (($reload + $withdrawn) -ccontains $control) { & $add 'zero-signal-control' $where "zero_signal.control $control 写进了 reload 或 withdrawn：它该是同库里不该有信号的那个节点" }
                        if ($w5 -cne 'strict') { & $add 'zero-signal-strict' $where 'zero_signal.w5 必须是 strict：W5 不再把同库陪着重载记成已知缺口 KG3' }
                        if ($db) {
                            $changedDbs = @(& $setupDbsOf $changed)
                            $controlDbs = @(& $setupDbsOf $control)
                            if ($changedDbs -notcontains $db -or $controlDbs -notcontains $db) {
                                & $add 'zero-signal-library' $where "zero_signal 的 $changed 与 $control 不都是库 $db 的 setup 建出来的（changed 在 $($changedDbs -join '、')，control 在 $($controlDbs -join '、')）"
                            }
                        }
                    }
                    if ($w5 -ceq 'strict' -and (& $isName $changed) -and (& $isName $control) -and $changed -cne $control) { $zeroSignalCases++ }
                }
            }
        }
        if ((Test-WebCaseKey $case 'restore') -and "$($case.restore)" -ne '' -and @($script:WebCaseRestoreModes.Keys) -cnotcontains [string]$case.restore) {
            & $add 'restore-bad' $where "restore 要是 $(@($script:WebCaseRestoreModes.Keys) -join ' 或 ')"
        }
    }
    if ($cases.Count -and $zeroSignalCases -lt 1) {
        & $add 'zero-signal-missing' '表' '缺一条同库零信号专例：改一个装着的节点（zero_signal.changed 在 apply.reload 里），断言同库另一个已装节点（control）零重载，且 zero_signal.w5 是 strict'
    }
    foreach ($pipeId in $script:WebCasePipePerItemIds) {
        if (-not $pipePerItemSeen.ContainsKey($pipeId)) {
            & $add 'pipe-per-item-missing' "用例 $pipeId" '管道用例要声明 w4_per_item: true。活路径仍是 count-union；逐件键在快照的 compare_key，由离线契约核对'
        }
    }
    return $problems.ToArray()
}

function Test-WebBoxesClose($Left, $Right, [double]$ToleranceMm) {
    $a = @($Left); $b = @($Right)
    if ($a.Count -ne 6 -or $b.Count -ne 6) { return $false }
    for ($i = 0; $i -lt 6; $i++) {
        if ([math]::Abs([double]$a[$i] - [double]$b[$i]) -gt $ToleranceMm) { return $false }
    }
    return $true
}

function Get-WebUnionBox($Boxes) {
    $out = @(1e300, 1e300, 1e300, -1e300, -1e300, -1e300)
    $n = 0
    foreach ($box in @($Boxes)) {
        $b = @($box)
        if ($b.Count -ne 6) { continue }
        $n++
        for ($i = 0; $i -lt 3; $i++) { if ([double]$b[$i] -lt $out[$i]) { $out[$i] = [double]$b[$i] } }
        for ($i = 3; $i -lt 6; $i++) { if ([double]$b[$i] -gt $out[$i]) { $out[$i] = [double]$b[$i] } }
    }
    if (-not $n) { return @() }
    return $out
}

function Get-WebMemberCompareKey($Member) {
    <#
        与 src/rvm_baseline/snapshot.rs 的 assign_web_compare_keys 同一把键，给离线自测用。
        有 compare_key 就用它；否则有参考号用参考号（下划线改成斜杠）；再否则 path#序号。
        页面 judge 不读 compare_key。见该函数的注释。
    #>
    if ($Member -and (Test-WebCaseKey $Member 'compare_key') -and [string]$Member.compare_key) { return [string]$Member.compare_key }
    $resolved = -not ($Member -and (Test-WebCaseKey $Member 'resolved') -and $Member.resolved -eq $false)
    if ($resolved -and $Member -and (Test-WebCaseKey $Member 'refno') -and [string]$Member.refno) {
        $refno = ([string]$Member.refno).Trim().TrimStart('=')
        if ($refno -notmatch '/') { $refno = $refno.Replace('_', '/') }
        return $refno
    }
    $ordinal = 0
    if ($Member -and (Test-WebCaseKey $Member 'ordinal') -and $null -ne $Member.ordinal) { $ordinal = [int]$Member.ordinal }
    $path = if ($Member -and (Test-WebCaseKey $Member 'path')) { [string]$Member.path } else { '' }
    return "path:${path}#${ordinal}"
}

function Compare-WebTruthItems {
    <#
        两批「键 → 包围盒」逐件比，同时报件数加总包围盒是否一样。
        用来钉住 count-union 会漏的那种错：件数不变、总包围盒不变，但某一件换了或挪到了总包围盒里面。
    #>
    param($Before, $After, [double]$ToleranceMm = 1)
    $left = @{}; $right = @{}
    foreach ($item in @($Before)) { $left[[string]$item.key] = @($item.box) }
    foreach ($item in @($After)) { $right[[string]$item.key] = @($item.box) }
    $problems = [Collections.Generic.List[string]]::new()
    foreach ($key in @($left.Keys | Sort-Object)) {
        if (-not $right.ContainsKey($key)) { $problems.Add("missing:$key"); continue }
        if (-not (Test-WebBoxesClose $left[$key] $right[$key] $ToleranceMm)) { $problems.Add("box:$key") }
    }
    foreach ($key in @($right.Keys | Sort-Object)) { if (-not $left.ContainsKey($key)) { $problems.Add("extra:$key") } }
    $countUnion = ($left.Count -eq $right.Count)
    if ($left.Count -and $right.Count) {
        $countUnion = $countUnion -and (Test-WebBoxesClose (Get-WebUnionBox @($left.Values)) (Get-WebUnionBox @($right.Values)) $ToleranceMm)
    }
    return [pscustomobject]@{ per_item = @($problems); count_union_same = [bool]$countUnion }
}

function Test-WebW5StrictControl {
    <#
        W5 严格门控：对照根只要出现在回执的重载名单里就算不过，哪怕新增 0、撤下 0。
        那一种正是页面 judge 记成 KG3 的形状（judge.mjs judgeUnexpectedReload）。这里不再放行。
        没有重载（$Reloaded 为 $null）回 $null。
    #>
    param($Reloaded)
    if ($null -eq $Reloaded) { return $null }
    $added = if ($Reloaded.PSObject.Properties['added']) { $Reloaded.added } else { '?' }
    $removed = if ($Reloaded.PSObject.Properties['removed']) { $Reloaded.removed } else { '?' }
    return "对照根被重载了（added=$added removed=$removed）。W5 严格门控不把「同库陪着重载、构件没有增减」记成 KG3"
}

function Get-WebSuiteNodes {
    <#
        隔离后端的模型树上，名字匹配 -RootPattern 的根（只取后端盯着的库里的）连同下面所有节点：名字、参考号、类型、库号、上级。
        只读，只问这台隔离后端（连接由 New-WebStackApiClient 给，只通本机回环上配的那个端口）。
        要先点源 WebStack.ps1、BackendStart.ps1。
    #>
    param([Parameter(Mandatory)]$Settings, [string]$RootPattern = '^/AIOS-SUITE-', [int]$MaxNodes = 20000)
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $watch = @($Settings.watch | ForEach-Object { [int]$_ })
    $nodes = [Collections.Generic.List[object]]::new()
    $pending = [Collections.Generic.Queue[object]]::new()
    $client = New-WebStackApiClient -Settings $Settings
    try {
        $r = Invoke-WebStackClient -Client $client -Path '/api/v1/tree/roots?nouns=SITE,APPLDW'
        if ($r.status -ne 200) { throw "读不到模型树的根（HTTP $($r.status)）" }
        $doc = [System.Text.Json.JsonDocument]::Parse($r.text)
        try {
            foreach ($node in $doc.RootElement.GetProperty('nodes').EnumerateArray()) {
                $info = ConvertFrom-WebTreeNode $node
                if ($watch -notcontains $info.dbnum -or $info.name -cnotmatch $RootPattern) { continue }
                $entry = [pscustomobject]@{ name = $info.name; refno = $info.refno; noun = $info.noun; dbnum = [int]$info.dbnum; parent = ''; root = $info.refno; depth = 0; children = $info.children }
                $nodes.Add($entry); $pending.Enqueue($entry)
            }
        }
        finally { $doc.Dispose() }
        while ($pending.Count) {
            $at = $pending.Dequeue()
            if ($at.children -le 0) { continue }
            $x = Invoke-WebStackClient -Client $client -Path "/api/v1/tree/children?refno=$($at.refno -replace '_', '/')"
            if ($x.status -ne 200) { throw "读不到 $($at.refno) 的子节点（HTTP $($x.status)）" }
            $doc = [System.Text.Json.JsonDocument]::Parse($x.text)
            try {
                foreach ($node in $doc.RootElement.GetProperty('nodes').EnumerateArray()) {
                    $info = ConvertFrom-WebTreeNode $node
                    $entry = [pscustomobject]@{
                        name = $info.name; refno = $info.refno; noun = $info.noun; dbnum = $(if ($info.dbnum) { [int]$info.dbnum } else { $at.dbnum })
                        parent = $at.refno; root = $at.root; depth = $at.depth + 1; children = $info.children
                    }
                    $nodes.Add($entry); $pending.Enqueue($entry)
                }
            }
            finally { $doc.Dispose() }
            if ($nodes.Count -gt $MaxNodes) { throw "测试根下面的节点超过 $MaxNodes 个，不像这条轨道的那几棵树" }
        }
    }
    finally { $client.http.Dispose() }
    $byName = [Collections.Generic.Dictionary[string, object]]::new([StringComparer]::Ordinal)
    $duplicates = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($n in $nodes) {
        if ($n.name -cnotmatch $script:WebCaseNameShape) { continue }
        if ($byName.ContainsKey($n.name)) { [void]$duplicates.Add($n.name) } else { $byName[$n.name] = $n }
    }
    return [pscustomobject]@{
        nodes = $nodes.ToArray(); by_name = $byName; duplicates = @($duplicates); roots = @($nodes | Where-Object { $_.depth -eq 0 })
        requests = $client.requests; seconds = [math]::Round($clock.Elapsed.TotalSeconds, 2)
    }
}

function Get-WebStartTruth {
    <#
        起点的 E3D 导出（定起点时留在 <副本>\.baseline\rvm\ 里的快照）：库号 → { file； element }。
        页面那一侧拿它当「没改过的副本在 E3D 里的样子」：装好之后场景先和它对一遍，头一条腿的「改动之前」也是它。要先点源 StartPackage.ps1。
    #>
    param([Parameter(Mandatory)][string]$CopyRoot)
    $paths = Get-StartPaths $CopyRoot
    if (-not (Test-Path -LiteralPath $paths.truth -PathType Leaf)) { throw "起点没有留 E3D 导出的登记：$($paths.truth)" }
    $doc = Get-Content -LiteralPath $paths.truth -Raw -Encoding UTF8 | ConvertFrom-Json
    $dir = Split-Path -Parent $paths.truth
    $out = [ordered]@{}
    foreach ($e in @($doc.exports)) {
        $snapshot = @($e.files | Where-Object { [string]$_.file -like '*.snapshot.json' })
        if (-not $snapshot.Count) { throw "起点的 E3D 导出登记里，$($e.element) 没有快照文件" }
        $file = Join-Path $dir ([string]$snapshot[0].file)
        if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "起点的 E3D 导出快照不在：$file" }
        $out["$([int]$e.dbnum)"] = [pscustomobject]@{ file = $file; element = [string]$e.element }
    }
    return $out
}

function New-WebCaseStubTree {
    <#
        离线假模型树，给 New-WebRunConfig 的自测用。不连后端。
        名字和库号从这张表引用的套件用例的 setup 宏字面来（和静态核对同一套读法）；循环里拼出来的名字按模式对上表里出现的 /名字。
        一个名字在两个库里都建得出来时算重复。形状和 Get-WebSuiteNodes 的返回一样（by_name / duplicates）。
    #>
    param([Parameter(Mandatory)]$Doc, [Parameter(Mandatory)]$Suite)
    $macroPath = { param([string]$rel) Join-Path $Suite.dir ((($rel -replace '@[0-9+]+$', '')) -replace '/', '\') }
    $setups = [Collections.Generic.List[string]]::new()
    foreach ($case in @(if ($Doc -and (Test-WebCaseKey $Doc 'cases')) { Get-WebCaseList $Doc.cases })) {
        $sc = if (Test-WebCaseKey $case 'suite_case') { [string]$case.suite_case } else { '' }
        if (-not $sc -or -not $Suite.cases.ContainsKey($sc)) { continue }
        foreach ($s in @($Suite.cases[$sc].setup)) {
            if ($setups -notcontains [string]$s) { $setups.Add([string]$s) }
        }
    }
    $dbsOf = [Collections.Generic.Dictionary[string, Collections.Generic.List[int]]]::new([StringComparer]::Ordinal)
    $addDb = {
        param([string]$name, [int]$db)
        if (-not $dbsOf.ContainsKey($name)) { $dbsOf[$name] = [Collections.Generic.List[int]]::new() }
        if ($dbsOf[$name] -notcontains $db) { $dbsOf[$name].Add($db) }
    }
    $patterns = [Collections.Generic.List[object]]::new()
    foreach ($macro in $setups) {
        if ([string]$macro -notmatch '@([0-9]+)') { continue }
        $db = [int]$Matches[1]
        $path = & $macroPath $macro
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { continue }
        $names = Get-WebMacroNames -Path $path
        foreach ($literal in $names.literal) { & $addDb ([string]$literal) $db }
        foreach ($pattern in $names.patterns) { $patterns.Add([pscustomobject]@{ pattern = [string]$pattern; db = $db }) }
    }
    $pending = [Collections.Generic.Stack[object]]::new()
    $pending.Push($Doc)
    while ($pending.Count) {
        $value = $pending.Pop()
        if ($null -eq $value -or $value -is [string] -or $value -is [ValueType]) {
            if ($value -is [string] -and $value -cmatch $script:WebCaseNameShape -and -not $dbsOf.ContainsKey($value)) {
                foreach ($pat in $patterns) { if ($value -cmatch $pat.pattern) { & $addDb $value ([int]$pat.db) } }
            }
            continue
        }
        if ($value -is [pscustomobject]) {
            foreach ($p in $value.PSObject.Properties) { $pending.Push($p.Value) }
            continue
        }
        if ($value -is [System.Collections.IEnumerable]) {
            foreach ($item in @($value)) { $pending.Push($item) }
        }
    }
    $byName = [Collections.Generic.Dictionary[string, object]]::new([StringComparer]::Ordinal)
    $duplicates = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $nodes = [Collections.Generic.List[object]]::new()
    $seq = 0
    foreach ($name in @($dbsOf.Keys | Sort-Object)) {
        $dbs = @($dbsOf[$name])
        $seq++
        $db = [int]$dbs[0]
        $ref = "$db/$seq"
        $entry = [pscustomobject]@{ name = $name; refno = $ref; noun = 'STUB'; dbnum = $db; parent = ''; root = $ref; depth = 0; children = 0 }
        $nodes.Add($entry)
        $byName[$name] = $entry
        if ($dbs.Count -ne 1) { [void]$duplicates.Add($name) }
    }
    return [pscustomobject]@{
        nodes = $nodes.ToArray(); by_name = $byName; duplicates = @($duplicates); roots = @($nodes)
        requests = 0; seconds = 0
    }
}

function New-WebRunConfig {
    <#
        按用例表给页面那一侧的 runner（落地树 e2e/increment-pml/run.mjs）生成运行配置：表里的名字在这里换成参考号，每条腿配上要跑的命令。
        腿命令是 Invoke-WebLeg.ps1（它经套件入口开 E3D）；要拿 E3D 真值的腿，写宏之后同一批里接一步只读导出。
        写了 zero_signal 的用例原样抄到运行配置的这条用例上（case-runner.mjs 读 zero_signal，也认 zeroSignal）。
        w5 是 strict 时再写 disallowGaps: ["KG3"]：judge.mjs 在判定 W2/W5 之前按这两项从生效的已知缺口里拿掉 KG3。
        没写 zero_signal 的用例不带这两项，生成的 JSON 与原来一致。

        回 { config； problems； notes }：
          config    可以直接转成 JSON 写成运行配置
          problems  名字在树上找不到、找到不止一个、要比的节点不在要导出的库里……有一条就不该往下跑
          notes     用例号 → 表里写了、但 X 这一项现在还不会核对的几样（如实写进报告，免得以为都对过了）

        -Tree 是 Get-WebSuiteNodes 的结果；-StartTruth 是 Get-WebStartTruth 的结果。表要先过 Test-WebCaseTable。
    #>
    param(
        [Parameter(Mandatory)]$Doc, [Parameter(Mandatory)][string[]]$CaseIds, [Parameter(Mandatory)]$Suite, [Parameter(Mandatory)]$Tree,
        [Parameter(Mandatory)]$StartTruth, [Parameter(Mandatory)][string]$PageOrigin, [Parameter(Mandatory)][string]$BackendOrigin,
        [Parameter(Mandatory)][string]$Project, [Parameter(Mandatory)][string]$LegScript, [Parameter(Mandatory)][string]$Copy,
        [Parameter(Mandatory)][string]$LocalConfig, [string]$BrowserChannel = 'chrome', [string]$What = ''
    )
    $problems = [Collections.Generic.List[string]]::new()
    $notes = [ordered]@{}
    $defaults = $Doc.defaults
    $nodeOf = {
        param([string]$name, [string]$where)
        if (-not $Tree.by_name.ContainsKey($name)) { $problems.Add("${where}：后端的模型树上没有 $name"); return $null }
        if ($Tree.duplicates -ccontains $name) { $problems.Add("${where}：名字 $name 在后端的模型树上不止一个，对不到唯一的参考号") }
        return $Tree.by_name[$name]
    }
    $defaultCompare = @{}
    foreach ($p in $defaults.truth_compare.PSObject.Properties) { $defaultCompare[$p.Name] = [string]$p.Value }
    $signal = @($defaults.signal.auto | ForEach-Object { [string]$_ })
    # 手动路径的两段标记：点行上的「更新」之前、后端追上之后
    $manualFirst = @()
    $manualThen = @()
    if (Test-WebCaseKey $defaults.signal 'manual') {
        $manualFirst = @(Get-WebCaseList $defaults.signal.manual.first | ForEach-Object { [string]$_ })
        $manualThen = @(Get-WebCaseList $defaults.signal.manual.then | ForEach-Object { [string]$_ })
    }

    $casesOut = [Collections.Generic.List[object]]::new()
    foreach ($id in $CaseIds) {
        $case = @($Doc.cases | Where-Object { [string]$_.id -ceq $id })[0]
        if (-not $case) { $problems.Add("用例表里没有 $id"); continue }
        $where = "用例 $id"
        $suiteCase = $Suite.cases[[string]$case.suite_case]
        $legSpecs = @($suiteCase.legs | ForEach-Object { [string]$_ })
        $db = [int]($legSpecs[0] -replace '^[^@]+@', '')
        $manual = (Test-WebCaseKey $case 'mode') -and [string]$case.mode -ceq 'manual'
        # 后端跟上之后再等多久才点「取最新」（这段时间不碰页面，行的采样照常）。不写就不带，runner 用它自己的缺省（5 秒）
        $holdMs = if (Test-WebCaseKey $case 'hold_before_click_s') { [int][math]::Round([double]$case.hold_before_click_s * 1000) } else { $null }
        $apply = $case.apply
        $loadNames = @(if (Test-WebCaseKey $case 'load') { Get-WebCaseList $case.load } else { Get-WebCaseList $defaults.load })
        $expandNames = @(if (Test-WebCaseKey $case 'expand') { Get-WebCaseList $case.expand } else { Get-WebCaseList $defaults.expand })
        $reloadNames = @(Get-WebCaseList $apply.reload)
        $withdrawnNames = @(if (Test-WebCaseKey $apply 'withdrawn') { Get-WebCaseList $apply.withdrawn })
        $truthNames = @(Get-WebCaseList $apply.e3d_truth)
        $thenLoadNames = @(if (Test-WebCaseKey $apply 'then_load') { Get-WebCaseList $apply.then_load })
        $compare = @{}
        foreach ($key in $defaultCompare.Keys) { $compare[$key] = $defaultCompare[$key] }
        if (Test-WebCaseKey $case 'truth_compare') { foreach ($p in $case.truth_compare.PSObject.Properties) { $compare[$p.Name] = [string]$p.Value } }

        # 名字 → 节点（每条用例自己解一遍，问题记在这条用例名下）
        $found = @{}
        foreach ($name in @($loadNames + $expandNames + $thenLoadNames | Select-Object -Unique)) { $found[$name] = & $nodeOf $name $where }
        $refOf = { param([string]$name) if ($found[$name]) { [string]$found[$name].refno } else { $null } }
        $refs = { param([string[]]$names) foreach ($name in $names) { $r = & $refOf $name; if ($r) { $r } } }

        $roots = @(foreach ($name in $loadNames) { if ($found[$name]) { [ordered]@{ refno = [string]$found[$name].refno; dbnum = [int]$found[$name].dbnum; name = $name } } })

        # E3D 真值：导这条用例写的那个库的测试根（整个导，要比的节点和同库的对照节点都在里面）。不导就不判 W4。
        $exportName = $null
        if ($truthNames.Count) {
            $exportName = [string]$defaults.truth_export.PSObject.Properties["$db"].Value
            $start = $StartTruth["$db"]
            if (-not $start) { $problems.Add("${where}：库 $db 没有起点的 E3D 导出，比不了改动前后") }
            elseif ([string]$start.element -cne $exportName) { $problems.Add("${where}：库 $db 这条腿要导 $exportName，起点留的导出是 $($start.element)，前后两份不是同一个元素") }
            foreach ($name in $truthNames) {
                if ($found[$name] -and [int]$found[$name].dbnum -ne $db) { $problems.Add("${where}：e3d_truth 写的 $name 在库 $($found[$name].dbnum)，这条用例写的库是 $db") }
            }
        }
        $baseline = @(foreach ($name in $loadNames) { if ($found[$name] -and $compare.ContainsKey($name)) { [ordered]@{ root = [string]$found[$name].refno; mode = $compare[$name] } } })
        $groups = @(foreach ($name in $loadNames) { if ($exportName -and $found[$name] -and $compare.ContainsKey($name) -and [int]$found[$name].dbnum -eq $db) { [ordered]@{ root = [string]$found[$name].refno; mode = $compare[$name] } } })

        # 加装（apply.then_load）：apply 腿点完「取最新」之后，在同一个页面里再装上的节点，装上之后拿它们和这条腿的 E3D 导出比。
        # 要和这条用例写的是同一个库：导出的是这个库的测试根，别的库的节点不在里面
        $thenLoad = $null
        if ($thenLoadNames.Count) {
            foreach ($name in $thenLoadNames) {
                if ($found[$name] -and [int]$found[$name].dbnum -ne $db) { $problems.Add("${where}：apply.then_load 写的 $name 在库 $($found[$name].dbnum)，这条用例写的库是 $db") }
            }
            $thenRoots = @(foreach ($name in $thenLoadNames) { if ($found[$name]) { [ordered]@{ refno = [string]$found[$name].refno; dbnum = [int]$found[$name].dbnum; name = $name } } })
            $thenGroups = @(foreach ($name in $thenLoadNames) { if ($exportName -and $found[$name] -and $compare.ContainsKey($name)) { [ordered]@{ root = [string]$found[$name].refno; mode = $compare[$name] } } })
            $thenLoad = [ordered]@{ roots = $thenRoots; truth = [ordered]@{ groups = $thenGroups } }
        }

        # 受影响的根 = 名下的模型该变的 + 该没了的；其余装着的都是对照
        $affectedNames = @($reloadNames + $withdrawnNames | Select-Object -Unique)
        $affected = [ordered]@{}
        foreach ($name in $affectedNames) {
            $r = & $refOf $name
            if (-not $r) { continue }
            # 手动路径：存盘之后行上该出的是「更新」（标记和按钮都要对上）；自动路径只看标记
            $affected[$r] = if ($manual) { [ordered]@{ nodeStatus = $manualFirst; action = @('update') } } else { [ordered]@{ nodeStatus = $signal } }
        }
        # 手动路径：点哪个库的「更新」、点哪一行上的、后端追上之后受影响的行上该出什么（「重载」）。「更新」是按库点的，一条腿只点一次：
        # 受影响的节点要都在同一个库里，点的是其中第一个的行
        $manualLeg = $null
        if ($manual) {
            $affectedNodes = @(foreach ($name in $affectedNames) { if ($found[$name]) { $found[$name] } })
            $affectedDbs = @($affectedNodes | ForEach-Object { [int]$_.dbnum } | Select-Object -Unique)
            if (-not $manualFirst.Count -or -not $manualThen.Count) { $problems.Add("${where}：手动路径要用 defaults.signal.manual 的两段标记（first、then），表里没写") }
            elseif (-not $affectedNodes.Count) { $problems.Add("${where}：手动路径没有受影响的节点，没有哪一行会出「更新」") }
            elseif ($affectedDbs.Count -ne 1) { $problems.Add("${where}：手动路径受影响的节点分在库 $($affectedDbs -join '、')：「更新」是按库点的，一条腿只点一次") }
            else {
                $manualLeg = [ordered]@{ dbnum = [int]$affectedDbs[0]; row = [string]$affectedNodes[0].refno; then = [ordered]@{ nodeStatus = $manualThen; action = @('reload') } }
            }
        }
        # 还原腿受影响的根：和 apply 同一批；加装过的节点这时装着、名下有 apply 搬过来的模型，还原要把它搬走，所以它们的行上也该出信号
        $restoreAffected = $affected
        if ($thenLoadNames.Count) {
            $restoreAffected = [ordered]@{}
            foreach ($key in $affected.Keys) { $restoreAffected[$key] = $affected[$key] }
            foreach ($name in $thenLoadNames) { $r = & $refOf $name; if ($r) { $restoreAffected[$r] = [ordered]@{ nodeStatus = $signal } } }
        }
        $others = @(& $refs @($loadNames | Where-Object { $affectedNames -cnotcontains $_ }))
        $judge = [Collections.Generic.List[string]]::new()
        foreach ($w in 'W1', 'W2', 'W3') { $judge.Add($w) }
        if ($exportName) { $judge.Add('W4') }
        foreach ($w in 'W5', 'W6') { $judge.Add($w) }

        # 用例表写明的改动（X）。现在会核对的：树不变、哪些根名下的模型变了 / 没了、平移了多少。其余写进 notes。
        $skipped = [Collections.Generic.List[string]]::new()
        $stated = [ordered]@{}
        if ($apply.tree -is [string] -and $apply.tree -ceq 'unchanged') { $stated.tree = 'unchanged' }
        else { $skipped.Add('树的变化（新增 / 删除 / 改名 / 换上级）：X 还不会拿表里写的名字去对，这一项由 W2（回执 = 后端前后的差）判') }
        $stated.reload = @(& $refs $reloadNames)
        if ($withdrawnNames.Count) { $stated.withdrawn = @(& $refs $withdrawnNames) }
        $moves = @()
        if (Test-WebCaseKey $apply 'geometry') {
            $kind = [string]$apply.geometry.kind
            if ($kind -ceq 'translate') {
                $moveNames = @(if (Test-WebCaseKey $apply.geometry 'roots') { Get-WebCaseList $apply.geometry.roots } else { $reloadNames })
                $by = @($apply.geometry.by_mm)
                $moves = @(foreach ($name in $moveNames) { $r = & $refOf $name; if ($r) { [ordered]@{ root = $r; byMm = $by } } })
            }
            elseif ($kind -cne 'none') { $skipped.Add("几何的改动（$kind）：X 只会核对平移，这一种由 W3（场景 = 后端）、W4（场景 = E3D）判") }
        }
        if ($moves.Count) { $stated.moves = $moves }

        # 还原腿：树不变的照样不变；平移反过来；重载的根和 apply 同一批。apply 让谁名下的模型没了时不写：还原是「从无到有」，
        # D3（K20、K21）量到页面既不重载也不新装（产品的毛病，记在计划文档 D3 一节），这种腿由 W2、W3、W4、W7 判；产品定了做法 X 再跟
        $restoreStated = [ordered]@{}
        if ($stated.Contains('tree')) { $restoreStated.tree = 'unchanged' }
        if (-not $withdrawnNames.Count) { $restoreStated.reload = $stated.reload }
        else { $skipped.Add('还原腿哪些根名下的模型该变：apply 让模型没了的用例，还原是「从无到有」，X 暂不对这一项') }
        if ($moves.Count) {
            $restoreStated.moves = @(foreach ($move in $moves) { [ordered]@{ root = $move.root; byMm = @($move.byMm | ForEach-Object { if ($_ -eq 0) { 0 } else { -1 * $_ } }) } })
        }

        $restoreKey = [string]$case.restore
        $restoreMode = [string]$script:WebCaseRestoreModes[$restoreKey]
        $legs = [Collections.Generic.List[object]]::new()
        foreach ($which in 'apply', 'restore') {
            $spec = if ($which -ceq 'apply') { $legSpecs[0] } else { $legSpecs[1] }
            $leg = [ordered]@{
                id      = $which
                title   = "$spec$(if ($exportName) { "；同一批里只读导出 $exportName" })"
                command = @('pwsh', '-NoProfile', '-File', $LegScript, '-Copy', $Copy, '-Label', "$id-$which", '-Steps', $(if ($exportName) { "$spec,export:$exportName" } else { $spec }),
                    '-ResultFile', '{{RESULT}}', '-LocalConfig', $LocalConfig)
                judge   = $judge.ToArray()
            }
            # 规格：apply 腿判 W1–W6，restore 腿判 W7 和 W6。还原腿也是一次真的改动，W1–W5 照判（多判不花 E3D 会话），报告里标明哪些是规格要求的
            if ($which -ceq 'apply') { $leg.required = $judge.ToArray() }
            else { $leg.required = @('W7', 'W6'); $leg.restoreOf = 'apply'; $leg.restoreMode = $restoreMode }
            $leg.affected = if ($which -ceq 'apply') { $affected } else { $restoreAffected }
            $leg.unaffected = $others
            $leg.controls = $others
            if ($null -ne $holdMs) { $leg.settleMs = $holdMs }
            if ($manualLeg) { $leg.manual = $manualLeg }
            if ($exportName) { $leg.truth = [ordered]@{ groups = $groups } }
            if ($which -ceq 'apply' -and $thenLoad) { $leg.thenLoad = $thenLoad }
            $legStated = if ($which -ceq 'apply') { $stated } else { $restoreStated }
            if ($legStated.Count) { $leg.stated = $legStated }
            $legs.Add($leg)
        }
        if ($skipped.Count) { $notes[$id] = $skipped.ToArray() }
        # 页面 case-runner.mjs 从用例对象读这两项，不从腿上读。没写就不放进对象，别的用例的键和原来一样。
        $caseOut = [ordered]@{
            id            = $id
            title         = [string]$case.title
            suiteCase     = [string]$case.suite_case
            expand        = @(& $refs $expandNames)
            roots         = $roots
            baselineTruth = $baseline
        }
        if ((Test-WebCaseKey $case 'zero_signal') -and $case.zero_signal -is [pscustomobject]) {
            $zeroOut = [ordered]@{}
            foreach ($p in $case.zero_signal.PSObject.Properties) { $zeroOut[$p.Name] = $p.Value }
            $caseOut.zero_signal = $zeroOut
            # 与 judge.mjs 的 === 'strict' 对齐（大小写敏感）。strict 额外拿掉 KG3；这里把同一条禁令写成 disallowGaps。
            if ([string]$case.zero_signal.w5 -ceq 'strict') { $caseOut.disallowGaps = @('KG3') }
        }
        $caseOut.legs = $legs.ToArray()
        $casesOut.Add($caseOut)
    }
    $startTruthOut = [ordered]@{}
    foreach ($key in $StartTruth.Keys) { $startTruthOut[$key] = [string]$StartTruth[$key].file }
    $ignore = @(if (Test-WebCaseKey $defaults 'ignore_errors') { foreach ($rule in @(Get-WebCaseList $defaults.ignore_errors)) { [ordered]@{ pattern = [string]$rule.pattern; reason = [string]$rule.reason } } })
    $config = [ordered]@{
        what         = $What
        page         = $PageOrigin
        backend      = $BackendOrigin
        project      = $Project
        sceneToMm    = $defaults.scene_to_mm
        browser      = [ordered]@{ channel = $BrowserChannel }
        startTruth   = $startTruthOut
        ignoreErrors = $ignore
        cases        = $casesOut.ToArray()
    }
    return [pscustomobject]@{ config = $config; problems = $problems.ToArray(); notes = $notes }
}

function Test-WebRunZeroSignal {
    <#
        编译出的运行配置有没有把同库零信号交给页面 runner。
        页面 case-runner.mjs 从用例对象读 zero_signal（也认 zeroSignal）和 disallowGaps。
        judge.mjs 在 zero_signal.w5 === 'strict' 或 disallowGaps 含 KG3 时，判定 W2/W5 之前从生效的已知缺口里拿掉 KG3。
        表里写了 zero_signal 的用例必须原样出现在运行配置里；w5 是 strict 时还必须有 disallowGaps: ["KG3"]。
        没写的用例这两项都不得出现。回问题清单 { code； where； text }。空清单 = 过了。

        -Config 是运行配置按 Invoke-SuiteWeb 的写法转成 JSON 再读回来的那份（页面 runner 读的就是这份）；-Doc 是原来的用例表。
    #>
    param([Parameter(Mandatory)]$Config, [Parameter(Mandatory)]$Doc)
    $problems = [Collections.Generic.List[object]]::new()
    $add = { param([string]$code, [string]$where, [string]$text) $problems.Add([pscustomobject]@{ code = $code; where = $where; text = $text }) }
    $sourceOf = @{}
    foreach ($case in @(if (Test-WebCaseKey $Doc 'cases') { Get-WebCaseList $Doc.cases })) {
        if (Test-WebCaseKey $case 'id') { $sourceOf[[string]$case.id] = $case }
    }
    $compiledCases = @(if ($Config -and (Test-WebCaseKey $Config 'cases')) { Get-WebCaseList $Config.cases })
    $seen = @{}
    foreach ($compiled in $compiledCases) {
        $id = if ($compiled -and (Test-WebCaseKey $compiled 'id')) { [string]$compiled.id } else { '' }
        if (-not $id) { & $add 'run-zero-missing' '运行配置' '有一条用例没写 id'; continue }
        $seen[$id] = $true
        $where = "用例 $id"
        $source = if ($sourceOf.ContainsKey($id)) { $sourceOf[$id] } else { $null }
        $sourceZero = $null
        if ($source -and (Test-WebCaseKey $source 'zero_signal') -and $source.zero_signal -is [pscustomobject]) { $sourceZero = $source.zero_signal }
        $strict = $sourceZero -and (Test-WebCaseKey $sourceZero 'w5') -and [string]$sourceZero.w5 -ceq 'strict'
        $hasZero = Test-WebCaseKey $compiled 'zero_signal'
        $hasBan = Test-WebCaseKey $compiled 'disallowGaps'
        if ($sourceZero) {
            if (-not $hasZero) {
                & $add 'run-zero-missing' $where '运行配置没把 zero_signal 抄进去（页面 case-runner.mjs 从用例对象读这项）'
            }
            else {
                $got = $compiled.zero_signal
                foreach ($p in $sourceZero.PSObject.Properties) {
                    $have = if ($got -is [pscustomobject] -and (Test-WebCaseKey $got $p.Name)) { [string]$got.($p.Name) } else { '' }
                    if ($have -cne [string]$p.Value) {
                        & $add 'run-zero-shape' $where "zero_signal.$($p.Name) 应是 $($p.Value)，编译结果是 $(if ($have) { $have } else { '（没有）' })"
                    }
                }
            }
        }
        elseif ($hasZero) {
            & $add 'run-zero-leak' $where '表里没写 zero_signal，运行配置却带上了'
        }
        if ($strict) {
            # 点号、以及 if 语句的输出，都会把只有一项的数组拆成那一项。直接赋属性原值，才能确认写成的是数组 ["KG3"]。
            $banProp = $compiled.PSObject.Properties['disallowGaps']
            $ban = $null
            if ($null -ne $banProp) { $ban = $banProp.Value }
            $isList = $null -ne $ban -and ($ban -is [System.Array] -or ($ban -is [System.Collections.IList] -and $ban -isnot [string]))
            $items = [Collections.Generic.List[object]]::new()
            if ($isList) { foreach ($item in $ban) { $items.Add($item) } }
            if (-not $isList -or $items.Count -ne 1 -or [string]$items[0] -cne 'KG3') {
                $saw = if (-not $hasBan) { '（没有）' } elseif (-not $isList) { [string]$ban } else { ($items -join '、') }
                & $add 'run-disallow-missing' $where "zero_signal.w5 是 strict，运行配置的 disallowGaps 应是 [KG3]，实际是 $saw"
            }
        }
        elseif ($hasBan) {
            & $add 'run-zero-leak' $where '这条用例不是 zero_signal.w5 = strict，运行配置不该带 disallowGaps'
        }
    }
    foreach ($id in @($sourceOf.Keys)) {
        if ($seen.ContainsKey($id)) { continue }
        $source = $sourceOf[$id]
        if ((Test-WebCaseKey $source 'zero_signal') -and $source.zero_signal -is [pscustomobject]) {
            & $add 'run-zero-missing' "用例 $id" '表里写了 zero_signal，运行配置里没有这条用例'
        }
    }
    return $problems.ToArray()
}
