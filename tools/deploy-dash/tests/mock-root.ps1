# 准备网页检查用的 mock 根目录：
#   - 安装假 stack.ps1 和 stack.toml（fixtures\fake-stack.ps1），使单服务「停 -> 换 -> 起」在 mock 下真走一遍；
#   - 自动在测试运行时目录（Split-Path -Parent $Root，即 web-walk.js 的 ${RUN}）创建确定测试桩：
#       web\pick\rs-server.exe（v1）、web\pick2\rs-server.exe（v2），并在 $Root\bin\rs-server.exe 创建初始桩（v0）；
#   - 放一份包里带的缺省配置 stack.default.toml 和发布清单 release.json：有了这两样，这个根才算发布包装出来的，
#     代理才肯照着它新建站点（多站点，规范 042）；
#   - 清掉上一轮建的站点（$Root\sites\）；有代理正开着这个根时不清；
#   - 按 -UpgradeKey 开或关升级（严格校验退出码与错误信息，不使用 *> $null 吞错误）；
#   - 支持 -Clean（仅清理测试生成的夹具文件）与 -Reset（先清理再重建）。
#
# 用法：
#   pwsh tests\mock-root.ps1               关升级 -> webcheck.ps1、webcheck-running.ps1
#   pwsh tests\mock-root.ps1 -UpgradeKey   开升级 -> upload-check.ps1、web-walk.js
#   pwsh tests\mock-root.ps1 -Clean        清理测试生成的假文件与 web\pick* 夹具
param(
    # 缺省 tools\deploy-dash\target\test-run\mock（target 不进库）
    [string]$Root = (Join-Path $PSScriptRoot '..\target\test-run\mock'),
    # deploy-dash-agent.exe 所在的目录，缺省 tools\deploy-dash\target\debug
    [string]$ExeDir = (Join-Path $PSScriptRoot '..\target\debug'),
    # 开升级（没有升级密钥就生成一把）；不带就关掉
    [switch]$UpgradeKey,
    # 仅清理测试夹具后退出
    [switch]$Clean,
    # 先清理旧夹具残留再重建
    [switch]$Reset
)
$ErrorActionPreference = 'Stop'
$Root = [IO.Path]::GetFullPath($Root)
$runBase = Split-Path -Parent $Root
$markerText = 'deploy-dash-fake-stack'
# 本脚本放进根里的几个文件。已经在的，认出标记才动
$fakeFiles = 'stack.ps1', 'stack.toml', 'stack.default.toml', 'release.json'
# 发布清单里写的版本，和模拟数据里的 stack 版本一样
$packageVersion = '0.4.0'

function Test-FakeFile([string]$Path) {
    (Test-Path -LiteralPath $Path) -and [bool](Select-String -LiteralPath $Path -SimpleMatch $markerText -Quiet)
}

function Assert-SafeMockTarget([string]$Dir) {
    foreach ($name in $fakeFiles) {
        $f = Join-Path $Dir $name
        if ((Test-Path -LiteralPath $f) -and -not (Test-FakeFile $f)) {
            throw "$f 不是测试用的假文件，拒绝动它（-Root 指错了？）"
        }
    }
}

# 上一轮建的站点都在 <根>\sites\ 里（登记表也在）。认得出是测试建的才清：这个根是本脚本备过的（假 stack.ps1 在），
# 里面各站点带的 stack.ps1 都是那份假的，并且有登记表、有这样的站点文件夹、或者干脆是空的。
# 有代理正开着这个根也不清：那些站点它还管着。返回一句说明，没什么可说的是空串。
function Clear-MockSites([string]$Dir) {
    $sites = Join-Path $Dir 'sites'
    if (-not (Test-Path -LiteralPath $sites)) { return '' }
    $copies = @(Get-ChildItem -LiteralPath $sites -Directory -Force | ForEach-Object { Join-Path $_.FullName 'stack.ps1' } | Where-Object { Test-Path -LiteralPath $_ })
    $strangers = @($copies | Where-Object { -not (Test-FakeFile $_) })
    $hasRegistry = Test-Path -LiteralPath (Join-Path $sites 'sites.toml')
    $isEmpty = @(Get-ChildItem -LiteralPath $sites -Force).Count -eq 0
    $ours = (Test-FakeFile (Join-Path $Dir 'stack.ps1')) -and $strangers.Count -eq 0 -and ($hasRegistry -or $copies.Count -gt 0 -or $isEmpty)
    if (-not $ours) {
        return "认不出 $sites 是不是测试建的，没动它（确实是的话手工删掉）"
    }
    $holders = @(Get-CimInstance Win32_Process -Filter "Name like 'deploy-%'" | Where-Object { ([string]$_.CommandLine).IndexOf($Dir, [StringComparison]::OrdinalIgnoreCase) -ge 0 })
    if ($holders.Count -gt 0) {
        return "有代理正开着这个根（PID $(($holders | ForEach-Object { $_.ProcessId }) -join '、')），上一轮建的站点没清；要清，先停掉它再跑一遍"
    }
    Remove-Item -LiteralPath $sites -Recurse -Force
    return '已清掉上一轮建的站点（sites\）'
}

