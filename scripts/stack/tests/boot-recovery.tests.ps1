#requires -Version 5.1
# 只读任务 XML。状态文件和锁只使用调用方的临时目录。
$ErrorActionPreference='Stop'
$dir=[IO.Path]::GetTempPath().TrimEnd('\')
if ($dir -notmatch '^[D-Z]:\\' -or $env:TMP -ne $dir -or $env:TEMP -ne $dir -or $env:TMPDIR -ne $dir){throw '请先准备非系统盘临时目录'}
$path=Join-Path $dir ('boot-test-'+[guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($path)
. (Join-Path $PSScriptRoot '..\stack.ps1') __lib
function Assert-BootTest([bool]$Ok,[string]$Message){if(!$Ok){throw $Message}; Write-Output "PASS $Message"}
function Test-BootRejected([scriptblock]$Code){
 try { & $Code;return $false } catch {if($_.Exception.Data['StackExitCode'] -eq 20){return $true};throw}
}
$cfg=@{Root=$path;RunDir=$path;StateFile=(Join-Path $path 'state.json');Name='BootTest';ConfigPath=(Join-Path $path 'stack.toml');Database=@{Enabled=$true;Host='localhost'};RsServer=@{Enabled=$true};Frontend=@{Enabled=$false}}
Enter-StackLock $cfg
try {
 $boot=Get-StackBootTime
 $deadline=[DateTimeOffset]::UtcNow.ToUnixTimeSeconds()+120
 $state=@{}
 Test-StackRecovery $cfg $state 'backend' $boot $deadline
 Assert-BootTest ($boot -gt 0) 'boot time and first start without a PID'
 Assert-BootTest (Test-BootRejected {Test-StackRecovery $cfg $state 'backend' 0 0}) 'ordinary watchdog needs a record'
 Assert-BootTest (Test-BootRejected {Test-StackRecovery $cfg $state 'frontend' $boot $deadline}) 'disabled frontend'
 Assert-BootTest (Test-BootRejected {Test-StackRecovery $cfg $state 'backend' ($boot-1) $deadline}) 'obsolete boot'
 Assert-BootTest (Test-BootRejected {Test-StackRecovery $cfg $state 'backend' $boot 1}) 'expired plan'
 Set-StackBootStop $cfg @('backend')
 Assert-BootTest (Test-BootRejected {Test-StackRecovery $cfg $state 'backend' $boot $deadline}) 'manual stop wins over enqueued boot job'
 Assert-BootTest (Test-BootRejected {Test-StackRecovery $cfg $state 'rs_server' $boot $deadline}) 'manual stop blocks dependents'
 Set-StackBootStop $cfg @('backend') -Clear
 Test-StackRecovery $cfg $state 'backend' $boot $deadline
 Assert-BootTest ((Read-StackBootControl $cfg $boot).seq -eq 2) 'manual start clears cancellation'
 Set-StackBootStop $cfg @('database','backend','frontend','rs_server')
 Assert-BootTest ((Read-StackBootControl $cfg ($boot+1)).stopped.Count -eq 0) 'new system boot expires stop intent'
 [IO.File]::WriteAllText((Join-Path $path 'gui\boot-control.json'),'{')
 $closed=$false
 try { Test-StackRecovery $cfg $state 'backend' $boot $deadline }catch{$closed=$true}
 Assert-BootTest $closed 'corrupt control fails closed'
}finally{$script:LockStream.Dispose()}
