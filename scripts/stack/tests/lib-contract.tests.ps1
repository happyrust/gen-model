# stack.ps1 __lib 导出契约回归测试：
# 保护 deploy-dash/src/data/stack.rs 与 deploy-agent/src/svc_upgrade.rs 通过 `. stack.ps1 __lib`
# 调用的全部内部函数名、参数签名、异常退出码传递及返回值结构契约。

$script:LibHost = (Get-Process -Id $PID).Path

Test '__lib 入口在全新子进程点源：无副作用输出、退出码 0、只定义函数' {
    $probe = "& { . '$($script:StackScript.Replace("'", "''"))' __lib; if (Get-Command Get-StackConfig -CommandType Function -ErrorAction SilentlyContinue) { Write-Output 'LIB_OK' } }"
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $lines = & $script:LibHost -NoProfile -ExecutionPolicy Bypass -Command $probe 2>&1
        $code = $LASTEXITCODE
    } finally { $ErrorActionPreference = $old }
    $text = (@($lines | ForEach-Object { "$_" }) -join "`n").Trim()
    Assert-Equal 0 $code "子进程点源 __lib 退出码（输出：$text）"
    Assert-Equal 'LIB_OK' $text '__lib 不得额外打印帮助或执行命令，只应导出函数'
}

Test '__lib 导出函数全量存在（覆盖 stack.rs 与 svc_upgrade.rs 调用清单）' {
    $required = @(
        'Get-StackConfig',
        'New-Dir',
        'Enter-StackLock',
        'Read-StackState',
        'Save-StackState',
        'Invoke-Adopt',
        'Test-RecordedProcess',
        'Get-BackendBusy',
        'Get-ListenTable',
        'Get-PortOwners',
        'Get-ProtectedPortOf',
        'Get-ChildProcs',
        'Get-ProcTicks',
        'Get-ProcInfo',
        'Test-SameStart',
        'Request-GracefulStop',
        'Stop-VerifiedProcess',
        'Initialize-BackendFiles',
        'Initialize-RsServerFiles',
        'Initialize-FrontendFiles',
        'Get-ServiceState',
        'Get-ServiceTitle',
        'Get-ServicePort',
        'Get-ServiceTimeout',
        'Get-FrontendUrl',
        'Invoke-StackHttp',
        'Start-StackService',
        'Wait-ServiceReady',
        'Update-PlantUiWebConfig',
        'Say',
        'Stop-Stack'
    )
    foreach ($fn in $required) {
        $cmd = Get-Command -Name $fn -CommandType Function -ErrorAction SilentlyContinue
        Assert-True ($null -ne $cmd) "stack.ps1 __lib 必须导出函数 $fn"
    }
}

Test '__lib 关键函数参数签名契约不破坏调用方' {
    $checks = @(
        @{ Fn = 'Get-StackConfig'; Params = @('Path') },
        @{ Fn = 'Get-ListenTable'; Params = @('Fresh', 'MaxAgeMs') },
        @{ Fn = 'Get-PortOwners'; Params = @('Port', 'Fresh', 'MaxAgeMs') },
        @{ Fn = 'Get-ProtectedPortOf'; Params = @('Cfg', 'ProcessId', 'Fresh', 'MaxAgeMs') },
        @{ Fn = 'Invoke-Adopt'; Params = @('Cfg', 'State', 'Persist', 'Names', 'Quiet') },
        @{ Fn = 'Test-RecordedProcess'; Params = @('Cfg', 'Name', 'Record') },
        @{ Fn = 'Request-GracefulStop'; Params = @('Cfg', 'Name', 'Record', 'Proc') },
        @{ Fn = 'Stop-VerifiedProcess'; Params = @('ProcessId', 'Ticks') },
        @{ Fn = 'Get-ChildProcs'; Params = @('ProcessId', 'ParentTicks') },
        @{ Fn = 'Get-ServiceState'; Params = @('Cfg', 'State', 'Name') },
        @{ Fn = 'Start-StackService'; Params = @('Cfg', 'State', 'Name', 'Index', 'Total') },
        @{ Fn = 'Wait-ServiceReady'; Params = @('Cfg', 'State', 'Name', 'Index', 'Total') },
        @{ Fn = 'Invoke-StackHttp'; Params = @('Method', 'Url', 'BodyJson', 'TimeoutSec') },
        @{ Fn = 'Stop-Stack'; Params = @('Message', 'Code', 'Quiet') }
    )
    foreach ($item in $checks) {
        $cmd = Get-Command -Name $item.Fn -CommandType Function
        foreach ($p in $item.Params) {
            Assert-True ($cmd.Parameters.ContainsKey($p)) "$($item.Fn) 必须保留参数 -$p"
        }
    }
}

