# `scripts\Update-BaselineManifest.ps1` 的自动化测试（GitHub #172）。
#
# 与 `scripts\stack\tests` 同一套写法：不依赖 Pester，Windows PowerShell 5.1 与 PowerShell 7 都能直接跑。
#
# 用法（在哪个目录跑都行）：
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\tests\Run-BaselineManifestTests.ps1
#   pwsh -NoProfile -File scripts\tests\Run-BaselineManifestTests.ps1
#
# 它做什么：每条测试在系统临时目录下新建一个目录、写几个假 `.rvm`，跑脚本本体，核对退出码与输出字样。
# 不碰仓库里的任何文件，也不碰真实基准目录（`baselines\_flat\*` 是语料，不是测试夹具）。
# 退出码：全部通过 0；有没过的 1。
[CmdletBinding()]
param([switch]$Keep)

$ErrorActionPreference = 'Stop'
$script:ScriptPath = Join-Path (Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)) 'Update-BaselineManifest.ps1'
$script:Temp = Join-Path ([System.IO.Path]::GetTempPath()) ('baseline-manifest-tests-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
[void][System.IO.Directory]::CreateDirectory($script:Temp)
$script:Results = New-Object System.Collections.ArrayList
$script:Utf8 = New-Object System.Text.UTF8Encoding -ArgumentList $false
try { if ([Console]::IsOutputRedirected) { [Console]::OutputEncoding = $script:Utf8 } } catch { }

function Test([string]$Name, [scriptblock]$Body) {
    $outcome = 'pass'
    $detail = ''
    try { & $Body | Out-Null }
    catch {
        $outcome = 'fail'
        $detail = "$($_.Exception.Message)`n      $(($_.ScriptStackTrace -split "`n" | Select-Object -First 3) -join "`n      ")"
    }
    [void]$script:Results.Add(@{ Name = $Name; Outcome = $outcome; Detail = $detail })
    if ($outcome -eq 'pass') { Write-Host "  ✓ $Name" -ForegroundColor Green }
    else { Write-Host "  ✗ $Name" -ForegroundColor Red; Write-Host "      $detail" -ForegroundColor Red }
}

function Assert-True($Condition, [string]$What) {
    if (-not $Condition) { throw "断言没过：$What" }
}

function Assert-Match([string]$Text, [string]$Pattern, [string]$What = '') {
    if ($Text -notmatch $Pattern) {
        throw "断言没过：$What`n      期望里面有「$Pattern」`n      实际「$(if ($Text.Length -gt 500) { $Text.Substring(0, 500) + ' …' } else { $Text })」"
    }
}

function New-TestDir([string]$Name) {
    $dir = Join-Path $script:Temp ($Name + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 6))
    [void][System.IO.Directory]::CreateDirectory($dir)
    return $dir
}

function Write-TestFile([string]$Path, [string]$Text) {
    [void][System.IO.Directory]::CreateDirectory((Split-Path -Parent $Path))
    [System.IO.File]::WriteAllText($Path, $Text, $script:Utf8)
}

# 跑脚本本体，返回 @{ ExitCode; Output }。输出是 stdout + stderr 合并后的全文。
#
# 为什么临时放宽 `$ErrorActionPreference`：脚本的报错写在原生 stderr 上（两个 PowerShell 版本行为一致），
# 而 Windows PowerShell 5.1 在 `Stop` 模式下把**任何**原生命令的 stderr 行都当异常抛出——判定仍看
# `$LASTEXITCODE` 与合并后的文本，所以只放宽这一段。同一个坑 `scripts\Check-LegacyPdmsIo.ps1` 里也记着。
function Invoke-Manifest([string]$Mode, [string]$Dir, [switch]$AllowExtra) {
    $arguments = @('-NoProfile', '-File', $script:ScriptPath, '-Mode', $Mode, '-Dir', $Dir)
    if ($AllowExtra) { $arguments += '-AllowExtra' }
    # 用当前这个 PowerShell 跑脚本本体（5.1 下测的就是 5.1，7 下测的就是 7）。
    $exe = (Get-Process -Id $PID).Path
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $raw = & $exe @arguments 2>&1 | ForEach-Object { "$_" }
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
    return @{ ExitCode = $code; Output = ($raw -join "`n") }
}

Write-Host "基准目录清单的自动化测试 —— PowerShell $($PSVersionTable.PSVersion)；脚本 $script:ScriptPath"

Test 'Write 生成清单，格式与 sha256sum 兼容、按名排序、只用 LF' {
    $dir = New-TestDir 'write'
    Write-TestFile (Join-Path $dir 'b.rvm') 'bbb'
    Write-TestFile (Join-Path $dir 'a.rvm') 'aaa'
    $run = Invoke-Manifest 'Write' $dir
    Assert-True ($run.ExitCode -eq 0) "写入应当成功，退出码 $($run.ExitCode)：$($run.Output)"
    Assert-Match $run.Output '已写入' '要报写到了哪里'
    $text = [System.IO.File]::ReadAllText((Join-Path $dir 'sha256-manifest.txt'))
    Assert-True ($text -notmatch "`r") '清单只许用 LF，不许有 CR'
    $lines = $text.TrimEnd("`n") -split "`n"
    Assert-True ($lines.Count -eq 2) "应当两行，实际 $($lines.Count)"
    Assert-Match $lines[0] '^[0-9a-f]{64}  a\.rvm$' '第一行应当是 a.rvm（按名排序）'
    Assert-Match $lines[1] '^[0-9a-f]{64}  b\.rvm$' '第二行应当是 b.rvm'
}

