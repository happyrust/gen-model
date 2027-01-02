<#
出一个离线安装包：把已经编好的各个部件收进一个目录，写版本清单，压成 zip。

这个脚本只做「拷贝 + 清单 + 压缩」：不编译任何东西，不起任何服务，不改任何源目录。
各部件在哪、是哪个提交编的，写在一份说明文件里（-Spec，JSON）；样子见 package\release-spec.example.json。
口令类的东西它不显示、不写进清单：后端的配置模板拷进包之后，点了名的账号口令键（缺省是 MySQL、布置平台库
那两对）清成空串，别的行逐字节不动；清完再查一遍，名字像口令 / 令牌的键还带着值就不出包。全程只说键名。

用法（要 PowerShell 7；Windows PowerShell 5.1 也能跑，只是清单的 JSON 排版难看些）：
  pwsh -NoProfile -File New-StackRelease.ps1 -Spec <release-spec.json>
  pwsh -NoProfile -File New-StackRelease.ps1 -Spec <release-spec.json> -NoZip     只摆目录、写清单，不压缩
  pwsh -NoProfile -File New-StackRelease.ps1 -Spec <release-spec.json> -Variant HH
  显式选择 HD / HH 时，从 variants 选择一整套来源，核对本地 origin 分支引用和实际二进制。

包里的布局（解压出来就是运行目录，配置里的相对路径都按它写）：
  stack.ps1  stack.cmd  stack.default.toml  stack.example.toml
      包里不带 stack.toml：那是用户自己的配置，第一次「开始」时入口照 stack.default.toml 生成；
      这样换新一版、解压覆盖时不会把用户改过的配置盖掉。
  开始.cmd / start.cmd   停止.cmd / stop.cmd   状态.cmd / status.cmd
  安装和测试说明.md / README.txt   release.json
  （可选，配了 sources.deploy_dash_exe / deploy_agent_exe 时）：
    deploy-dash.exe  deploy-dash-agent.exe  VC++ 运行时的 DLL（随工具目录提供；缺省在包根目录，可用 deploy_tools_dir 调整）
  bin\        surreal.exe  aios-database.exe  rs-server.exe  VC++ 运行时的 DLL   nginx\nginx.exe  nginx\conf\mime.types
              mosquitto\   （可选）异地协同的 broker：mosquitto.exe、mosquitto_passwd.exe、配套 DLL 和许可证
  config\     DbOption.factory.toml（后端配置的模板）
  resource\   后端的 resource（surreal\*.surql 与 PBS 的两张配置表）     schema\   E3D 库结构定义     web\   plant-ui 网页版     www\   plant3d-web 的构建产物
  rs-server\  resource\  assets\（rs-server 的运行文件；入口起它之前拷进它的运行目录）
              web\pkg\  web\virtual-hole\（它在根路径上提供的 plant-ui 网页包；rs_server_plant_ui: false 时不带）
  redist\     VC++ 运行时的安装程序（备用）
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Spec,
    [string]$Stage = '',
    [string]$OutDir = '',
    [switch]$NoZip,
    [switch]$Force,
    [Alias('ProjectVariant')][ValidateSet('HD', 'HH')][string]$Variant
)

$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$utf8NoBom = New-Object System.Text.UTF8Encoding -ArgumentList $false
$utf8Bom = New-Object System.Text.UTF8Encoding -ArgumentList $true
$ascii = New-Object System.Text.ASCIIEncoding
$stageMarker = '.stack-release-stage'

function Fail([string]$Message) { Write-Host "✗ $Message" -ForegroundColor Red; exit 2 }
function Step([string]$Message) { Write-Host $Message }
function Opt($Object, [string]$Name, $Default = $null) {
    if ($null -eq $Object) { return $Default }
    if ($Object -is [System.Collections.IDictionary]) {
        if ($Object.Contains($Name) -and $null -ne $Object[$Name]) { return $Object[$Name] }
        return $Default
    }
    if ($null -ne $Object.PSObject.Properties[$Name] -and $null -ne $Object.$Name) { return $Object.$Name }
    return $Default
}
function New-Folder([string]$Path) { [void][System.IO.Directory]::CreateDirectory($Path) }

# ───────────── 读说明文件 ─────────────
$specPath = [System.IO.Path]::GetFullPath($Spec)
if (-not (Test-Path -LiteralPath $specPath -PathType Leaf)) { Fail "找不到说明文件：$specPath" }
$s = [System.IO.File]::ReadAllText($specPath, [System.Text.Encoding]::UTF8) | ConvertFrom-Json
$name = [string](Opt $s 'package_name' '')
if ($name -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]+$') { Fail "说明文件里的 package_name 只能用字母、数字、点、横线、下划线，现在是「$name」" }
$src = Opt $s 'sources'
if ($null -eq $src) { Fail '说明文件里没有 sources 这一节' }
$variants = Opt $s 'variants'
if (-not $Variant -and (Opt $s 'project_variant')) { $Variant = [string]$s.project_variant }
if ($variants -and -not $Variant) { Fail '说明文件包含 variants，请用 -Variant HD 或 -Variant HH 选择项目类型' }
$selected = $null
if ($Variant) {
    if ($Variant -notin @('HD', 'HH')) { Fail 'project_variant 只接受 HD 或 HH' }
    $Variant = $Variant.ToLowerInvariant()
    $selected = Opt $variants $Variant
    if (-not $selected) { Fail "说明文件缺少 variants.$Variant，不能回退到其他项目的程序" }
    if (!$name.EndsWith("-$Variant-win64", [StringComparison]::OrdinalIgnoreCase)) {
        $name += "-$Variant"
    }
}
$stage = $Stage
if (-not $stage) { $stage = [string](Opt $s 'stage_dir' '') }
if (-not $stage) { Fail '没说包摆在哪：给 -Stage，或在说明文件里写 stage_dir' }
$stage = [System.IO.Path]::GetFullPath($stage)
if ($Variant) { $stage = Join-Path $stage $Variant }
$outDir = $OutDir
if (-not $outDir) { $outDir = [string](Opt $s 'out_dir' '') }
if (-not $NoZip -and -not $outDir) { Fail '没说 zip 放哪：给 -OutDir，或在说明文件里写 out_dir（只摆目录不压缩就加 -NoZip）' }

function Get-Source([string]$Key, [switch]$Optional) {
    $group = $src
    if ($selected -and $Key -in @('backend_exe','backend_pdb','rs_server_exe','rs_server_resource','rs_server_assets')) {
        $group = $selected
    }
    $value = [string](Opt $group $Key '')
    if (-not $value) { if ($Optional) { return '' }; Fail "说明文件的 sources 里缺 $Key" }
    if (-not (Test-Path -LiteralPath $value)) { Fail "sources.$Key 指的东西不存在：$value" }
    return (Resolve-Path -LiteralPath $value).Path
}

function Get-ExeVersionString([string]$ExePath, [string]$Fallback = '') {
    if ($ExePath -and (Test-Path -LiteralPath $ExePath -PathType Leaf)) {
        try {
            $vi = (Get-Item -LiteralPath $ExePath).VersionInfo
            foreach ($cand in @($vi.ProductVersion, $vi.FileVersion)) {
                $t = "$cand".Trim()
                if ($t) { return $t }
            }
        } catch { }
    }
    return $Fallback
}

# 旧说明文件仍按原样收集预编译的部件。选择项目类型后，先验证再触碰已有目录。
if ($selected) {
    . (Join-Path $here 'Test-StackVariant.ps1')
    $identity = Get-StackVariantIdentity $Variant $selected
    Step "项目 $Variant，rs-server $($identity.rs.branch) @ $($identity.rs.commit)"
}