Test '__lib 对象结构与异常退出码契约（Get-StackConfig / Stop-Stack / State / ServiceState）' {
    $dir = New-TestDir 'lib-contract'
    $toml = Join-Path $dir 'stack.toml'
    Write-TestFile $toml @'
[project]
e3d_root = "e3d"
name = "ContractSample"
code = 9001
e3d_version = "e3d31"

[database]
exe = "bin/surreal.exe"
port = 52009

[backend]
exe = "bin/aios-database.exe"
port = 52022
config_template = "config/DbOption.factory.toml"
resource_dir = "resource"
schema_root = "schema"

[rs_server]
exe = "bin/rs-server.exe"
port = 52098
template_dir = "rs-server"

[frontend]
kind = "nginx"
exe = "bin/nginx/nginx.exe"
root = "www"
port = 52100

[guard]
protect_ports = [8009]
'@

    $cfg = Get-StackConfig $toml
    Assert-True ([bool]$cfg.Root -and [bool]$cfg.RunDir -and [bool]$cfg.LogsDir) 'Get-StackConfig 返回 Root / RunDir / LogsDir'
    Assert-Equal 1 @($cfg.Guard.ProtectPorts).Count 'Guard.ProtectPorts 存在且可取 .Count'
    Assert-True ([bool]$cfg.Database.DataDir) 'Database.DataDir 存在'
    Assert-Equal 'nginx' $cfg.Frontend.Kind 'Frontend.Kind 存在'
    Assert-Equal 'http://127.0.0.1:52100' (Get-FrontendUrl $cfg) 'Get-FrontendUrl 返回格式'
    Assert-Equal 52098 (Get-ServicePort $cfg 'rs_server') 'Get-ServicePort 返回服务端口'
    Assert-True ((Get-ServiceTimeout $cfg 'frontend') -gt 0) 'Get-ServiceTimeout 返回正秒数'
    foreach ($svcName in 'database', 'backend', 'rs_server', 'frontend') {
        Assert-True ([bool](Get-ServiceTitle $svcName)) "Get-ServiceTitle $svcName 非空"
    }

    # Stop-Stack 必须把 Code 放在 Exception.Data['StackExitCode']
    [void](Assert-StackError { Stop-Stack '后端正忙' 6 } 6 '后端正忙' 'Stop-Stack 传递退出码 6')

    # Save-StackState / Read-StackState 往返（不含真进程，只在独立目录测读写契约）
    foreach ($d in $cfg.Root, $cfg.RunDir, $cfg.LogsDir) { New-Dir $d }
    $rec = @{
        pid = 43210; startTicks = '638000000000000000'; startedAt = '11-14 01:00:00';
        exe = $cfg.Backend.Exe; marker = ''; port = $cfg.Backend.Port;
        wrapperPid = 12345; wrapperTicks = '638000000000000001'; log = 'backend.log'; adopted = ''
    }
    Save-StackState $cfg @{ backend = $rec }
    $back = Read-StackState $cfg
    Assert-True ($back.ContainsKey('backend')) 'Read-StackState 含 backend 键'
    Assert-Equal 43210 $back['backend'].pid 'Read-StackState 还原 pid'
    Assert-Equal '638000000000000000' $back['backend'].startTicks 'Read-StackState 还原 startTicks'
    Assert-Equal 12345 $back['backend'].wrapperPid 'Read-StackState 还原 wrapperPid'
    Assert-Equal '638000000000000001' $back['backend'].wrapperTicks 'Read-StackState 还原 wrapperTicks'

    # 在局部作用域用假系统探测函数验证 svc_upgrade.rs / stack.rs 所依赖的 Get-ServiceState 与 Get-BackendBusy 返回字段
    & {
        function Get-PortOwners([int]$Port, [switch]$Fresh, [int]$MaxAgeMs = 800) { ,@() }
        function Get-ProcInfo([int]$ProcessId) { $null }
        function Invoke-StackHttp([string]$Method, [string]$Url, [string]$BodyJson = '', [int]$TimeoutSec = 5) { @{ Ok = $false; Status = 0; Body = ''; Bytes = 0; Error = 'offline' } }

        $stStopped = Get-ServiceState $cfg @{} 'rs_server'
        Assert-Equal 'stopped' $stStopped.State '无记录且无端口占用时 Get-ServiceState.State=stopped'
        Assert-Equal 0 $stStopped.Pid '无记录时 Get-ServiceState.Pid=0'
        Assert-True (-not $stStopped.Ours) '无记录时 Get-ServiceState.Ours=$false'

        $stMissing = Get-ServiceState $cfg $back 'backend'
        Assert-Equal 'bad' $stMissing.State '进程不在时 Get-ServiceState.State=bad'
        Assert-True (-not $stMissing.Ours) '进程不在时 Get-ServiceState.Ours=$false'

        $busy = Get-BackendBusy $cfg
        Assert-True (-not $busy.Known) '接口离线时 Get-BackendBusy.Known=$false'
        Assert-True (-not $busy.Busy) '接口离线时 Get-BackendBusy.Busy=$false'
        Assert-True ($null -ne $busy.Reasons) 'Get-BackendBusy.Reasons 始终存在'

        # 模拟 svc_upgrade.rs 停服务片段：不在运行则走 WAS_RUNNING=0
        $emptyState = @{}
        $wasRunning = $emptyState.ContainsKey('rs_server')
        Assert-True (-not $wasRunning) '未在状态表里的服务返回 WAS_RUNNING=0 分支'

        # 模拟依赖未就绪时 backend 启动前校验抛出退出码 4
        [void](Assert-StackError {
            if ((Get-ServiceState $cfg @{} 'database').State -ne 'ok') { Stop-Stack '数据库未正常运行，无法启动后端' 4 }
        } 4 '数据库未正常运行' '依赖检查失败按 StackExitCode=4 抛错')
    }
}
