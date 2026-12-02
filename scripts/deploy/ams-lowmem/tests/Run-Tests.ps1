# AMS 低配部署（#117）的检查：
#   1) Setup-AmsDeploy.ps1：自动找相邻的 E3D2.1、-ProjectRoot 显式指定、找不到时报错且不动文件、
#      只改 project_path 一行、写出的 DbOption.toml 不带 BOM（目标机 Windows PowerShell 5.1 的 -Encoding UTF8 会带）；
#   2) 手册 docs/guides/ams-lowmem-server-deploy.md：不引用没入库的 _deploy\、不写公网地址、
#      引用的仓库路径都在、写到的 rvm-check 参数在 src/main.rs 的 RvmCheckArgs 里都有。
#
# 用法：pwsh -NoProfile -File scripts\deploy\ams-lowmem\tests\Run-Tests.ps1
#       powershell -NoProfile -ExecutionPolicy Bypass -File scripts\deploy\ams-lowmem\tests\Run-Tests.ps1
# 全部通过退出码 0，有一条不过退出码 1。
param(
    [string]$RepoRoot = (Join-Path $PSScriptRoot '..\..\..\..')
)
$ErrorActionPreference = 'Stop'
$RepoRoot = (Resolve-Path -LiteralPath $RepoRoot).Path
$setup = Join-Path $RepoRoot 'scripts\deploy\ams-lowmem\Setup-AmsDeploy.ps1'
$doc = Join-Path $RepoRoot 'docs\guides\ams-lowmem-server-deploy.md'

$script:ok = $true
$script:n = 0
function Check([string]$name, [bool]$cond, [string]$detail = '') {
    $script:n++
    if (-not $cond) { $script:ok = $false }
    $tag = if ($cond) { 'ok  ' } else { 'FAIL' }
    if ($detail) { Write-Output "$tag $name  ($detail)" } else { Write-Output "$tag $name" }
}

$utf8 = New-Object System.Text.UTF8Encoding($false)
$template = @'
# 出厂配置（测试用）
project_path = "D:/old/place"
project_name = "AvevaMarineSample"
  # project_path = "注释里的不改"
mdb_name = "/ALL"
'@

# 备一个沙箱：<tmp>\backend\{Setup-AmsDeploy.ps1, DbOption.toml}，可选 <tmp>\E3D2.1\AvevaMarineSample\
function New-Sandbox([switch]$WithSibling) {
    $root = Join-Path ([IO.Path]::GetTempPath()) ('ams-lowmem-test-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    $backend = Join-Path $root 'backend'
    New-Item -ItemType Directory -Force -Path $backend | Out-Null
    Copy-Item -LiteralPath $setup -Destination $backend
    [IO.File]::WriteAllText((Join-Path $backend 'DbOption.toml'), $template, $utf8)
    if ($WithSibling) { New-Item -ItemType Directory -Force -Path (Join-Path $root 'E3D2.1\AvevaMarineSample') | Out-Null }
    $root
}

function Invoke-Setup([string]$root, [string[]]$extra = @()) {
    $ps = (Get-Process -Id $PID).Path
    # Windows PowerShell 5.1 在 Stop 下会把子进程的第一行 stderr 包成 NativeCommandError 抛出来
    $ErrorActionPreference = 'Continue'
    $out = & $ps -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'backend\Setup-AmsDeploy.ps1') @extra 2>&1
    $code = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    [pscustomobject]@{ code = $code; out = ($out | Out-String) }
}

function Read-Bytes([string]$p) { [IO.File]::ReadAllBytes($p) }

