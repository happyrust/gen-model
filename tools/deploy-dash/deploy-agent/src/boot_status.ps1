$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
$info = [ordered]@{state='unknown';boot=0;uptime=0;clock_ok=$false;kind='none';enabled=$false;matches=$false;repeat=$false;running=$false;valid=$false;result='';login='';trial='unknown';shortcut_conflict=$false;account_ok=$false}
function NormalPath([string]$p) {
 if (!$p -or ![IO.Path]::IsPathRooted($p)) {return ''}
 return [IO.Path]::GetFullPath($p).TrimEnd('\')
}
try {
 $os = Get-CimInstance -ClassName Win32_OperatingSystem -Property LastBootUpTime
 $info.boot = ([DateTimeOffset]$os.LastBootUpTime).ToUnixTimeSeconds()
 $counter=Get-CimInstance -ClassName Win32_PerfFormattedData_PerfOS_System -Property SystemUpTime
 if($null -ne $counter.SystemUpTime) {
    $info.uptime=[long]$counter.SystemUpTime
    $info.clock_ok=$true
 }
} catch {}
try {
 $startup=[Environment]::GetFolderPath('Startup')
 if ($startup -and (Test-Path -LiteralPath (Join-Path $startup ($name+'.lnk')))) {
  $lnk=Join-Path $startup ($name+'.lnk')
  $old=(New-Object -ComObject WScript.Shell).CreateShortcut($lnk)
  $lnkRoot=''
  if ($old.Arguments -match '^--agent\s+--root\s+(?:"([^"]+)"|(\S+))(?:\s+--listen\s+\S+)?$') { $lnkRoot=NormalPath ($Matches[1]+$Matches[2]) }
  $info.shortcut_conflict=(NormalPath $old.WorkingDirectory) -ne (NormalPath $root) -or $lnkRoot -ne (NormalPath $root) -or [IO.Path]::GetFileName($old.TargetPath) -notin 'deploy-dash.exe','deploy-dash-agent.exe'
  $info.kind='shortcut'
 }
 $svc=New-Object -ComObject Schedule.Service
 $svc.Connect()
 try { $task=$svc.GetFolder('\').GetTask($name) } catch {
  $ex=$_.Exception
  while ($ex.InnerException) {$ex=$ex.InnerException}
  if ($ex.HResult -eq -2147024894) {$info.state='absent'} else {throw}
 }
 if ($task) {
  [xml]$doc=$task.Xml
  $action=@($doc.Task.Actions.Exec)
  $line=[string]$action[0].Arguments
  $declared=''
  if ($line -match '^--agent\s+--root\s+(?:"([^"]+)"|(\S+))(?:\s+--listen\s+\S+)?(?:\s+--quiet-if-running)?$') {$declared=NormalPath ($Matches[1]+$Matches[2])}
  $info.matches=$action.Count -eq 1 -and $task.Definition.Actions.Count -eq 1 -and $declared -eq (NormalPath $root) -and (NormalPath $action[0].WorkingDirectory) -eq $declared -and [IO.Path]::GetFileName([string]$action[0].Command) -in 'deploy-dash.exe','deploy-dash-agent.exe'
  $info.enabled=[bool]$task.Enabled
  $info.running=$task.State -eq 4
  $info.login=[string]$doc.Task.Principals.Principal.LogonType
  $tr=$doc.Task.Triggers.BootTrigger
  if ($tr -and $tr.Enabled -ne 'false') {$info.kind='boot'} elseif ($doc.Task.Triggers.LogonTrigger) {$info.kind='logon'}
  $info.repeat=$tr.Repetition.Interval -eq 'PT5M' -and !$tr.Repetition.Duration
  $info.valid=$info.matches -and (NormalPath $action[0].Command) -eq (NormalPath $exe) -and (Test-Path -LiteralPath $exe -PathType Leaf) -and $line.EndsWith('--quiet-if-running') -and $info.login -in 'S4U','Password' -and $doc.Task.Settings.MultipleInstancesPolicy -eq 'IgnoreNew' -and $doc.Task.Settings.ExecutionTimeLimit -eq 'PT0S' -and $task.Definition.Principal.RunLevel -eq 0
  $info.result='0x'+([long]$task.LastTaskResult -band 4294967295L).ToString('X8')
  $info.trial=if($info.running){'running'}elseif($task.LastTaskResult -eq 0){'exited'}else{'check_result'}
  $info.account_ok = $false
  try {
   $account=$task.Definition.Principal.UserId
   $current=[Security.Principal.WindowsIdentity]::GetCurrent()
   $info.account_ok = ($account -eq $current.Name -or $account -eq $current.User.Value -or ($account -eq $env:USERNAME -and $current.Name -eq ($env:USERDOMAIN+'\'+$env:USERNAME)))
  } catch {}
  $info.state=if(!$info.matches){'conflict'}elseif(!$info.enabled){'disabled'}elseif($info.kind -eq 'logon'){'logon'}elseif(!$info.account_ok -or !$info.valid -or !$info.repeat -or $info.kind -ne 'boot'){'mismatch'}else{'configured'}
 }
} catch {$info.state='unknown'}
$info | ConvertTo-Json -Compress