function Clear-MockFixtures([string]$Dir, [string]$ParentRun) {
    Assert-SafeMockTarget $Dir
    foreach ($sub in 'run\fake-stack', 'run\gui\svc-staging', 'run\gui\svc-backup') {
        $p = Join-Path $Dir $sub
        if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Recurse -Force }
    }
    foreach ($webSub in 'web\pick', 'web\pick2') {
        $wp = Join-Path $ParentRun $webSub
        if (Test-Path -LiteralPath $wp) { Remove-Item -LiteralPath $wp -Recurse -Force }
    }
    $binRs = Join-Path $Dir 'bin\rs-server.exe'
    if (Test-Path -LiteralPath $binRs) {
        $bytes = [IO.File]::ReadAllBytes($binRs)
        $txt = [Text.Encoding]::ASCII.GetString($bytes)
        if ($txt.Contains('MOCK-RS-SERVER-STUB')) { Remove-Item -LiteralPath $binRs -Force }
    }
}

# 生成可被 deploy-agent/src/svc_upgrade.rs::scan_binary_window 识别出版本号、commit 且具备唯一确定 SHA-256 的测试桩文件
function Write-MockRsServerStub([string]$DestPath, [string]$Hex5, [string]$Hex2, [string]$Label) {
    $dir = Split-Path -Parent $DestPath
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $p1 = [Text.Encoding]::ASCII.GetBytes("${Hex5}---")   # 8 bytes; 前 5 位用于拼接 short commit
    $p2 = [Text.Encoding]::ASCII.GetBytes("${Hex2}-dirty") # 8 bytes; 合起来为 7 位 hex + '-dirty'
    $hdr = [Text.Encoding]::ASCII.GetBytes("MZ`0`0MOCK-RS-SERVER-STUB:$Label`0")
    $buf = [System.Collections.Generic.List[byte]]::new()
    $buf.AddRange($hdr)
    $buf.AddRange([byte[]](0x48, 0xB9))
    $buf.AddRange($p2)
    $buf.AddRange([byte[]](0x48, 0x89, 0x48, 0x05, 0x48, 0xB9))
    $buf.AddRange($p1)
    $buf.AddRange([byte[]](0x48, 0x89, 0x08))
    $pad = [Text.Encoding]::ASCII.GetBytes(("`0" + "PAYLOAD-$Label-" + ('=' * 256)))
    $buf.AddRange($pad)
    [IO.File]::WriteAllBytes($DestPath, $buf.ToArray())
}

if ($Clean) {
    Clear-MockFixtures $Root $runBase
    $sitesNote = Clear-MockSites $Root
    if (Test-Path -LiteralPath $Root) {
        foreach ($f in $fakeFiles) {
            $fp = Join-Path $Root $f
            if (Test-Path -LiteralPath $fp) { Remove-Item -LiteralPath $fp -Force }
        }
    }
    Write-Output "已清理 mock 夹具：$Root 与 $runBase\web\pick*"
    if ($sitesNote) { Write-Output $sitesNote }
    exit 0
}

$agentExe = Join-Path $ExeDir 'deploy-dash-agent.exe'
if (-not (Test-Path -LiteralPath $agentExe)) {
    throw "缺代理 exe：$agentExe（请先编译 deploy-dash-agent：cargo build -p deploy-dash --bin deploy-dash-agent --features headless-agent）"
}

New-Item -ItemType Directory -Force -Path $Root | Out-Null
if ($Reset) {
    Clear-MockFixtures $Root $runBase
}

Assert-SafeMockTarget $Root
$sitesNote = Clear-MockSites $Root
$stack = Join-Path $Root 'stack.ps1'
$toml = Join-Path $Root 'stack.toml'
Copy-Item (Join-Path $PSScriptRoot 'fixtures\fake-stack.ps1') $stack -Force
[IO.File]::WriteAllText($toml, "# 配 tests\fixtures\fake-stack.ps1 用（$markerText）；各服务的文件都在缺省位置（bin\、www\）`n[project]`nname = `"mock`"`n")

# 每次准备干净的模拟运行态与暂存区（避免旧测试遗留影响）
foreach ($sub in 'run\fake-stack', 'run\gui\svc-staging', 'run\gui\svc-backup') {
    $p = Join-Path $Root $sub
    if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Recurse -Force }
}