# ───────────── 摆包的目录：只动自己建的 ─────────────
if (Test-Path -LiteralPath $stage) {
    if (-not (Test-Path -LiteralPath (Join-Path $stage $stageMarker))) { Fail "$stage 已经在，而且不是这个脚本建的（里面没有 $stageMarker），不动它。换一个目录，或先自己清掉" }
    Remove-Item -LiteralPath $stage -Recurse -Force
}
New-Folder $stage
[System.IO.File]::WriteAllText((Join-Path $stage $stageMarker), "New-StackRelease.ps1 摆包用的目录。$((Get-Date).ToString('yyyy-MM-dd HH:mm:ss'))", $utf8NoBom)
Step "摆包：$stage"

function Copy-One([string]$From, [string]$Rel) {
    if (-not (Test-Path -LiteralPath $From -PathType Leaf)) { Fail "找不到文件：$From" }
    $to = Join-Path $stage $Rel
    New-Folder (Split-Path -Parent $to)
    [System.IO.File]::Copy($From, $to, $true)
}
function Copy-Tree([string]$From, [string]$Rel, [string[]]$Exclude = @()) {
    if (-not (Test-Path -LiteralPath $From -PathType Container)) { Fail "找不到目录：$From" }
    $root = $From.TrimEnd('\')
    $count = 0
    foreach ($file in @(Get-ChildItem -LiteralPath $root -Recurse -File -Force)) {
        $relative = $file.FullName.Substring($root.Length + 1)
        $skip = $false
        foreach ($pattern in $Exclude) { if ($relative -like $pattern) { $skip = $true; break } }
        if ($skip) { continue }
        $to = Join-Path (Join-Path $stage $Rel) $relative
        New-Folder (Split-Path -Parent $to)
        [System.IO.File]::Copy($file.FullName, $to, $true)
        $count += 1
    }
    return $count
}
# 文本文件：统一成 CRLF（老一点的记事本不认只有 LF 的换行）。
function Write-Text([string]$Rel, [string]$Text, $Encoding) {
    $to = Join-Path $stage $Rel
    New-Folder (Split-Path -Parent $to)
    [System.IO.File]::WriteAllText($to, ($Text -replace "`r?`n", "`r`n"), $Encoding)
}
function Read-Text([string]$Path) { return [System.IO.File]::ReadAllText($Path, [System.Text.Encoding]::UTF8) }
# 文件里有没有这段 ASCII 字样。按字节找、一块一块读（wasm 包有 90 多 MB，不整个读进内存）；跨在两块之间的也找得到。
# stack.ps1 里有同名的一份（两个脚本各自独立运行），改的时候两边一起改。
function Test-FileHasAscii([string]$Path, [string]$Text) {
    $latin1 = [System.Text.Encoding]::GetEncoding(28591)
    $keep = [Math]::Max(0, $Text.Length - 1)
    $buffer = New-Object byte[] (4MB)
    $carry = ''
    $stream = [System.IO.File]::OpenRead($Path)
    try {
        while (($read = $stream.Read($buffer, 0, $buffer.Length)) -gt 0) {
            $chunk = $carry + $latin1.GetString($buffer, 0, $read)
            if ($chunk.IndexOf($Text, [System.StringComparison]::Ordinal) -ge 0) { return $true }
            if ($chunk.Length -gt $keep) { $carry = $chunk.Substring($chunk.Length - $keep) } else { $carry = $chunk }
        }
    } finally { $stream.Dispose() }
    return $false
}

# ───────────── 程序 ─────────────
Copy-One (Get-Source 'database_exe') 'bin\surreal.exe'
$backendExe = Get-Source 'backend_exe'
Copy-One $backendExe 'bin\aios-database.exe'
# 无人值守导出只带启动器；独立项目、凭据和可写的 Design 测试工具不进监控包。
foreach ($rvmScriptName in 'run_ams_c_entrymacro.bat', 'launch_detached.ps1') {
    $launcher = Join-Path $PSScriptRoot "..\e3d\$rvmScriptName"
    if (-not (Test-Path -LiteralPath $launcher -PathType Leaf) -or (Get-Item -LiteralPath $launcher).Length -eq 0) {
        Fail "缺少增量校核启动脚本：$rvmScriptName"
    }
    Copy-One $launcher "bin\scripts\e3d\$rvmScriptName"
}
$historyRuntime = $null
if ($Variant -eq 'hd' -and (Opt $s 'channel' '') -eq 'release' -and !$env:AIOS_HISTORY_RUNTIME_INPUT) {
    Fail 'HD 正式完整包必须配置 AIOS_HISTORY_RUNTIME_INPUT'
}
if ($env:AIOS_HISTORY_RUNTIME_INPUT) {
    $stageTool = Join-Path $PSScriptRoot '../history_archive/stage_runtime.py'
    $stageResult = & python -B $stageTool --platform windows-x64 --source $env:AIOS_HISTORY_RUNTIME_INPUT --package-bin (Join-Path $stage 'bin') --json
    if ($LASTEXITCODE -ne 0) { throw "DuckLake runtime validation failed" }
    $historyRuntime = $stageResult | ConvertFrom-Json
    if (!$historyRuntime.version -or $historyRuntime.platform -ne 'windows-x64') { Fail 'DuckLake 运行库清单无效' }
}

if ([bool](Opt $s 'include_backend_pdb' $true)) {
    $backendPdb = Get-Source 'backend_pdb' -Optional
    if (-not $backendPdb) {
        $backendDir = Split-Path -Parent $backendExe
        foreach ($pdbName in @('aios_database.pdb', 'aios-database.pdb')) {
            $cand = Join-Path $backendDir $pdbName
            if (Test-Path -LiteralPath $cand -PathType Leaf) {
                $backendPdb = $cand
                break
            }
        }
    }
    if ($backendPdb) {
        Copy-One $backendPdb 'bin\aios_database.pdb'
        Step ("  后端调试符号：bin\aios_database.pdb（{0:N1} MB）" -f ((Get-Item -LiteralPath $backendPdb).Length / 1MB))
    } else {
        Write-Warning "未找到后端调试符号（$(Split-Path -Parent $backendExe)\aios_database.pdb）：崩溃堆栈将无法本地解析行号（可在说明文件设 include_backend_pdb: false 关闭提示）"
    }
}
$rsExe = Get-Source 'rs_server_exe' -Optional
if ($rsExe) { Copy-One $rsExe 'bin\rs-server.exe' }
Copy-One (Get-Source 'nginx_exe') 'bin\nginx\nginx.exe'
Copy-One (Get-Source 'nginx_mime_types') 'bin\nginx\conf\mime.types'

# 异地协同的 broker（可选）。sources.mosquitto_dir 没写、或目录不在、或里面没有 mosquitto.exe：只警告，包里不带，出包不失败。
$mosquittoCopied = $false
$mosquittoExe = ''
$mosquittoVersion = ''
$mosqSrc = [string](Opt $src 'mosquitto_dir' '')
if (-not $mosqSrc) {
    Write-Warning 'sources.mosquitto_dir 没写：包里不带 bin\mosquitto（这台机器就不能当异地协同的 broker）'
} elseif (-not (Test-Path -LiteralPath $mosqSrc -PathType Container)) {
    Write-Warning "sources.mosquitto_dir 指的目录不在，跳过 bin\mosquitto：$mosqSrc"
} else {
    $mosqSrc = (Resolve-Path -LiteralPath $mosqSrc).Path
    $mosquittoExe = Join-Path $mosqSrc 'mosquitto.exe'
    if (-not (Test-Path -LiteralPath $mosquittoExe -PathType Leaf)) {
        Write-Warning "sources.mosquitto_dir 里没有 mosquitto.exe，跳过 bin\mosquitto：$mosqSrc"
        $mosquittoExe = ''
    } else {
        $dst = Join-Path $stage 'bin\mosquitto'
        New-Folder $dst
        $n = 0
        foreach ($file in @(Get-ChildItem -LiteralPath $mosqSrc -File -Force)) {
            if ($file.Name -ieq 'Uninstall.exe') { continue }
            $keep = $file.Extension -in @('.exe', '.dll') -or $file.Name -in @('epl-v20', 'edl-v10', 'NOTICE.md', 'LICENSE', 'LICENSE.txt', 'README.md', 'ChangeLog.txt', 'SECURITY.md')
            if (-not $keep) { continue }
            [System.IO.File]::Copy($file.FullName, (Join-Path $dst $file.Name), $true)
            $n += 1
        }
        if (-not (Test-Path -LiteralPath (Join-Path $dst 'mosquitto_passwd.exe') -PathType Leaf)) {
            Write-Warning 'bin\mosquitto 里没有 mosquitto_passwd.exe：代理建不了账号'
        }
        $mosquittoCopied = $true
        $mosquittoVersion = Get-ExeVersionString (Join-Path $dst 'mosquitto.exe') '2.1.2'
        Step "  mosquitto $mosquittoVersion ：$n 个文件 → bin\mosquitto（EPL-2.0 / BSD-3）"
    }
}

# 部署工具（可选，向后兼容）：deploy-dash.exe 与 deploy-dash-agent.exe
$deployDashExe = Get-Source 'deploy_dash_exe' -Optional
$deployAgentExe = Get-Source 'deploy_agent_exe' -Optional
$deployToolsDir = ([string](Opt $s 'deploy_tools_dir' '')).Trim().TrimStart('/', '\').TrimEnd('/', '\').Replace('/', '\')
if ($deployToolsDir -and ($deployToolsDir -match '(^|[\\/])\.\.([\\/]|$)' -or $deployToolsDir -match ':')) {
    Fail "deploy_tools_dir 只能写包内相对子目录（或留空放根目录），现在是「$deployToolsDir」"
}
function Get-ToolRel([string]$FileName) {
    if ($deployToolsDir) { return "$deployToolsDir\$FileName" }
    return $FileName
}
$deployDashRel = ''
$deployAgentRel = ''
if ($deployDashExe) {
    $deployDashRel = Get-ToolRel 'deploy-dash.exe'
    Copy-One $deployDashExe $deployDashRel
}
if ($deployAgentExe) {
    $deployAgentRel = Get-ToolRel 'deploy-dash-agent.exe'
    Copy-One $deployAgentExe $deployAgentRel
}
if ($deployDashRel -or $deployAgentRel) {
    $pickedTools = @($deployDashRel, $deployAgentRel) | Where-Object { $_ } | ForEach-Object { $_.Replace('\', '/') }
    Step "  部署工具：$($pickedTools -join '、')"
    # 让双击 deploy-dash.exe / deploy-dash-agent.exe 直接进入本解压目录的真实模式
    $relToRoot = if (-not $deployToolsDir) {
        '.'
    } else {
        $depth = ($deployToolsDir -split '[\\/]' | Where-Object { $_ }).Count
        (@('..') * $depth) -join '/'
    }
    $realTomlRel = Get-ToolRel 'deploy-dash.real.toml'
    $realTomlFull = Join-Path $stage $realTomlRel
    New-Folder (Split-Path -Parent $realTomlFull)
    [System.IO.File]::WriteAllText($realTomlFull, "stack_root = `"$relToRoot`"`r`n", $utf8NoBom)
}

# VC++ 运行时：从打包机的 System32 拷到程序旁边（和 New-LocalRelease.ps1 同一份名单），目标机不用另装。
# 当打包了部署工具到根目录（或非 bin\ 子目录）时，也一并随工具目录提供 VC++ 运行时 DLL（可通过 copy_vc_runtime_to_tools_dir 关掉）。
$vcNames = 'concrt140.dll', 'msvcp140.dll', 'msvcp140_1.dll', 'msvcp140_2.dll', 'msvcp140_atomic_wait.dll', 'msvcp140_codecvt_ids.dll', 'vcruntime140.dll', 'vcruntime140_1.dll', 'vcruntime140_threads.dll'
$vcToToolsRaw = Opt $s 'copy_vc_runtime_to_tools_dir' $null
if ($null -eq $vcToToolsRaw) { $vcToToolsRaw = Opt $s 'copy_vc_runtime_to_root' $null }
$hasDeployTools = [bool]($deployDashExe -or $deployAgentExe)
$copyVcToTools = $hasDeployTools -and ($deployToolsDir -ine 'bin') -and ($(if ($null -ne $vcToToolsRaw) { [bool]$vcToToolsRaw } else { $true }))
$toolVcDlls = @()
$vcVersion = ''
$vcSource = Get-Source 'vc_runtime_dir' -Optional
if (-not $vcSource) { $vcSource = Join-Path $env:SystemRoot 'System32' }
foreach ($dll in $vcNames) {
    $from = Join-Path $vcSource $dll
    if (-not (Test-Path -LiteralPath $from)) { Fail "这台打包机上没有 $from。先装 VC++ 2015–2022 运行时（x64）再打包" }
    Copy-One $from "bin\$dll"
    if ($copyVcToTools) {
        $toolDllRel = Get-ToolRel $dll
        Copy-One $from $toolDllRel
        $toolVcDlls += $toolDllRel.Replace('\', '/')
    }
    if (-not $vcVersion) { $vcVersion = [string](Get-Item -LiteralPath $from).VersionInfo.FileVersion }
}
$vcInstaller = Get-Source 'vc_redist_installer' -Optional
if ($vcInstaller) { Copy-One $vcInstaller 'redist\VC_redist.x64.exe' }

# ───────────── 后端要的文件 ─────────────
Copy-One (Get-Source 'backend_config_template') 'config\DbOption.factory.toml'

# 模板里点了名的账号口令键：清成空串。只动摆包目录里的副本，来源不动。
#   · 行留着、只把值换成 ""：后端解析配置时这几个键不能缺（缺了整份配置读不进来）。行尾的注释一并去掉（里面可能重复着值）。
#   · 只认顶层的键（第一个 [表头] 之前的）；别的行逐字节不动，换行符和 BOM 照旧。
#   · 全程只说键名：值不显示、不进清单。
# 缺省清的是 MySQL、布置平台库各自的「账号 + 口令」。依据：后端（gen-model）编出来的程序里没有 MySQL 这条路，这几个键
# 它只是读进来、从不使用；rs-server 用得到，但入口给它生成配置时本来就把这几项写成空的。2026-11-12 在沙箱里清与不清
# 各起过一遍，启动用时、日志、冒烟、按需生成、初始化都一样。
# 数据库（SurrealDB）那一对 v_user / v_password 入口起数据库时要读，留着。
$blankKeys = @(Opt $s 'backend_config_blank_keys' @('user', 'password', 'puhua_database_user', 'puhua_database_password'))
$keepKeys = @(Opt $s 'backend_config_keep_keys' @('v_user', 'v_password'))
foreach ($key in ($blankKeys + $keepKeys)) {
    if ("$key" -notmatch '^[A-Za-z0-9_\-]+$') { Fail "backend_config_blank_keys / backend_config_keep_keys 里只能写键名（字母、数字、下划线、横线），现在有一个「$key」" }
}
foreach ($key in $blankKeys) { if ($keepKeys -contains $key) { Fail "「$key」同时写在了 backend_config_blank_keys 和 backend_config_keep_keys 里：要清空还是要留，只能选一样" } }
$templatePath = Join-Path $stage 'config\DbOption.factory.toml'
$templateBytes = [System.IO.File]::ReadAllBytes($templatePath)
$templateHadBom = ($templateBytes.Length -ge 3 -and $templateBytes[0] -eq 0xEF -and $templateBytes[1] -eq 0xBB -and $templateBytes[2] -eq 0xBF)
$templateText = [System.IO.File]::ReadAllText($templatePath, [System.Text.Encoding]::UTF8)
$firstTable = [regex]::Match($templateText, '(?m)^[ \t]*\[')
$templateTop = $templateText
$templateRest = ''
if ($firstTable.Success) { $templateTop = $templateText.Substring(0, $firstTable.Index); $templateRest = $templateText.Substring($firstTable.Index) }
$emptyValue = '^(""|'''')[ \t]*(#.*)?$'
$blankLog = @()
foreach ($key in $blankKeys) {
    $hits = [regex]::Matches($templateTop, '(?m)^([ \t]*)' + [regex]::Escape($key) + '([ \t]*=[ \t]*)([^\r\n]*)')
    $hadValue = $false
    for ($i = $hits.Count - 1; $i -ge 0; $i--) {
        $m = $hits[$i]
        $old = $m.Groups[3].Value.Trim()
        if ($old.StartsWith('"""') -or $old.StartsWith("'''")) { Fail "后端配置模板里 $key 的值是多行字符串，这个脚本不会改这种写法。把它改成写在一行里的字符串再出包" }
        if ($old -notmatch $emptyValue) { $hadValue = $true }
        $templateTop = $templateTop.Substring(0, $m.Index) + $m.Groups[1].Value + $key + $m.Groups[2].Value + '""' + $templateTop.Substring($m.Index + $m.Length)
    }
    $blankLog += [ordered]@{ key = "$key"; lines = $hits.Count; had_value = $hadValue }
}
if ($blankKeys.Count -gt 0) {
    $templateEncoding = $utf8NoBom
    if ($templateHadBom) { $templateEncoding = $utf8Bom }
    [System.IO.File]::WriteAllText($templatePath, $templateTop + $templateRest, $templateEncoding)
}
# 清完再查一遍整份模板：名字像口令 / 令牌的键（顶层的和各节里的）还带着字符串值、又不在「留着」的名单里，就不出包。
$secretLike = '(?i)password|passwd|pwd|secret|token|ukey|api[_-]?key|private[_-]?key|credential'
$leftKeys = @()
$keptLog = @()
$table = ''
foreach ($line in (($templateTop + $templateRest) -split "`r?`n")) {
    $m = [regex]::Match($line, '^[ \t]*\[[ \t]*([A-Za-z0-9_\-\.]+)[ \t]*\]')
    if ($m.Success) { $table = $m.Groups[1].Value; continue }
    $m = [regex]::Match($line, '^[ \t]*([A-Za-z0-9_\-]+)[ \t]*=[ \t]*(.*)$')
    if (-not $m.Success) { continue }
    $keyName = $m.Groups[1].Value
    $value = $m.Groups[2].Value.Trim()
    $isString = ($value.StartsWith('"') -or $value.StartsWith("'"))
    $hasValue = ($isString -and $value -notmatch $emptyValue)
    $shown = $keyName
    if ($table) { $shown = "[$table] $keyName" }
    if (-not $table -and $keepKeys -contains $keyName) { if ($hasValue) { $keptLog += $keyName }; continue }
    if ($hasValue -and $keyName -match $secretLike) { $leftKeys += $shown }
}
if ($leftKeys.Count -gt 0) {
    Fail "后端配置模板里这些口令 / 令牌类的键还带着值：$($leftKeys -join '、')。包里不该带口令：要出包时清空的，加进说明文件的 backend_config_blank_keys；确实要带着的，加进 backend_config_keep_keys。（这里只列键名，值没有显示。）"
}
$blankedNames = @($blankLog | Where-Object { $_.lines -gt 0 } | ForEach-Object { $_.key })
$absentNames = @($blankLog | Where-Object { $_.lines -eq 0 } | ForEach-Object { $_.key })
Step "  后端配置模板：清空了 $($blankedNames.Count) 个键的值（$($blankedNames -join '、')）$(if ($absentNames.Count -gt 0) { '；模板里没有的：' + ($absentNames -join '、') })；留着的账号口令键：$(if ($keptLog.Count -gt 0) { $keptLog -join '、' } else { '没有' })"
# 后端的 resource 里只带数据库函数脚本（和以前的发布包一样）；入口起后端之前把它们拷进后端的工作目录。
# SurrealQL 权威脚本已统一收口至 vendor\old-aios-core\resource\surreal；优先读 backend_resource\surreal，缺失时回退到兄弟 vendor\old-aios-core。
$backendRes = Get-Source 'backend_resource'
$surrealSource = Join-Path $backendRes 'surreal'
if (@(Get-ChildItem -LiteralPath $surrealSource -Filter '*.surql' -File -ErrorAction SilentlyContinue).Count -eq 0) {
    $coreSurrealCandidate = Join-Path (Split-Path -Parent (Split-Path -Parent $backendRes)) 'vendor\old-aios-core\resource\surreal'
    if (Test-Path -LiteralPath $coreSurrealCandidate -PathType Container) {
        $surrealSource = $coreSurrealCandidate
    }
}
$n = 0
foreach ($file in @(Get-ChildItem -LiteralPath $surrealSource -Filter '*.surql' -File -ErrorAction SilentlyContinue)) { Copy-One $file.FullName "resource\surreal\$($file.Name)"; $n += 1 }
if ($n -eq 0) { Fail "sources.backend_resource 下面和 vendor\old-aios-core\resource\surreal 都没有 *.surql：$surrealSource" }
Step "  resource\surreal\：$n 个文件"
# 配置表：后端也按「当前目录\resource」读，PBS 重建要的 ssc_level.xlsx、专业分类.xlsx 缺一张就拒绝重建。
# 缺省带这两张，放在 resource\ 根下（入口起后端之前拷进后端的工作目录）；说明文件里的 backend_resource_files 可以换名单（写成空数组 = 一张不带）。
$resourceFiles = @(Opt $s 'backend_resource_files' @('ssc_level.xlsx', '专业分类.xlsx'))
foreach ($fileName in $resourceFiles) {
    if ("$fileName" -notmatch '^[^\\/:*?"<>|]+$') { Fail "backend_resource_files 里只能写 resource 根下的文件名，现在有一个「$fileName」" }
    $from = Join-Path (Get-Source 'backend_resource') $fileName
    if (-not (Test-Path -LiteralPath $from -PathType Leaf)) { Fail "sources.backend_resource 下面没有 $fileName（后端按「当前目录\resource」读它；确实不带，就把它从说明文件的 backend_resource_files 里去掉）：$from" }
    Copy-One $from "resource\$fileName"
}
if ($resourceFiles.Count -gt 0) { Step "  resource\：$($resourceFiles -join '、')" }
# 库结构定义：缺省整个带；说明文件里的 e3d_schema_exclude 可以点名不带的（比如里面的 README.md）。
$n = Copy-Tree (Get-Source 'e3d_schema') 'schema' @(Opt $s 'e3d_schema_exclude' @())
Step "  schema\：$n 个文件"
# plant-ui 网页版。三样不带：config.json（后端读盘优先，一份静态文件会盖掉它按现场配置现算的那份；
# 入口需要时自己生成）；assets\config\ 下的工程配置（开发机上的本地文件，后端也不从这里发它）；
# config.example.json（示例配置，里面写着示例的账号口令，运行时用不到）。
$n = Copy-Tree (Get-Source 'plant_ui_web') 'web' @('config.json', 'assets\config\*', 'config.example.json')
Step "  web\：$n 个文件"

# ───────────── plant3d-web 的构建产物 ─────────────
# 前端产物里有几样不该给用户的：调试 / 演示页，和一份带开发机路径的演示数据（都是前端仓库 public\ 里现有的东西）。
# 缺省不带；要换名单，在说明文件里写 frontend_exclude（写成空数组 = 全带）。
$frontendExclude = @(Opt $s 'frontend_exclude' @('incremental-demo\*', 'dimension-kernel-demo.html', 'dimension-perf.html', 'pms-review-simulator.html', 'test-parquet-7997.html'))
$frontendSource = Get-Source 'frontend_dist'
$frontendSkipped = @()
foreach ($file in @(Get-ChildItem -LiteralPath $frontendSource -Recurse -File -Force)) {
    $relative = $file.FullName.Substring($frontendSource.TrimEnd('\').Length + 1)
    foreach ($pattern in $frontendExclude) { if ($relative -like $pattern) { $frontendSkipped += $relative.Replace('\', '/'); break } }
}
$n = Copy-Tree $frontendSource 'www' $frontendExclude
Step "  www\：$n 个文件（没带的 $($frontendSkipped.Count) 个：$(($frontendSkipped | Select-Object -First 6) -join '、')$(if ($frontendSkipped.Count -gt 6) { ' …' })）"
if (-not (Test-Path -LiteralPath (Join-Path $stage 'www\index.html'))) { Fail 'sources.frontend_dist 里没有 index.html，不像是前端的构建产物' }
$fv = Opt $s 'frontend_version'
if ($null -ne $fv) {
    # PowerShell 7 读 JSON 时会把 ISO 写法的时间自动变成时间对象，这里写回 ISO 写法。
    $buildDate = Opt $fv 'buildDate' ''
    if ($buildDate -is [datetime]) { $buildDate = $buildDate.ToUniversalTime().ToString("yyyy-MM-dd'T'HH:mm:ss.fff'Z'") }
    $versionDoc = [ordered]@{ version = [string](Opt $fv 'version' ''); commit = [string](Opt $fv 'commit' ''); buildDate = [string]$buildDate }
    [System.IO.File]::WriteAllText((Join-Path $stage 'www\version.json'), (($versionDoc | ConvertTo-Json) + "`n"), $utf8NoBom)
}

# ───────────── rs-server 的运行文件 ─────────────
$surqlCheck = $null
$plantUiCheck = $null
if ($rsExe) {
    $rsExclude = @(Opt $s 'rs_server_resource_exclude' @(
        'HOLE_RECORD\*.json',
        'metadata_archive\*',
        'threed_blueprint\*',
        '【元数据】计划安排*.xlsx',
        '20220614-SSC房间下组织结构.pdf',
        '化工元数据导入测试*.xlsx',
        '~$*.xlsx'
    ))
    $n = Copy-Tree (Get-Source 'rs_server_resource') 'rs-server\resource' $rsExclude
    Step "  rs-server\resource\：$n 个文件"
    $rsRequiredFiles = @(Opt $s 'rs_server_resource_required' @('布置密码本-新元数据标准映射.xlsx', '公称直径对照表.txt'))
    foreach ($reqFile in $rsRequiredFiles) {
        if ("$reqFile" -notmatch '^[^\\/:*?"<>|]+$') { Fail "rs_server_resource_required 里只能写 rs-server\\resource 根下的文件名，现在有一个「$reqFile」" }
        $reqPath = Join-Path (Join-Path $stage 'rs-server\resource') $reqFile
        if (-not (Test-Path -LiteralPath $reqPath -PathType Leaf)) {
            Fail "rs-server 的 resource 下缺少必需运行文件 $reqFile（缺它会导致元数据映射或公称直径转换失效；确实不要可在说明文件里设 rs_server_resource_required）：$reqPath"
        }
    }
    $rsAssets = Get-Source 'rs_server_assets' -Optional
    if ($rsAssets) { $n = Copy-Tree $rsAssets 'rs-server\assets'; Step "  rs-server\assets\：$n 个文件" }
    # 现行 rs-server 由 aios_core 内置公共函数，源码不再保留一份磁盘副本。
    $rsSurreal = Join-Path $stage 'rs-server\resource\surreal'
    if (@(Get-ChildItem -LiteralPath $rsSurreal -Filter '*.surql' -File -ErrorAction SilentlyContinue).Count -eq 0) {
        if (-not $selected) { Fail 'rs-server 的 resource\surreal\ 里没有 .surql，它起不来' }
        [void](Copy-Tree (Join-Path $stage 'resource\surreal') 'rs-server\resource\surreal')
    }

    # 后端和 rs-server 各有一份数据库函数库，启动时都灌进同一个库，后启动的说了算——共有的文件必须逐字一样。
    $a = Join-Path $stage 'resource\surreal'
    $b = Join-Path $stage 'rs-server\resource\surreal'
    $surqlCheck = [ordered]@{ identical = @(); different = @(); only_in_backend = @(); only_in_rs_server = @() }
    $all = @(Get-ChildItem -LiteralPath $a -Filter '*.surql' | ForEach-Object { $_.Name }) + @(Get-ChildItem -LiteralPath $b -Filter '*.surql' | ForEach-Object { $_.Name }) | Sort-Object -Unique
    foreach ($file in $all) {
        $pa = Join-Path $a $file; $pb = Join-Path $b $file
        if (-not (Test-Path -LiteralPath $pb)) { $surqlCheck.only_in_backend += $file; continue }
        if (-not (Test-Path -LiteralPath $pa)) { $surqlCheck.only_in_rs_server += $file; continue }
        $same = ((Read-Text $pa) -replace "`r`n", "`n") -ceq ((Read-Text $pb) -replace "`r`n", "`n")
        if ($same) { $surqlCheck.identical += $file } else { $surqlCheck.different += $file }
    }
    if ($surqlCheck.different.Count -gt 0 -and -not [bool](Opt $s 'allow_surql_mismatch' $false)) {
        Fail "后端和 rs-server 的数据库函数库有不一样的文件：$($surqlCheck.different -join '、')。rs-server 后启动，会把后端灌的函数换掉。先把两边对齐（确实要这样出，就在说明文件里写 allow_surql_mismatch: true）"
    }

    # plant-ui 网页版由 rs-server 在根路径上同源提供：给它单独带一份网页包。只要 pkg\ 和 virtual-hole\（首页和启动配置是
    # 它自己给的，它的 /assets 归元数据网页）。入口起它之前拷进它的运行目录。不想多带这份（wasm 包约 90 MB），
    # 在说明文件里写 rs_server_plant_ui: false，入口就借用 web\ 那份。
    if ([bool](Opt $s 'rs_server_plant_ui' $true)) {
        $uiSource = Get-Source 'plant_ui_web'
        if (-not (Test-Path -LiteralPath (Join-Path $uiSource 'pkg\rs-plant.js') -PathType Leaf)) { Fail "sources.plant_ui_web 下面没有 pkg\rs-plant.js（plant-ui 的 wasm 包），rs-server 的根路径会打不开 plant-ui。先编出 plant-ui 的网页包；确实不要这一份，就在说明文件里写 rs_server_plant_ui: false" }
        $n = Copy-Tree (Join-Path $uiSource 'pkg') 'rs-server\web\pkg'
        $hole = Join-Path $uiSource 'virtual-hole'
        $holeNote = '、virtual-hole\'
        if (Test-Path -LiteralPath $hole -PathType Container) { $n += Copy-Tree $hole 'rs-server\web\virtual-hole' } else { $holeNote = '；来源里没有 virtual-hole\' }
        Step "  rs-server\web\：$n 个文件（plant-ui 网页包：pkg\$holeNote）"
    }

    # rs-server 给网页的启动配置里带 assets_url：三维网格和自带资源去模型服务的 /assets 取（它自己的 /assets 归元数据网页）。
    # 不认这一格的旧网页包仍向 rs-server 要 /assets/meshes/…，全是 404：页面打得开、树和属性都在，三维里是空的，
    # 报「mesh 文件加载失败」。只看 pkg\rs-plant.js 在不在拦不住它（2026-11-16 的 rc1、rc2 带的就是 10-28 的旧包）。
    # 认不认，看 wasm 里有没有这个字段名（启动配置的字段名明文存在里面）。rs_server_plant_ui: false 时也查：
    # 入口借给 rs-server 的是 web\pkg\，同一个来源。确实要带旧包出，就在说明文件里写 allow_plant_ui_without_assets_url: true。
    $uiPkg = Join-Path (Get-Source 'plant_ui_web') 'pkg'
    if (Test-Path -LiteralPath (Join-Path $uiPkg 'rs-plant.js') -PathType Leaf) {
        $uiWasm = Join-Path $uiPkg 'rs-plant_bg.wasm'
        $hasWasm = Test-Path -LiteralPath $uiWasm -PathType Leaf
        $knowsAssetsUrl = ($hasWasm -and (Test-FileHasAscii $uiWasm 'assets_url'))
        $plantUiCheck = [ordered]@{ bundle = $(if ([bool](Opt $s 'rs_server_plant_ui' $true)) { 'rs-server/web/pkg' } else { 'web/pkg' }); knows_assets_url = $knowsAssetsUrl }
        if (-not $knowsAssetsUrl) {
            $why = 'pkg\rs-plant_bg.wasm 里没有这个字段名'
            if (-not $hasWasm) { $why = '没有 pkg\rs-plant_bg.wasm' }
            if (-not [bool](Opt $s 'allow_plant_ui_without_assets_url' $false)) {
                Fail "sources.plant_ui_web 的 plant-ui 网页包不认 assets_url（$why），是旧包：rs-server 让网页去模型服务的 /assets 取三维网格，旧包仍向 rs-server 自己要，取不到，三维里是空的（「mesh 文件加载失败」）。先用新的 plant-ui 重编网页包（2026-11-16 的 d2233caa6 起认这一格），或把 plant_ui_web 指到新包；确实要带旧包出，就在说明文件里写 allow_plant_ui_without_assets_url: true"
            }
            Step "  注意：plant-ui 网页包不认 assets_url（$why）。说明文件里写了 allow_plant_ui_without_assets_url: true，照出；rs-server 提供的 plant-ui 里三维网格出不来"
        }
    }
}

# ───────────── 入口、配置、说明 ─────────────
$stackPs1 = Read-Text (Join-Path $here 'stack.ps1')
$entryVersion = ''
if ($stackPs1 -match "\`$script:StackVersion\s*=\s*'([^']+)'") { $entryVersion = $Matches[1] }
Write-Text 'stack.ps1' $stackPs1 $utf8Bom
$upCmdTemplate = if ($deployAgentRel) { 'stack-dashboard.cmd' } else { 'stack-up.cmd' }
$cmdPairs = @(
    @('stack.cmd', 'stack.cmd'),
    @($upCmdTemplate, 'start.cmd'),
    @($upCmdTemplate, '开始.cmd'),
    @('stack-down.cmd', 'stop.cmd'),
    @('stack-down.cmd', '停止.cmd'),
    @('stack-status.cmd', 'status.cmd'),
    @('stack-status.cmd', '状态.cmd')
)
if ($deployAgentRel) {
    Write-Text 'stack-dashboard.ps1' (Read-Text (Join-Path $here 'stack-dashboard.ps1')) $utf8Bom
    $cmdPairs += ,@('stack-dashboard.cmd', 'start-dashboard.cmd')
}
foreach ($pair in $cmdPairs) {
    $text = Read-Text (Join-Path $here $pair[0])
    if ($text -match '[^\x00-\x7F]') { Fail "$($pair[0]) 里有非 ASCII 字符。批处理文件要保持纯 ASCII（cmd 按本机代码页读它）" }
    Write-Text $pair[1] $text $ascii
}
# 包里带的是缺省配置 stack.default.toml；stack.toml 是用户自己的那一份，不进包（见文件头的说明）。
$defaultConfig = Read-Text (Join-Path $here 'package\stack.default.toml')
Write-Text 'stack.default.toml' $defaultConfig $utf8Bom
Write-Text 'stack.example.toml' (Read-Text (Join-Path $here 'stack.example.toml')) $utf8Bom

# 合并部署工具部件元数据（若 spec.components 未显式列出或未补 path 时自动填充）
$created = Get-Date
$rawComponents = @(Opt $s 'components' @())
$componentsList = New-Object System.Collections.ArrayList
foreach ($c in $rawComponents) {
    if ($selected -and (Opt $c 'id') -in @('backend','aios-database','rs-server','rs_server')) { continue }
    $d = [ordered]@{}
    if ($c -is [System.Collections.IDictionary]) {
        foreach ($k in $c.Keys) { $d[$k] = $c[$k] }
    } else {
        foreach ($p in $c.PSObject.Properties) { $d[$p.Name] = $p.Value }
    }
    [void]$componentsList.Add([pscustomobject]$d)
}

if ($selected) {
    # Only supplementary build provenance may come from the spec, not identity or dirty flags.
    foreach ($component in $rawComponents) {
        $partId = Opt $component 'id' ''
        if ($partId -eq 'backend') {
            foreach ($field in 'build_id','core_commit','vendor_commits') {
                $value = Opt $component $field
                if ($value) { $identity.backend[$field] = $value }
            }
        }
        if ($partId -eq 'rs-server' -and (Opt $component 'credential_provider')) {
            $identity.rs['credential_provider'] = Opt $component 'credential_provider'
        }
    }
    [void]$componentsList.Add($identity.backend)
    [void]$componentsList.Add($identity.rs)
}

function Ensure-ToolComponent([string[]]$Ids, [string]$DefaultId, [string]$DefaultTitle, [string]$RelPath, [string]$ExeSource, [string]$SpecVer) {
    if (-not $RelPath) { return }
    $unixRel = $RelPath.Replace('\', '/')
    $hit = $null
    foreach ($c in $componentsList) {
        if ($Ids -contains [string](Opt $c 'id' '')) { $hit = $c; break }
    }
    $fallbackVer = if ($SpecVer) { $SpecVer } else { '0.1.0' }
    $ver = Get-ExeVersionString $ExeSource $fallbackVer
    if ($null -eq $hit) {
        [void]$componentsList.Add([pscustomobject][ordered]@{
            id      = $DefaultId
            title   = $DefaultTitle
            version = $ver
            path    = $unixRel
            source  = 'gen-model/tools/deploy-dash'
            dirty   = $false
        })
    } else {
        if (-not (Opt $hit 'path' '')) { Add-Member -InputObject $hit -NotePropertyName 'path' -NotePropertyValue $unixRel -Force }
        if (-not (Opt $hit 'version' '')) { Add-Member -InputObject $hit -NotePropertyName 'version' -NotePropertyValue $ver -Force }
    }
}

Ensure-ToolComponent @('deploy-dash', 'deploy_dash', 'panel') 'deploy-dash' '部署面板 deploy-dash' $deployDashRel $deployDashExe ([string](Opt $s 'deploy_dash_version' ''))
Ensure-ToolComponent @('deploy-agent', 'deploy_agent', 'deploy-dash-agent', 'deploy_dash_agent', 'agent') 'deploy-agent' '无界面代理 deploy-dash-agent' $deployAgentRel $deployAgentExe ([string](Opt $s 'deploy_agent_version' ''))
if ($mosquittoCopied) {
    $haveMosq = $false
    foreach ($c in $componentsList) {
        if ([string](Opt $c 'id' '') -eq 'mosquitto') { $haveMosq = $true; break }
    }
    if (-not $haveMosq) {
        [void]$componentsList.Add([pscustomobject][ordered]@{
            id      = 'mosquitto'
            title   = '协同 broker Eclipse Mosquitto'
            version = $(if ($mosquittoVersion) { $mosquittoVersion } else { '2.1.2' })
            path    = 'bin/mosquitto/mosquitto.exe'
            source  = 'Eclipse Mosquitto（EPL-2.0 / BSD-3，许可证原文在 bin/mosquitto）'
            dirty   = $false
            note    = '由部署代理托管；配置和数据在 run\broker，升级不覆盖'
        })
    }
}
$components = $componentsList.ToArray()

$notIncluded = @(Opt $s 'not_included_fixes' @())
$componentLines = @()
foreach ($c in $components) {
    $line = "- **$(Opt $c 'title' (Opt $c 'id' ''))**"
    if (Opt $c 'version') { $line += " $(Opt $c 'version')" }
    $line += '：'
    $bits = @()
    if (Opt $c 'source') { $bits += [string](Opt $c 'source') }
    if (Opt $c 'built_at') { $bits += "构建于 $(Opt $c 'built_at')" }
    if ([bool](Opt $c 'dirty' $false)) { $bits += "**带未提交的改动**$(if (Opt $c 'dirty_note') { '（' + (Opt $c 'dirty_note') + '）' })" }
    if (Opt $c 'note') { $bits += [string](Opt $c 'note') }
    $componentLines += ($line + ($bits -join '；') + '。')
}
$notIncludedLines = @()
foreach ($item in $notIncluded) {
    $text = "- $(Opt $item 'issue' '')"
    if (Opt $item 'title') { $text += "　$(Opt $item 'title')" }
    $notIncludedLines += $text
}
$knownIssues = @(Opt $s 'known_issues' @())
$knownLines = @()
foreach ($item in $knownIssues) { $knownLines += "$($knownLines.Count + 1). $item" }
$installDoc = if ($deployAgentRel) { 'package\INSTALL.dashboard.zh.md' } else { 'package\INSTALL.zh.md' }
$doc = Read-Text (Join-Path $here $installDoc)
$doc = $doc.Replace('{{KNOWN_ISSUES}}', ($knownLines -join "`n"))
$doc = $doc.Replace('{{PACKAGE}}', $name).Replace('{{VERSION}}', [string](Opt $s 'version' '')).Replace('{{CREATED}}', $created.ToString('yyyy-MM-dd HH:mm')).Replace('{{ENTRY_VERSION}}', $entryVersion)
$doc = $doc.Replace('{{COMPONENTS}}', ($componentLines -join "`n")).Replace('{{NOT_INCLUDED}}', ($notIncludedLines -join "`n")).Replace('{{NOT_INCLUDED_NOTE}}', [string](Opt $s 'not_included_note' ''))
# 这一版特有的几句话（哪一包是最新的、从上一包怎么换过来、带上了哪些修复）；说明文件里没写就留空。
$doc = $doc.Replace('{{RELEASE_NOTE}}', [string](Opt $s 'release_note' '')).Replace('{{UPGRADE_NOTE}}', [string](Opt $s 'upgrade_note' '')).Replace('{{INCLUDED_NOTE}}', [string](Opt $s 'included_note' ''))
$doc = [regex]::Replace($doc, "(\r?\n){3,}", "`n`n")
if ($doc -match '\{\{[A-Z_]+\}\}') { Fail "说明文档里还有没填的占位符：$($Matches[0])" }
Write-Text '安装和测试说明.md' $doc $utf8Bom
Write-Text 'README.txt' $doc $utf8Bom

# ───────────── 抹掉文本里不该带出去的字样（可选） ─────────────
# 有的东西编进了别的仓库的产物里（比如前端把更新日志全文打进了脚本，里面有一处线上环境的地址），这里改不了源头，
# 就在摆包目录的副本上抹掉。说明文件里写 redactions，每条：
#   { "files": "www/assets/index-*.js", "pattern": "<正则>", "replacement": "<换成什么>", "what": "<这是什么>" }
# files 是包里的相对路径（正斜杠，可以带通配符）。只动摆包目录里的副本，不动来源。
# 一处都没命中就报错（来源变了，或者规则写错了）；命中了几处、动了哪些文件，记进清单的 redactions。
$redactionLog = @()
foreach ($rule in @(Opt $s 'redactions' @())) {
    if ($null -eq $rule) { continue }
    $like = [string](Opt $rule 'files' '')
    $pattern = [string](Opt $rule 'pattern' '')
    $what = [string](Opt $rule 'what' $pattern)
    if (-not $like -or -not $pattern) { Fail 'redactions 里每一条都要有 files 和 pattern' }
    $total = 0
    $touched = @()
    foreach ($file in @(Get-ChildItem -LiteralPath $stage -Recurse -File -Force)) {
        $relative = $file.FullName.Substring($stage.Length + 1).Replace('\', '/')
        if ($relative -notlike $like) { continue }
        $bytes = [System.IO.File]::ReadAllBytes($file.FullName)
        $hadBom = ($bytes.Length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF)
        $text = [System.IO.File]::ReadAllText($file.FullName, [System.Text.Encoding]::UTF8)
        $count = [regex]::Matches($text, $pattern).Count
        if ($count -eq 0) { continue }
        $encoding = $utf8NoBom
        if ($hadBom) { $encoding = $utf8Bom }
        [System.IO.File]::WriteAllText($file.FullName, [regex]::Replace($text, $pattern, [string](Opt $rule 'replacement' '')), $encoding)
        $total += $count
        $touched += $relative
    }
    if ($total -eq 0) { Fail "redactions：「$what」一处都没命中（files = $like）。来源变了，或者规则写错了" }
    $redactionLog += [ordered]@{ what = $what; files = $touched; hits = $total }
    Step "  抹掉了「$what」：$total 处（$($touched -join '、')）"
}

# ───────────── 不该进包的东西：再查一遍名字 ─────────────
$bad = @()
foreach ($file in @(Get-ChildItem -LiteralPath $stage -Recurse -File -Force)) {
    $relative = $file.FullName.Substring($stage.Length + 1)
    if ($relative -eq $stageMarker) { continue }
    if ($file.Name -like 'DbOption*.toml' -and $relative -ne 'config\DbOption.factory.toml') { $bad += $relative }
    elseif ($file.Name -like '.env*' -or $file.Name -like '*.pem' -or $file.Name -like '*.pfx' -or $file.Name -like 'id_rsa*' -or $file.Name -like '*.key' -or $file.Name -ieq 'agent.token') { $bad += $relative }
    elseif ($relative -like 'web\config.json') { $bad += $relative }
    # 用户自己的配置不进包：进了包，换新一版时解压就会把用户改过的那份盖掉。
    elseif ($relative -eq 'stack.toml') { $bad += $relative }
}
if ($bad.Count -gt 0) { Fail "这些文件不该进包（带账号口令的配置、密钥一类，或者用户自己的配置 stack.toml）：$($bad -join '、')" }

# ───────────── 清单 ─────────────
Step '算每个文件的校验值…'
$sha = [System.Security.Cryptography.SHA256]::Create()
$files = @()
$totalBytes = [int64]0
foreach ($file in @(Get-ChildItem -LiteralPath $stage -Recurse -File -Force | Sort-Object { $_.FullName.Substring($stage.Length + 1).Replace('\', '/') })) {
    $relative = $file.FullName.Substring($stage.Length + 1).Replace('\', '/')
    if ($relative -eq $stageMarker) { continue }
    $stream = [System.IO.File]::OpenRead($file.FullName)
    try { $hash = -join ($sha.ComputeHash($stream) | ForEach-Object { $_.ToString('x2') }) } finally { $stream.Dispose() }
    $files += [ordered]@{ path = $relative; bytes = $file.Length; sha256 = $hash }
    $totalBytes += $file.Length
}
$byPath = @{}
foreach ($f in $files) { $byPath[$f.path] = $f }
if ($selected) {
    foreach ($part in @($identity.backend, $identity.rs)) {
        if ($byPath[$part.path].sha256 -ne $part.sha256) { Fail "校验后 $($part.path) 内容发生变化，请重试" }
    }
}
$componentDocs = @()
foreach ($c in $components) {
    $entry = [ordered]@{}
    if ($c -is [System.Collections.IDictionary]) {
        foreach ($k in $c.Keys) { $entry[$k] = $c[$k] }
    } else {
        foreach ($p in $c.PSObject.Properties) { $entry[$p.Name] = $p.Value }
    }
    $main = [string](Opt $c 'path' '')
    if ($main -and $byPath.ContainsKey($main)) { $entry['bytes'] = $byPath[$main].bytes; $entry['sha256'] = $byPath[$main].sha256 }
    $componentDocs += $entry
}

# 兼容 deploy-dash-proto::UpgradeManifest::agent（kind/version/sha256/bytes）
$agentDoc = $null
if ($deployAgentRel) {
    $agentUnix = $deployAgentRel.Replace('\', '/')
    $agentFile = $byPath[$agentUnix]
    $agentComp = $componentDocs | Where-Object { $_['id'] -in @('deploy-agent', 'deploy_agent', 'deploy-dash-agent', 'deploy_dash_agent', 'agent') } | Select-Object -First 1
    $agentVer = ''
    if ($null -ne $agentComp -and $agentComp.Contains('version') -and $agentComp['version']) { $agentVer = [string]$agentComp['version'] }
    if (-not $agentVer) { $agentVer = Get-ExeVersionString $deployAgentExe ([string](Opt $s 'deploy_agent_version' '0.1.0')) }
    $agentDoc = [ordered]@{
        kind    = [string](Opt $s 'deploy_agent_kind' 'headless')
        version = $agentVer
        sha256  = [string]$agentFile.sha256
        bytes   = [int64]$agentFile.bytes
    }
}

$vcRuntimeDoc = [ordered]@{
    version        = $vcVersion
    app_local_dlls = $vcNames
    installer      = $(if ($vcInstaller) { 'redist/VC_redist.x64.exe' } else { '' })
}
if ($toolVcDlls.Count -gt 0) {
    $vcRuntimeDoc['tools_app_local_dlls'] = $toolVcDlls
}

$manifest = [ordered]@{
    schema = 1
    name = $name
    version = [string](Opt $s 'version' '')
    channel = [string](Opt $s 'channel' '')
    created_at = $created.ToString('yyyy-MM-ddTHH:mm:sszzz')
    entry = [ordered]@{ script = 'stack.ps1'; version = $entryVersion; config = 'stack.toml'; default_config = 'stack.default.toml'; config_note = '包里只带 stack.default.toml。首次配置站点后请保留自己的 stack.toml。' }
    default_ports = Opt $s 'default_ports'
    components = $componentDocs
    vc_runtime = $vcRuntimeDoc
    release_note = [string](Opt $s 'release_note' '')
    supersedes = @(Opt $s 'supersedes' @())
    included_note = [string](Opt $s 'included_note' '')
    not_included_fixes = $notIncluded
    not_included_note = [string](Opt $s 'not_included_note' '')
    # rs_server_plant_ui：rs-server 用的 plant-ui 网页包是包里哪一份、认不认启动配置里的 assets_url（包里不带 rs-server、或来源里没有网页包时是空的）。
    checks = [ordered]@{ surql_libraries = $surqlCheck; rs_server_plant_ui = $plantUiCheck }
    # 来源里有、这个包里故意没带的文件（前端的调试 / 演示页和演示数据）。
    excluded = [ordered]@{ frontend = $frontendSkipped }
    # 在包里的副本上抹掉的字样（来源没动）。
    redactions = $redactionLog
    # 后端配置模板：出包时清空了值的键（lines = 清了几行，had_value = 来源里原来带不带值）、留着值的账号口令键。只有键名。
    backend_config_template = [ordered]@{ path = 'config/DbOption.factory.toml'; blanked = $blankLog; kept = $keptLog }
    known_issues = $knownIssues
    notes = @(Opt $s 'notes' @())
    totals = [ordered]@{ files = $files.Count + 1; bytes_without_manifest = $totalBytes }
    files = $files
}
if ($selected) { $manifest['project_variant'] = $Variant }
if ($historyRuntime) { $manifest['history_runtime'] = $historyRuntime }
if ($null -ne $agentDoc) {
    $manifest['agent'] = $agentDoc
}
if ($deployDashRel -or $deployAgentRel) {
    $toolsMeta = [ordered]@{}
    if ($deployDashRel) {
        $u = $deployDashRel.Replace('\', '/')
        $toolsMeta['deploy_dash'] = [ordered]@{ path = $u; bytes = $byPath[$u].bytes; sha256 = $byPath[$u].sha256 }
    }
    if ($deployAgentRel) {
        $u = $deployAgentRel.Replace('\', '/')
        $toolsMeta['deploy_agent'] = [ordered]@{ path = $u; kind = $agentDoc.kind; version = $agentDoc.version; bytes = $byPath[$u].bytes; sha256 = $byPath[$u].sha256 }
    }
    $manifest['deploy_tools'] = $toolsMeta
}
$manifestText = ($manifest | ConvertTo-Json -Depth 8) + "`n"
[System.IO.File]::WriteAllText((Join-Path $stage 'release.json'), $manifestText, $utf8NoBom)
Step ("  {0} 个文件，{1:N1} MB（不含清单本身）" -f $files.Count, ($totalBytes / 1MB))

if ($NoZip) { Step "只摆目录，不压缩（-NoZip）。目录：$stage"; exit 0 }

# ───────────── 压缩 ─────────────
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
New-Folder $outDir
$outDir = (Resolve-Path -LiteralPath $outDir).Path
$zipPath = Join-Path $outDir ($name + '.zip')
if (Test-Path -LiteralPath $zipPath) {
    if (-not $Force) { Fail "$zipPath 已经在。换一个 package_name，或加 -Force 覆盖" }
    Remove-Item -LiteralPath $zipPath -Force
}
Step "压缩：$zipPath"
$zip = [System.IO.Compression.ZipFile]::Open($zipPath, [System.IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($relative in (@($files | ForEach-Object { $_.path }) + 'release.json')) {
        [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, (Join-Path $stage $relative.Replace('/', '\')), $relative, [System.IO.Compression.CompressionLevel]::Optimal)
    }
} finally { $zip.Dispose() }
$stream = [System.IO.File]::OpenRead($zipPath)
try { $zipHash = -join ($sha.ComputeHash($stream) | ForEach-Object { $_.ToString('x2') }) } finally { $stream.Dispose() }
$zipBytes = (Get-Item -LiteralPath $zipPath).Length
[System.IO.File]::WriteAllText("$zipPath.sha256", "$zipHash  $($name).zip`n", $ascii)
[System.IO.File]::Copy((Join-Path $stage 'release.json'), (Join-Path $outDir "$name.release.json"), $true)
Step ("完成：{0}（{1:N1} MB，{2:N0} 字节）" -f $zipPath, ($zipBytes / 1MB), $zipBytes)
Step "  sha256 $zipHash"
Step "  清单另存一份：$(Join-Path $outDir "$name.release.json")"
