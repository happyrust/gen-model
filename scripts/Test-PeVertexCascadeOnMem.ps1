#Requires -Version 7
<#
.SYNOPSIS
验证「删 `pe` 顶点会不会把挂在它身上的边一并带走」（ADR-072 D2 / 计划 §4.3-2，任务 t-468）。

.DESCRIPTION
回退到水位的数据面那一句是 `DELETE pe WHERE dbnum = X AND sesno > S`。计划 §4.3-2 的原话是
「`pe` 是图顶点，删它级联掉 `pe_owner` / `ref_rev` / `tubi_relate` 等挂在它身上的边——回退
恰好要这个级联」。这条脚本把那句话在 SurrealDB 4.0.2 上真跑一遍，顺带回答一个计划没问的
问题：级联带走的边里，**有没有本来该留着的**。

它起一个**全新的一次性 `memory` 实例**（不连任何项目库，退出前 kill 掉），所以带写。
只读的那一半在 `Measure-RollbackPredicateIndexes.ps1`，两者刻意分开：验收②的
「脚本只含 SELECT/EXPLAIN/INFO」钉的是那一个文件。

.EXAMPLE
pwsh -File scripts/Test-PeVertexCascadeOnMem.ps1
#>
[CmdletBinding()]
param(
    [string]$SurrealExe = $env:AIOS_SURREAL_EXE,
    [ValidateRange(0, 65535)][int]$Port = 0
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'Surreal4.ps1')
if (-not $SurrealExe) { throw '请设置 AIOS_SURREAL_EXE，指向官方 SurrealDB 4.0.2。' }
$exe = (Resolve-Path -LiteralPath $SurrealExe).Path
$version = (& $exe version) -join ' '
if ($LASTEXITCODE -ne 0) { throw '无法检查数据库版本。' }
Assert-Surreal4Version (($version.Trim() -split '\s+')[0])

$loopback = [Net.IPAddress]::Loopback
$listener = [Net.Sockets.TcpListener]::new($loopback, $Port)
try {
    $listener.Start()
    $Port = $listener.LocalEndpoint.Port
} finally { $listener.Stop() }

$endpoint = [UriBuilder]::new('http', $loopback.ToString(), $Port, 'sql').Uri
$invoke = Join-Path $PSScriptRoot 'Invoke-Surreal8009.ps1'
$user = [Guid]::NewGuid().ToString('N')
$pass = [Guid]::NewGuid().ToString('N')
function Invoke-Sql([string]$Sql) {
    if ($server.HasExited) { throw '独立测试实例已退出。' }
    $rows = & $invoke -Endpoint $endpoint -Namespace cascade -Database probe -User $user -Password $pass -Sql $Sql | ConvertFrom-Json
    foreach ($row in $rows) {
        if ($row.status -ne 'OK') { throw "执行失败: $($row.result)" }
    }
    $rows
}

$start = [Diagnostics.ProcessStartInfo]::new($exe)
$start.UseShellExecute = $false
$start.Environment['SURREAL_USER'] = $user
$start.Environment['SURREAL_PASS'] = $pass
$start.Environment.Remove('SURREAL_PATH') | Out-Null
foreach ($arg in 'start', '--log', 'warn', '--bind', "${loopback}:$Port", 'memory') {
    $start.ArgumentList.Add($arg)
}
$server = [Diagnostics.Process]::Start($start)
try {
    $ready = $false
    foreach ($_ in 1..40) {
        Start-Sleep -Milliseconds 250
        if ($server.HasExited) { break }
        try {
            Invoke-WebRequest -Uri ([Uri]::new($endpoint, '/health')) -TimeoutSec 1 -MaximumRedirection 0 | Out-Null
            $ready = $true
            break
        } catch { }
    }
    if (-not $ready) { throw "一次性 memory 实例未就绪（端口 $Port）" }
    Invoke-Sql 'DEFINE NAMESPACE cascade; USE NS cascade; DEFINE DATABASE probe; USE DB probe;' | Out-Null

    "# 删 pe 顶点的级联范围（一次性 mem 实例，SurrealDB $version)"
    ""

    # 夹具：一个属主 31 名下挂着两个孩子 30 / 33；30 还带一条 tubi_relate 出边与一条
    # ref_rev 入边。窗口只动 30（sesno 43），31 与 33 停在 41——这正是「Modified 元素的
    # 属主没进窗口」那一档。
    Invoke-Sql @"
DEFINE TABLE pe SCHEMALESS;
DEFINE TABLE pe_owner TYPE RELATION IN pe OUT pe SCHEMALESS;
DEFINE TABLE tubi_relate TYPE RELATION SCHEMALESS;
DEFINE TABLE ref_rev TYPE RELATION SCHEMALESS;
INSERT INTO pe [
  { id: pe:c30, dbnum: 8000, sesno: 43, noun: 'BRAN', owner: pe:o31 },
  { id: pe:c33, dbnum: 8000, sesno: 41, noun: 'BRAN', owner: pe:o31 },
  { id: pe:o31, dbnum: 8000, sesno: 41, noun: 'ZONE' }];
INSERT RELATION INTO pe_owner [
  { id: pe_owner:[pe:o31, 0], in: pe:c30, out: pe:o31 },
  { id: pe_owner:[pe:o31, 1], in: pe:c33, out: pe:o31 }];
INSERT RELATION INTO tubi_relate [{ id: tubi_relate:[pe:c30, 0], in: pe:c30, out: pe:o31 }];
INSERT RELATION INTO ref_rev [{ id: ref_rev:r1, in: pe:o31, out: pe:c30 }];
"@ | Out-Null

    function Show-State([string]$Label) {
        $rows = Invoke-Sql @"
SELECT VALUE <string>id FROM pe;
SELECT VALUE <string>id FROM pe_owner;
SELECT VALUE <string>id FROM tubi_relate;
SELECT VALUE <string>id FROM ref_rev;
"@
        "- **$Label**"
        "  - pe: $($rows[0].result -join ', ')"
        "  - pe_owner: $($rows[1].result -join ', ')"
        "  - tubi_relate: $($rows[2].result -join ', ')"
        "  - ref_rev: $($rows[3].result -join ', ')"
    }

    Show-State "删之前"
    Invoke-Sql "DELETE pe WHERE dbnum = 8000 AND sesno > 42;" | Out-Null
    "- 回退那一句：``DELETE pe WHERE dbnum = 8000 AND sesno > 42;``（只命中 pe:c30）"
    Show-State "删之后"

    ""
    $actual = Invoke-Sql @"
SELECT VALUE id FROM pe ORDER BY id;
SELECT VALUE id FROM pe_owner;
SELECT VALUE id FROM tubi_relate;
SELECT VALUE id FROM ref_rev;
"@
    if (($actual[0].result -join ',') -ne 'pe:c33,pe:o31' -or
        $actual[1].result.Count -ne 1 -or ($actual[1].result[0] -replace '\s', '') -ne 'pe_owner:[pe:o31,1]' -or
        $actual[2].result.Count -or $actual[3].result.Count) {
        throw '级联删除与预期不符，请核对上面的顶点与边。'
    }
    '验证通过。已删除 c30 及其关联边，c33 和属主成员边保留。'
}
finally {
    if ($server) {
        if (-not $server.HasExited) { $server.Kill(); $server.WaitForExit() }
        $server.Dispose()
    }
}
