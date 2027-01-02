$ErrorActionPreference='Stop'
. (Join-Path $PSScriptRoot 'SuitePortable.ps1')
function Test-Reading([string]$Spec,[string]$Before,[string]$After,[bool]$Pass) {
    $log = $Before + [Environment]::NewLine + "VERIFY-SAVED-BEGIN" + [Environment]::NewLine + $After + [Environment]::NewLine + 'VERIFY-SAVED-END'
    $errorList = @(Get-SuiteSavedEvidenceError -Spec $Spec -LogText $log)
    if (($errorList.Count -eq 0) -ne $Pass) { throw "结果不符 $Spec / $After / $errorList" }
    $script:checks++
}
$checks=0
foreach ($portable in @($false,$true)) {
    $prefix = if ($portable) { '/TRIAL-A' } else { '/AIOS-SUITE' }
    $branch = if ($portable) { 'portable/cases/connect_bran_reparent' } else { 'connect/bran_reparent' }
    $room = if ($portable) { 'portable/cases/room_' } else { 'room/' }
    foreach ($leg in 'apply','restore') {
        $restoring = $leg -eq 'restore'
        $owner = if ($restoring) { 'BRAN-S' } else { 'BRAN-NEW' }
        $ref = "Ref =24384/103781" + [Environment]::NewLine + "Name $prefix-BRAN-S-M5"
        $parent = "Ref =24384/103776" + [Environment]::NewLine + "Name $prefix-$owner"
        $pair = $ref + [Environment]::NewLine + $parent
        $spec = $branch + "_$leg.mac@8000"
        Test-Reading $spec $pair $pair $true
        Test-Reading $spec $pair ($pair.Replace('103781','110493')) $false
        Test-Reading $spec $pair ($pair + '-WRONG') $false
        $east = if ($restoring) { 8703 } else { 16703 }
        $pos = @('Ref =24384/110463',"Name $prefix-EQ-RM","Position E $($east)mm N 10861mm U 6580mm WRT /*") -join [Environment]::NewLine
        $spec = $room + "member_move_$leg.mac"
        Test-Reading $spec '' $pos $true
        Test-Reading $spec $pos ($pos.Replace('6580','1000')) $false
        Test-Reading $spec $pos '' $false
        Test-Reading $spec $pos ($pos.Replace(' U 6580mm','')) $false
        $west = if ($restoring) { 150 } else { 350 }
        $pos = @('Ref =24384/103792',"Name $prefix-RM-R201-P1-V2","Position W $($west)mm N 150mm U 0mm",'Ref =24384/103793',"Name $prefix-RM-R201-P1-V3","Position E -$west S 150 U 0") -join [Environment]::NewLine
        $spec = $room + "pave_move_$leg.mac@primary"
        $before = $pos.Replace("W $west", "W $(500 - $west)").Replace("E -$west", "E -$(500 - $west)")
        Test-Reading $spec '' $pos $false
        Test-Reading $spec $before $pos $true
        Test-Reading $spec $pos $pos $false
        Test-Reading $spec ($before + [Environment]::NewLine + $before) $pos $false
        Test-Reading $spec ($before.Replace('U 0mm','U 0mm WRT /*')) $pos $false
        Test-Reading $spec ($before.Replace(' U 0mm','').Replace(' U 0','')) $pos $true
        Test-Reading $spec $before ($pos.Replace('103792','110494')) $false
        Test-Reading $spec $before ($pos.Replace('103793','110495')) $false
        Test-Reading $spec ($before.Replace('V3','V4')) $pos $false
        Test-Reading $spec $before ($pos.Replace('U 0mm','U 0mm WRT /*')) $false
        Test-Reading $spec $before ($pos.Replace("W $($west)mm N 150mm U 0mm",'E 8803mm N 10975mm U 6570mm')) $false
        Test-Reading $spec $before ($pos.Replace('V3','V2')) $false
        Test-Reading $spec $before ($pos.Replace('103793','103792')) $false
        Test-Reading $spec $before ($pos.Replace(' U 0mm','').Replace(' U 0','')) $true
        Test-Reading $spec $before ($pos.Replace(' U 0mm',' U 6570mm')) $false
        Test-Reading $spec $before ($pos.Replace('S 150 U 0','N 150 U 0')) $false
        if (-not (Get-SuiteSavedEvidenceError -Spec $spec -LogText $pos)) { throw '必须拒绝无保存后回读段的旧日志' }
        $checks++
    }
}
if (Get-SuiteSavedEvidenceError -Spec 'create/box_apply.mac' -LogText '') { throw '普通宏不受影响' }
Write-Output "Saved evidence checks passed $checks"
