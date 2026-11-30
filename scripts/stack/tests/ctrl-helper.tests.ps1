# #467：Send-ConsoleCtrl 的程序集缓存与超时阶段诊断单测（不依赖交互控制台，pwsh 与 PowerShell 5.1 均直接跑）

Test 'Ensure-StackCtrlAssembly 按 PowerShell 版本缓存 DLL 并复用，不重复现编' {
    $dir = New-TestDir 'ctrl-cache'
    $dll1 = Ensure-StackCtrlAssembly $dir
    Assert-True ($dll1 -ne '' -and (Test-Path -LiteralPath $dll1 -PathType Leaf)) "首次编译写出缓存 DLL：$dll1"
    Assert-True ($null -ne ('StackConsoleCtrl' -as [type])) 'StackConsoleCtrl 类型已载入'
    $mtime1 = (Get-Item -LiteralPath $dll1).LastWriteTimeUtc.Ticks
    Start-Sleep -Milliseconds 30
    $dll2 = Ensure-StackCtrlAssembly $dir
    Assert-Equal $dll1 $dll2 '二次调用返回同一缓存 DLL 路径'
    Assert-Equal $mtime1 (Get-Item -LiteralPath $dll2).LastWriteTimeUtc.Ticks '二次调用未重写缓存 DLL'
}

Test 'Get-LastCtrlStage 与 Send-ConsoleCtrl 超时提示带耗时与停滞阶段' {
    Assert-Equal '启动进程/载入脚本' (Get-LastCtrlStage '') '空 stderr 回落到启动阶段'
    Assert-Equal 'add-type' (Get-LastCtrlStage "[ctrl-stage] args`n[ctrl-stage] procinfo`n[ctrl-stage] add-type") '取最后一条阶段标记'

    $root = New-TestDir 'ctrl-diag'
    $cfg = @{ RunDir = (Join-Path $root 'run'); TmpDir = (Join-Path $root 'tmp'); PrivateTemp = $true }
    & {
        function Invoke-Capture($CfgArg, [string]$Exe, [string]$ArgLine, [string]$Cwd, [int]$TimeoutSec = 20) {
            return @{
                Ok = $false
                Text = "等了 $TimeoutSec 秒没有结束"
                TimedOut = $true
                ExitCode = -1
                ElapsedMs = 40120
                StderrText = "[ctrl-stage] args`n[ctrl-stage] procinfo`n[ctrl-stage] add-type"
            }
        }
        $r = Send-ConsoleCtrl $cfg 12345 '638000000000000000' @(12345)
        Assert-True (-not $r.Sent) '超时时不判成功'
        Assert-Match $r.Why '发信号的小进程 40 秒没有结束' '保留原有超时主句'
        Assert-Match $r.Why '耗时 40\.1 秒' '带出实际耗时'
        Assert-Match $r.Why '停在阶段：add-type' '带出停滞阶段'
    }
}