Test 'Write 拒绝写空清单（目录里没有 .rvm）' {
    $dir = New-TestDir 'empty'
    $run = Invoke-Manifest 'Write' $dir
    Assert-True ($run.ExitCode -ne 0) '空目录不许写清单'
    Assert-Match $run.Output '没有 \.rvm' '要说清为什么拒绝'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $dir 'sha256-manifest.txt'))) '不许留下空清单文件'
}

Test 'Verify 逐份对上时通过' {
    $dir = New-TestDir 'ok'
    Write-TestFile (Join-Path $dir 'a.rvm') 'aaa'
    Write-TestFile (Join-Path $dir 'nested\b.rvm') 'bbb'
    [void](Invoke-Manifest 'Write' $dir)
    $run = Invoke-Manifest 'Verify' $dir
    Assert-True ($run.ExitCode -eq 0) "核对应当通过，退出码 $($run.ExitCode)：$($run.Output)"
    Assert-Match $run.Output '核对通过' '要报通过'
    Assert-Match $run.Output '2 个基准' '要报条数'
    # 子目录里的文件按相对路径登记（正斜杠），不许写成绝对路径。
    $text = [System.IO.File]::ReadAllText((Join-Path $dir 'sha256-manifest.txt'))
    Assert-Match $text 'nested/b\.rvm' '子目录要按正斜杠的相对路径登记'
}

Test 'Verify 点名缺件' {
    $dir = New-TestDir 'missing'
    Write-TestFile (Join-Path $dir 'a.rvm') 'aaa'
    Write-TestFile (Join-Path $dir 'b.rvm') 'bbb'
    [void](Invoke-Manifest 'Write' $dir)
    Remove-Item -LiteralPath (Join-Path $dir 'b.rvm')
    $run = Invoke-Manifest 'Verify' $dir
    Assert-True ($run.ExitCode -ne 0) '缺件必须失败'
    Assert-Match $run.Output '缺件 1 个' '要报缺几件'
    Assert-Match $run.Output 'b\.rvm' '要点名缺的是哪一件'
}

Test 'Verify 点名哈希不符（基准被换过）' {
    $dir = New-TestDir 'changed'
    Write-TestFile (Join-Path $dir 'a.rvm') 'aaa'
    [void](Invoke-Manifest 'Write' $dir)
    Write-TestFile (Join-Path $dir 'a.rvm') 'zzz'
    $run = Invoke-Manifest 'Verify' $dir
    Assert-True ($run.ExitCode -ne 0) '哈希不符必须失败'
    Assert-Match $run.Output '哈希不符 1 个' '要报几份不符'
    Assert-Match $run.Output 'a\.rvm' '要点名是哪一份'
}

Test 'Verify 把清单外的文件算失败，-AllowExtra 放行' {
    $dir = New-TestDir 'extra'
    Write-TestFile (Join-Path $dir 'a.rvm') 'aaa'
    [void](Invoke-Manifest 'Write' $dir)
    Write-TestFile (Join-Path $dir 'new.rvm') 'ccc'
    $strict = Invoke-Manifest 'Verify' $dir
    Assert-True ($strict.ExitCode -ne 0) '多出文件默认必须失败'
    Assert-Match $strict.Output '清单外多出 1 个' '要报多出几个'
    Assert-Match $strict.Output 'new\.rvm' '要点名多出的是哪一份'
    $lenient = Invoke-Manifest 'Verify' $dir -AllowExtra
    Assert-True ($lenient.ExitCode -eq 0) "-AllowExtra 应当放行，退出码 $($lenient.ExitCode)：$($lenient.Output)"
    Assert-Match $lenient.Output '核对通过' '放行之后要报通过'
    Assert-Match $lenient.Output 'new\.rvm' '放行也要把多出的点名出来'
}

Test 'Verify 没有清单时明确报错（不是静默通过）' {
    $dir = New-TestDir 'nomanifest'
    Write-TestFile (Join-Path $dir 'a.rvm') 'aaa'
    $run = Invoke-Manifest 'Verify' $dir
    Assert-True ($run.ExitCode -ne 0) '没有清单必须失败'
    Assert-Match $run.Output '清单不存在' '要说清是清单不在'
}

Test 'Write 可重入：同一目录再写一次覆盖，结果相同' {
    $dir = New-TestDir 'rewrite'
    Write-TestFile (Join-Path $dir 'a.rvm') 'aaa'
    [void](Invoke-Manifest 'Write' $dir)
    $first = [System.IO.File]::ReadAllText((Join-Path $dir 'sha256-manifest.txt'))
    [void](Invoke-Manifest 'Write' $dir)
    $second = [System.IO.File]::ReadAllText((Join-Path $dir 'sha256-manifest.txt'))
    Assert-True ($first -ceq $second) '同样的内容再写一遍应当逐字节相同'
    $run = Invoke-Manifest 'Verify' $dir
    Assert-True ($run.ExitCode -eq 0) "重写之后仍应通过：$($run.Output)"
}

if (-not $Keep) { try { Remove-Item -LiteralPath $script:Temp -Recurse -Force -ErrorAction SilentlyContinue } catch { } }
else { Write-Host "临时目录留着：$script:Temp" }

$passed = @($script:Results | Where-Object { $_.Outcome -eq 'pass' }).Count
$failed = @($script:Results | Where-Object { $_.Outcome -eq 'fail' }).Count
Write-Host ''
if ($failed -gt 0) {
    Write-Host "没过：$failed 条（通过 $passed 条）。" -ForegroundColor Red
    foreach ($r in @($script:Results | Where-Object { $_.Outcome -eq 'fail' })) { Write-Host "  ✗ $($r.Name)" -ForegroundColor Red }
    exit 1
}
Write-Host "全部通过：$passed 条。" -ForegroundColor Green
exit 0