# 创建确定的模拟可验证程序桩：初始 bin\rs-server.exe（v0）、web\pick\rs-server.exe（v1）、web\pick2\rs-server.exe（v2）
$binRs = Join-Path $Root 'bin\rs-server.exe'
$pick1 = Join-Path $runBase 'web\pick\rs-server.exe'
$pick2 = Join-Path $runBase 'web\pick2\rs-server.exe'
Write-MockRsServerStub $binRs 'aa000' '11' 'v0-base'
Write-MockRsServerStub $pick1 'bb000' '22' 'v1-pick'
Write-MockRsServerStub $pick2 'cc000' '33' 'v2-pick2'

$shaBin = (Get-FileHash -LiteralPath $binRs -Algorithm SHA256).Hash.ToLowerInvariant().Substring(0, 8)
$shaPick1 = (Get-FileHash -LiteralPath $pick1 -Algorithm SHA256).Hash.ToLowerInvariant().Substring(0, 8)
$shaPick2 = (Get-FileHash -LiteralPath $pick2 -Algorithm SHA256).Hash.ToLowerInvariant().Substring(0, 8)

# 包里带的缺省配置和发布清单（新建站点要用）：
#   - stack.default.toml 照搬仓库里真的那份（scripts\stack\package\，只读），前面加一行标记；
#   - release.json 列出「一份程序」是哪几个文件，大小和哈希按盘上的现算。新建站点时代理照着它拷。
$packagedDefault = Join-Path $PSScriptRoot '..\..\..\scripts\stack\package\stack.default.toml'
if (-not (Test-Path -LiteralPath $packagedDefault)) {
    throw "缺包里带的缺省配置：$packagedDefault"
}
[IO.File]::WriteAllText((Join-Path $Root 'stack.default.toml'), "# 测试用（$markerText）：以下照搬 scripts\stack\package\stack.default.toml`n" + [IO.File]::ReadAllText($packagedDefault))
$listed = foreach ($rel in 'stack.ps1', 'stack.default.toml', 'bin/rs-server.exe') {
    $file = Get-Item -LiteralPath (Join-Path $Root $rel)
    [ordered]@{ path = $rel; bytes = $file.Length; sha256 = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant() }
}
$release = [ordered]@{ name = 'plant-stack'; version = $packageVersion; note = "测试用的假清单（$markerText），tests\mock-root.ps1 生成"; files = @($listed) }
[IO.File]::WriteAllText((Join-Path $Root 'release.json'), ($release | ConvertTo-Json -Depth 4) + "`n")

# 升级密钥管理：不用 *> $null 吞错；失败必报，成功生成时不把 64 位明文打印到日志
function Invoke-KeyCmd([string[]]$CmdArgs) {
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $raw = & $agentExe @CmdArgs 2>&1
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $old
    }
    [pscustomobject]@{ Code = $code; Text = (@($raw | ForEach-Object { "$_" }) -join "`n").Trim() }
}

$keyFile = Join-Path $Root 'run\gui\upgrade.key'
$keyInfo = ''
if ($UpgradeKey) {
    $idRes = Invoke-KeyCmd @('upgrade-key', '--root', $Root, '--id')
    if ($idRes.Code -eq 0) {
        $keyInfo = "（key_id=$($idRes.Text.Trim())）"
    } elseif (Test-Path -LiteralPath $keyFile) {
        throw "读取既有升级密钥失败（退出码 $($idRes.Code)）：$($idRes.Text)"
    } else {
        $genRes = Invoke-KeyCmd @('upgrade-key', '--root', $Root)
        if ($genRes.Code -ne 0) {
            throw "生成升级密钥失败（退出码 $($genRes.Code)）：$($genRes.Text)"
        }
        $idAfter = Invoke-KeyCmd @('upgrade-key', '--root', $Root, '--id')
        if ($idAfter.Code -ne 0) {
            throw "校验新生成的升级密钥失败（退出码 $($idAfter.Code)）：$($idAfter.Text)"
        }
        $keyInfo = "（已新生成，key_id=$($idAfter.Text.Trim())）"
    }
} else {
    $disRes = Invoke-KeyCmd @('upgrade-key', '--root', $Root, '--disable')
    if ($disRes.Code -ne 0) {
        throw "关闭升级失败（退出码 $($disRes.Code)）：$($disRes.Text)"
    }
}

Write-Output "mock 根已备好（升级$(if ($UpgradeKey) { "开$keyInfo" } else { '关' })）：$Root"
Write-Output "测试桩：bin/rs-server.exe (#$shaBin), web/pick/rs-server.exe (#$shaPick1), web/pick2/rs-server.exe (#$shaPick2)"
Write-Output "发布清单：release.json（plant-stack $packageVersion，$(@($listed).Count) 个文件）和 stack.default.toml"
if ($sitesNote) { Write-Output $sitesNote }
exit 0