# ---------- 1. Setup-AmsDeploy.ps1 ----------
Check 'Setup-AmsDeploy.ps1 在仓库里' (Test-Path -LiteralPath $setup) $setup
if (Test-Path -LiteralPath $setup) {
    $sb = New-Sandbox -WithSibling
    try {
        $r = Invoke-Setup $sb
        $cfg = Join-Path $sb 'backend\DbOption.toml'
        $text = [IO.File]::ReadAllText($cfg, $utf8)
        $want = ((Join-Path $sb 'E3D2.1') -replace '\\', '/')
        Check '自动找相邻 E3D2.1：退出码 0' ($r.code -eq 0) $r.out.Trim()
        Check '自动找相邻 E3D2.1：project_path 改成 POSIX 路径' ($text -match [regex]::Escape("project_path = `"$want`"")) $want
        Check '只改 project_path 那一行，注释里的同名键不动' ($text -match '(?m)^  # project_path = "注释里的不改"' -and $text -match 'project_name = "AvevaMarineSample"' -and $text -match 'mdb_name = "/ALL"')
        $b = Read-Bytes $cfg
        Check '写出的 DbOption.toml 不带 UTF-8 BOM' (-not ($b.Length -ge 3 -and $b[0] -eq 0xEF -and $b[1] -eq 0xBB -and $b[2] -eq 0xBF))
        Check '中文注释原样保留' ($text -match '# 出厂配置（测试用）')
    } finally { Remove-Item -LiteralPath $sb -Recurse -Force -ErrorAction SilentlyContinue }

    $sb = New-Sandbox
    $other = Join-Path $sb 'data\E3D2.1'
    New-Item -ItemType Directory -Force -Path $other | Out-Null
    try {
        $r = Invoke-Setup $sb @('-ProjectRoot', $other)
        $text = [IO.File]::ReadAllText((Join-Path $sb 'backend\DbOption.toml'), $utf8)
        Check '-ProjectRoot 显式指定：照它写' ($r.code -eq 0 -and $text -match [regex]::Escape('project_path = "' + ($other -replace '\\', '/') + '"')) $r.out.Trim()
    } finally { Remove-Item -LiteralPath $sb -Recurse -Force -ErrorAction SilentlyContinue }

    $sb = New-Sandbox
    try {
        $before = Read-Bytes (Join-Path $sb 'backend\DbOption.toml')
        $r = Invoke-Setup $sb @('-ProjectRoot', (Join-Path $sb 'nope'))
        $after = Read-Bytes (Join-Path $sb 'backend\DbOption.toml')
        Check '找不到项目目录：退出码非 0' ($r.code -ne 0) $r.out.Trim()
        Check '找不到项目目录：DbOption.toml 一个字节没动' ([Convert]::ToBase64String($before) -eq [Convert]::ToBase64String($after))
    } finally { Remove-Item -LiteralPath $sb -Recurse -Force -ErrorAction SilentlyContinue }
}

# ---------- 2. 手册 ----------
Check '手册在仓库里' (Test-Path -LiteralPath $doc) $doc
if (Test-Path -LiteralPath $doc) {
    $md = [IO.File]::ReadAllText($doc, $utf8)
    Check '手册不引用没入库的 _deploy\ 目录' (-not ($md -match '_deploy[\\/]'))
    # 四段、每段 <= 255 才算地址（版本号 14.0.24215.1 这类不算）；回环和 0.0.0.0 是监听写法，放过
    $ips = @([regex]::Matches($md, '(?<![\d.])\d{1,3}(\.\d{1,3}){3}(?![\d.])') | ForEach-Object { $_.Value } |
        Where-Object { $_ -notin @('127.0.0.1', '0.0.0.0') -and @($_ -split '\.' | Where-Object { [int]$_ -gt 255 }).Count -eq 0 } | Select-Object -Unique)
    Check '手册不写服务器地址（回环与 0.0.0.0 以外）' ($ips.Count -eq 0) ($ips -join ', ')
    $paths = @([regex]::Matches($md, '`((?:scripts|docs|src)/[^`\s]+?\.(?:ps1|md|rs|toml))`') | ForEach-Object { $_.Groups[1].Value } | Select-Object -Unique)
    $missing = @($paths | Where-Object { -not (Test-Path -LiteralPath (Join-Path $RepoRoot $_)) })
    Check "手册引用的仓库路径都在（$($paths.Count) 个）" ($missing.Count -eq 0) ($missing -join ', ')
    $main = Join-Path $RepoRoot 'src\main.rs'
    if (Test-Path -LiteralPath $main) {
        $src = [IO.File]::ReadAllText($main, $utf8)
        $i = $src.IndexOf('struct RvmCheckArgs')
        $j = if ($i -ge 0) { $src.IndexOf("`n}", $i) } else { -1 }
        $body = if ($i -ge 0 -and $j -gt $i) { $src.Substring($i, $j - $i) } else { '' }
        $flags = @([regex]::Matches($md, '(?<![\w-])--([a-z][a-z0-9-]+)') | ForEach-Object { $_.Groups[1].Value } | Select-Object -Unique)
        # 手册里也写到别的命令的参数（cargo、7z 之类），只核对 rvm-check 段落里出现的
        $rvmSection = ([regex]::Match($md, '(?s)## 5\..*?(?=\n## )')).Value
        $rvmFlags = @([regex]::Matches($rvmSection, '(?<![\w-])--([a-z][a-z0-9-]+)') | ForEach-Object { $_.Groups[1].Value } | Select-Object -Unique)
        $absent = @($rvmFlags | Where-Object { $body -notmatch ('\b' + ($_ -replace '-', '_') + '\s*:') })
        Check "手册 §5 写到的 rvm-check 参数在 RvmCheckArgs 里都有（$($rvmFlags.Count) 个）" ($body -and $rvmFlags.Count -gt 0 -and $absent.Count -eq 0) ($absent -join ', ')
    }
}

Write-Output ''
if ($script:ok) { Write-Output "== 全部通过（$script:n 条）"; exit 0 }
Write-Output "== 有失败（共 $script:n 条）"
exit 1
