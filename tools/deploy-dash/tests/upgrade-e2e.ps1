# 自动升级 · 命令行端到端（U3）：起两个真代理，用 deploy-dash.exe upgrade 跑完整端到端场景。
#
# 场景（-Scene）：
#   all           两台都从 v1 升到 v2：文件替换、退出码 0、两台有 history.jsonl
#   fail-first    独占锁住 A 目标文件：A 自动换回（journal 末行 rolled_back）、B 没动、退出码 1
#   nothing-to-do A 已是 v2、B 还是 v1：A 返回 nothing_to_do 不报错也不中断后续 B，B 成功升到 v2，CLI 退出码 0
#   rollback      先将 A 从 v1 升到 v2，再带签名下发 rollback 恢复 v1（can_rollback 变 false），随后二次回滚必被拒绝 409 nothing_to_rollback
#   upgrade-key   验证 deploy-dash.exe --agent upgrade-key 的生成 / 重复拒绝 / --id / --rotate / --disable / 互斥开关
#   no-key        免密钥（缺省）：不生成 upgrade.key，两台都从 v1 升到 v2；再推同版本断言 nothing_to_do 且没动文件
#   suite         依次运行以上 6 个场景（任一场景失败则脚本整体以退出码 1 退出）
#
# 用法：pwsh tests\upgrade-e2e.ps1 [-Scene all|fail-first|nothing-to-do|rollback|upgrade-key|no-key|suite]
# 端口缺省 18681–18682。
param(
    # tools/deploy-dash 目录；沙盒建在 <Root>\target\test-run\up-e2e（target 不进库）
    [string]$Root = (Split-Path $PSScriptRoot -Parent),
    # 两个 exe 所在的目录，缺省 <Root>\target\debug
    [string]$ExeDir = '',
    [int]$PortA = 18681,
    [int]$PortB = 18682,
    [ValidateSet('all', 'fail-first', 'nothing-to-do', 'rollback', 'upgrade-key', 'no-key', 'suite')]
    [string]$Scene = 'all'
)
$ErrorActionPreference = 'Stop'
if (-not $ExeDir) { $ExeDir = Join-Path $Root 'target\debug' }
$agentExe = Join-Path $ExeDir 'deploy-dash-agent.exe'
$panelExe = Join-Path $ExeDir 'deploy-dash.exe'
if (-not (Test-Path -LiteralPath $agentExe)) { throw "缺代理 exe：$agentExe（cargo build -p deploy-dash --bin deploy-dash-agent --features headless-agent）" }
if (-not (Test-Path -LiteralPath $panelExe)) { throw "缺面板 exe：$panelExe（cargo build -p deploy-dash --bin deploy-dash）" }

Add-Type -AssemblyName System.Security

$out = New-Object System.Collections.Generic.List[string]
function Say([string]$t) { [void]$script:out.Add($t); Write-Host $t }

function Get-Sha256Hex([byte[]]$bytes) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { ([BitConverter]::ToString($sha.ComputeHash($bytes)) -replace '-', '').ToLowerInvariant() } finally { $sha.Dispose() }
}

function Get-KeyId([string]$hexKey) {
    $bytes = [byte[]]::new(32)
    for ($i = 0; $i -lt 32; $i++) { $bytes[$i] = [Convert]::ToByte($hexKey.Substring($i * 2, 2), 16) }
    (Get-Sha256Hex $bytes).Substring(0, 8)
}

function Sign-UpgradeRequest([string]$hexKey, [string]$use, [string]$nonce, [byte[]]$bodyBytes) {
    $keyBytes = [byte[]]::new(32)
    for ($i = 0; $i -lt 32; $i++) { $keyBytes[$i] = [Convert]::ToByte($hexKey.Substring($i * 2, 2), 16) }
    $bodySha = Get-Sha256Hex $bodyBytes
    $text = "aios-upgrade-v1`n$use`n$nonce`n$bodySha"
    $hmac = [Security.Cryptography.HMACSHA256]::new($keyBytes)
    try {
        $sig = $hmac.ComputeHash([Text.Encoding]::UTF8.GetBytes($text))
        ([BitConverter]::ToString($sig) -replace '-', '').ToLowerInvariant()
    } finally {
        $hmac.Dispose()
    }
}

function Invoke-Cli([string]$Exe, [string[]]$ArgList, [string]$WorkDir, [string]$Tag) {
    $logOut = Join-Path $WorkDir "$Tag.out.log"
    $logErr = Join-Path $WorkDir "$Tag.err.log"
    $p = Start-Process -FilePath $Exe -ArgumentList $ArgList -Wait -PassThru -NoNewWindow -RedirectStandardOutput $logOut -RedirectStandardError $logErr
    $o = if (Test-Path -LiteralPath $logOut) { [IO.File]::ReadAllText($logOut, [Text.Encoding]::UTF8) } else { '' }
    $e = if (Test-Path -LiteralPath $logErr) { [IO.File]::ReadAllText($logErr, [Text.Encoding]::UTF8) } else { '' }
    [pscustomobject]@{ Code = [int]$p.ExitCode; Stdout = $o; Stderr = $e }
}

function New-Sandbox([string]$workDir, [string]$tag, [bool]$UpFails, [string]$InitContent = '', [string]$PkgVersion = 'v1', [string]$CreatedAt = '2026-11-12T09:37:05+08:00', [string]$CompVer = '0.1.44') {
    $r = Join-Path $workDir $tag
    New-Item -ItemType Directory -Force -Path (Join-Path $r 'bin') | Out-Null
    $content = if ($InitContent) { $InitContent } else { "old-$tag" }
    $bytes = [Text.Encoding]::UTF8.GetBytes($content)
    [IO.File]::WriteAllBytes((Join-Path $r 'bin\aios-database.exe'), $bytes)
    $oldSha = Get-Sha256Hex $bytes
    $rel = @"
{"name":"pkg","version":"$PkgVersion","channel":"rc","created_at":"$CreatedAt",
 "components":[{"id":"backend","title":"后端","version":"$CompVer","path":"bin/aios-database.exe","sha256":"$oldSha","dirty":false,"bytes":$($bytes.Length)}],
 "files":[{"path":"bin/aios-database.exe","bytes":$($bytes.Length),"sha256":"$oldSha"}]}
"@
    [IO.File]::WriteAllText((Join-Path $r 'release.json'), $rel)
    $upExit = if ($UpFails) { 4 } else { 0 }
    $script = @"
param([Parameter(Position=0)][string]`$Command = 'help', [string]`$Config = '', [switch]`$NoInit)
Write-Output "fake stack: `$Command"
if (`$Command -eq 'up') { Write-Output 'fake: starting'; exit $upExit }
if (`$Command -eq 'down') { Write-Output 'fake: stopping'; exit 0 }
exit 0
"@
    [IO.File]::WriteAllText((Join-Path $r 'stack.ps1'), $script)
    [IO.File]::WriteAllText((Join-Path $r 'stack.toml'), "[project]`nname = `"$tag`"`n")
    return $r
}

function Start-Agent([string]$root, [int]$port) {
    $p = Start-Process -FilePath $agentExe -ArgumentList @('--root', $root, '--listen', "127.0.0.1:$port") -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $root 'agent.out.log') -RedirectStandardError (Join-Path $root 'agent.err.log')
    $deadline = (Get-Date).AddSeconds(20)
    while ((Get-Date) -lt $deadline) {
        try {
            $r = Invoke-WebRequest "http://127.0.0.1:$port/v1/ping" -UseBasicParsing -TimeoutSec 2
            if ($r.StatusCode -eq 200) { return $p }
        } catch { Start-Sleep -Milliseconds 200 }
    }
    throw "代理没起来（端口 $port）：$((Get-Content (Join-Path $root 'agent.err.log') -Raw -ErrorAction SilentlyContinue))"
}

function Write-ServersToml([string]$storeDir, [array]$Targets) {
    New-Item -ItemType Directory -Force -Path $storeDir | Out-Null
    $prot = {
        param([string]$s, [string]$ent)
        $e = [Text.Encoding]::UTF8.GetBytes($ent)
        $c = [Security.Cryptography.ProtectedData]::Protect([Text.Encoding]::UTF8.GetBytes($s), $e, [Security.Cryptography.DataProtectionScope]::CurrentUser)
        'dpapi:' + [Convert]::ToBase64String($c)
    }
    $tokEnt = 'AiosDeployDash servers.toml token v1'
    $keyEnt = 'AiosDeployDash servers.toml upgrade-key v1'
    $nl = [Environment]::NewLine
    $lines = [System.Collections.Generic.List[string]]::new()
    $lines.Add('# 自动升级端到端测试用的存档（这个文件是本脚本造的）')
    $lines.Add('schema = 1')
    $order = 1
    foreach ($t in $Targets) {
        $lines.Add('')
        $lines.Add('[[server]]')
        $lines.Add('name = "' + $t.Name + '"')
        $lines.Add('address = "127.0.0.1"')
        $lines.Add('port = ' + $t.Port)
        $lines.Add('token = "' + (& $prot $t.Token $tokEnt) + '"')
        if ($t.Key) {
            $lines.Add('upgrade_key = "' + (& $prot $t.Key $keyEnt) + '"')
        } else {
            $lines.Add('upgrade_key = ""')
        }
        $lines.Add('note = "e2e"')
        $lines.Add('order = ' + $order)
        $order++
    }
    [IO.File]::WriteAllText((Join-Path $storeDir 'servers.toml'), ($lines -join $nl) + $nl, [Text.UTF8Encoding]::new($false))
}

function New-SourceV2([string]$workDir) {
    $src = Join-Path $workDir 'pkg-v2'
    New-Item -ItemType Directory -Force -Path (Join-Path $src 'bin') | Out-Null
    $newBytes = [Text.Encoding]::UTF8.GetBytes('new-backend-v2')
    [IO.File]::WriteAllBytes((Join-Path $src 'bin\aios-database.exe'), $newBytes)
    $newSha = Get-Sha256Hex $newBytes
    $srcRel = @"
{"name":"pkg","version":"v2","channel":"rc","created_at":"2026-11-13T09:00:00+08:00",
 "components":[{"id":"backend","title":"后端","version":"0.1.45","path":"bin/aios-database.exe","sha256":"$newSha","dirty":false,"bytes":$($newBytes.Length)}],
 "files":[{"path":"bin/aios-database.exe","bytes":$($newBytes.Length),"sha256":"$newSha"}]}
"@
    [IO.File]::WriteAllText((Join-Path $src 'release.json'), $srcRel)
    return [pscustomobject]@{ Dir = $src; Bytes = $newBytes; Sha = $newSha }
}

function Invoke-AgentApi([int]$port, [string]$tok, [string]$method, [string]$path, [string]$body = '', [string]$signKey = '', [string]$signUse = 'job') {
    $base = "http://127.0.0.1:$port"
    $h = @{ Authorization = "Bearer $tok"; 'X-Client' = 'deploy-dash-tests\upgrade-e2e' }
    [byte[]]$bodyBytes = if ($body) { [Text.Encoding]::UTF8.GetBytes($body) } else { [byte[]]@() }
    if ($signKey) {
        $nr = Invoke-WebRequest -Method POST -Uri "$base/v1/upgrade/nonce" -Headers $h -UseBasicParsing -SkipHttpErrorCheck
        if ($nr.StatusCode -ne 200) { throw "领取 nonce 失败（端口 $port）：HTTP $($nr.StatusCode) $($nr.Content)" }
        $nonce = ($nr.Content | ConvertFrom-Json).nonce
        $h['X-Upgrade-Key-Id'] = Get-KeyId $signKey
        $h['X-Upgrade-Nonce'] = $nonce
        $h['X-Upgrade-Signature'] = Sign-UpgradeRequest $signKey $signUse $nonce $bodyBytes
    }
    $a = @{ Method = $method; Uri = "$base$path"; Headers = $h; UseBasicParsing = $true; TimeoutSec = 20; SkipHttpErrorCheck = $true }
    if ($body) { $a['Body'] = [byte[]]$bodyBytes; $a['ContentType'] = 'application/json; charset=utf-8' }
    $r = Invoke-WebRequest @a
    $j = try { $r.Content | ConvertFrom-Json } catch { $null }
    [pscustomobject]@{ Status = [int]$r.StatusCode; Content = [string]$r.Content; Json = $j }
}

function Wait-AgentJob([int]$port, [string]$tok, [long]$jobId, [int]$secs = 30) {
    $deadline = (Get-Date).AddSeconds($secs)
    $last = $null
    do {
        $r = Invoke-AgentApi $port $tok 'GET' "/v1/jobs/$jobId"
        if ($r.Status -eq 200 -and $null -ne $r.Json) {
            $last = $r.Json
            if ($last.state -in @('done', 'failed', 'rejected')) { return $last }
        }
        Start-Sleep -Milliseconds 250
    } while ((Get-Date) -lt $deadline)
    return $last
}

function Run-Scene([string]$sceneName, [string]$work) {
    Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path $work | Out-Null
    Say ""
    Say "==================== 场景：$sceneName ===================="
    $bad = [System.Collections.Generic.List[string]]::new()

    if ($sceneName -eq 'upgrade-key') {
        $keyRoot = Join-Path $work 'panel-upgrade-key'
        New-Item -ItemType Directory -Force -Path $keyRoot | Out-Null
        $keyFile = Join-Path $keyRoot 'run\gui\upgrade.key'

        $r0 = Invoke-Cli $panelExe @('--agent', 'upgrade-key', '--root', $keyRoot, '--id') $work 'uk-init-id'
        Say "  初始 --id exit=$($r0.Code)"
        if ($r0.Code -eq 0) { $bad.Add("初始未生成密钥时 --id 应回非 0，实得 0") }

        $r1 = Invoke-Cli $panelExe @('--agent', 'upgrade-key', '--root', $keyRoot) $work 'uk-gen'
        Say "  首次生成 exit=$($r1.Code)"
        if ($r1.Code -ne 0) { $bad.Add("首次生成 upgrade-key 失败：exit=$($r1.Code) $($r1.Stderr)") }
        $hex1 = ($r1.Stdout -split "`r?`n" | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '^[0-9a-f]{64}$' } | Select-Object -First 1)
        if (-not $hex1) { $bad.Add("首次生成 stdout 未包含 64 位小写十六进制密钥") }
        if (-not (Test-Path -LiteralPath $keyFile)) { $bad.Add("首次生成后缺少 $keyFile") }

        $rDup = Invoke-Cli $panelExe @('--agent', 'upgrade-key', '--root', $keyRoot) $work 'uk-dup'
        Say "  重复不带 --rotate exit=$($rDup.Code)"
        if ($rDup.Code -eq 0) { $bad.Add("已存在密钥且不带 --rotate 时应拒绝（非 0），实得 0") }

        $rId1 = Invoke-Cli $panelExe @('--agent', 'upgrade-key', '--root', $keyRoot, '--id') $work 'uk-id1'
        $id1 = ($rId1.Stdout -split "`r?`n" | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '^[0-9a-f]{8}$' } | Select-Object -First 1)
        Say "  --id exit=$($rId1.Code) key_id=$id1"
        if ($rId1.Code -ne 0 -or -not $id1) { $bad.Add("--id 应返回 exit 0 与 8 位指纹") }
        if ($hex1 -and $id1 -and ($id1 -ne (Get-KeyId $hex1))) { $bad.Add("--id 返回 $id1 与密钥计算指纹 $(Get-KeyId $hex1) 不一致") }

        $rRot = Invoke-Cli $panelExe @('--agent', 'upgrade-key', '--root', $keyRoot, '--rotate') $work 'uk-rot'
        $hex2 = ($rRot.Stdout -split "`r?`n" | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '^[0-9a-f]{64}$' } | Select-Object -First 1)
        Say "  --rotate exit=$($rRot.Code)"
        if ($rRot.Code -ne 0 -or -not $hex2) { $bad.Add("--rotate 失败：exit=$($rRot.Code)") }
        if ($hex1 -and $hex2 -and ($hex1 -eq $hex2)) { $bad.Add("--rotate 必须生成新密钥") }

        $rId2 = Invoke-Cli $panelExe @('--agent', 'upgrade-key', '--root', $keyRoot, '--id') $work 'uk-id2'
        $id2 = ($rId2.Stdout -split "`r?`n" | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '^[0-9a-f]{8}$' } | Select-Object -First 1)
        if ($rId2.Code -ne 0 -or -not $id2 -or ($id1 -and $id2 -eq $id1)) { $bad.Add("轮换后 --id 未更新：$id1 -> $id2") }

        $rMix = Invoke-Cli $panelExe @('--agent', 'upgrade-key', '--root', $keyRoot, '--rotate', '--disable') $work 'uk-mix'
        if ($rMix.Code -eq 0) { $bad.Add("--rotate 与 --disable 同时给应报错（非 0）") }

        $rDis = Invoke-Cli $panelExe @('--agent', 'upgrade-key', '--root', $keyRoot, '--disable') $work 'uk-dis'
        Say "  --disable exit=$($rDis.Code)"
        if ($rDis.Code -ne 0) { $bad.Add("--disable 失败：exit=$($rDis.Code)") }
        if (Test-Path -LiteralPath $keyFile) { $bad.Add("--disable 后 $keyFile 应当已删除") }

        $rEnd = Invoke-Cli $panelExe @('--agent', 'upgrade-key', '--root', $keyRoot, '--id') $work 'uk-end'
        if ($rEnd.Code -eq 0) { $bad.Add("--disable 后 --id 应返回非 0") }

        if ($bad.Count -eq 0) { Say "  [$sceneName] 通过"; return $true }
        foreach ($m in $bad) { Say "  !! $m" }
        return $false
    }

    $src = New-SourceV2 $work
    if ($sceneName -eq 'nothing-to-do') {
        # A 预装的就是与 pkg-v2 完全一致的版本；B 还是旧版 v1
        $rootA = New-Sandbox $work 'sandbox-a' $false 'new-backend-v2' 'v2' '2026-11-13T09:00:00+08:00' '0.1.45'
        $rootB = New-Sandbox $work 'sandbox-b' $false
    } else {
        $rootA = New-Sandbox $work 'sandbox-a' $false
        $rootB = New-Sandbox $work 'sandbox-b' $false
    }
    Say "  A=$rootA"
    Say "  B=$rootB"

    $lockA = $null
    if ($sceneName -eq 'fail-first') {
        $lockA = [IO.File]::Open((Join-Path $rootA 'bin\aios-database.exe'), 'Open', 'ReadWrite', 'None')
        Say "  已独占打开 A 的 bin\aios-database.exe（换文件会失败）"
    }

    $pa = $null; $pb = $null
    $needB = ($sceneName -ne 'rollback')
    Say "== 起代理 =="
    $pa = Start-Agent $rootA $PortA
    if ($needB) { $pb = Start-Agent $rootB $PortB }
    Say "  A pid=$($pa.Id)$(if ($pb) { "  B pid=$($pb.Id)" })"

    try {
        # no-key 场景：不生成升级密钥（免密钥是缺省）
        $noKey = ($sceneName -eq 'no-key')
        $keyA = ''
        if (-not $noKey) {
            $keyA = (& $agentExe upgrade-key --root $rootA 2>&1 | Select-String -Pattern '^[0-9a-f]{64}$').ToString().Trim()
            if ($keyA.Length -ne 64) { throw "A 密钥没生成：$($keyA.Length)" }
        }
        $tokA = (& $agentExe show-token --root $rootA).Trim()
        $targets = @(@{ Name = '甲'; Port = $PortA; Token = $tokA; Key = $keyA })

        if ($needB) {
            $keyB = ''
            if (-not $noKey) {
                $keyB = (& $agentExe upgrade-key --root $rootB 2>&1 | Select-String -Pattern '^[0-9a-f]{64}$').ToString().Trim()
                if ($keyB.Length -ne 64) { throw "B 密钥没生成：$($keyB.Length)" }
            }
            $tokB = (& $agentExe show-token --root $rootB).Trim()
            $targets += @{ Name = '乙'; Port = $PortB; Token = $tokB; Key = $keyB }
        }

        $store = Join-Path $work 'store'
        Write-ServersToml $store $targets

        if ($noKey) {
            # 免密钥：inventory 的 enabled 应等于 managed，key_id 为空
            $inv0 = Invoke-AgentApi $PortA $tokA 'GET' '/v1/upgrade/inventory'
            Say "  A inventory: enabled=$($inv0.Json.enabled) managed=$($inv0.Json.managed) key_id='$($inv0.Json.key_id)'"
            if ([string]$inv0.Json.key_id) { $bad.Add("no-key 场景不该有密钥指纹，实得 '$($inv0.Json.key_id)'") }
            if ([bool]$inv0.Json.enabled -ne [bool]$inv0.Json.managed) { $bad.Add("enabled 应等于 managed（enabled=$($inv0.Json.enabled) managed=$($inv0.Json.managed)）") }

            Say "== 免密钥跑 upgrade --all --yes --json =="
            $r1 = Invoke-Cli $panelExe @('upgrade', '--source', $src.Dir, '--all', '--yes', '--json', '--no-agent', '--store', $store, '--wait-idle', '5') $work 'cli-nokey'
            Say "  第一次退出码=$($r1.Code)"
            if ($r1.Stderr.Trim()) { Say "  stderr：$($r1.Stderr.Trim())" }
            if ($r1.Code -ne 0) { $bad.Add("免密钥升级期望退出码 0，实得 $($r1.Code)：$($r1.Stdout)") }
            $aNow = [IO.File]::ReadAllText((Join-Path $rootA 'bin\aios-database.exe'))
            $bNow = [IO.File]::ReadAllText((Join-Path $rootB 'bin\aios-database.exe'))
            if ($aNow -ne 'new-backend-v2') { $bad.Add("免密钥：A 应换成 new-backend-v2，实得「$aNow」") }
            if ($bNow -ne 'new-backend-v2') { $bad.Add("免密钥：B 应换成 new-backend-v2，实得「$bNow」") }
            $aHist = Join-Path $rootA 'run\gui\upgrade\history.jsonl'
            $bHist = Join-Path $rootB 'run\gui\upgrade\history.jsonl'
            if (-not (Test-Path $aHist) -or -not (Test-Path $bHist)) { $bad.Add('免密钥：两台都该有升级历史') }
            $histLinesBefore = if (Test-Path $aHist) { @(Get-Content $aHist -Encoding utf8 | Where-Object { $_.Trim() }).Count } else { 0 }
            $appliedBefore = @(Get-ChildItem (Join-Path $rootA 'run\gui\upgrade\applied') -Directory -ErrorAction SilentlyContinue).Count
            Say "  A 第一次之后：历史 $histLinesBefore 行，应用目录 $appliedBefore 个"

            # 再推一次同版本：应回 nothing_to_do，且服务没停、文件没动
            Say "== 再推同版本（应 nothing_to_do） =="
            $r2 = Invoke-Cli $panelExe @('upgrade', '--source', $src.Dir, '--all', '--yes', '--json', '--no-agent', '--store', $store, '--wait-idle', '5') $work 'cli-nokey-again'
            Say "  第二次退出码=$($r2.Code)"
            if ($r2.Stderr.Trim()) { Say "  stderr：$($r2.Stderr.Trim())" }
            if ($r2.Code -ne 0) { $bad.Add("再推同版本期望退出码 0，实得 $($r2.Code)：$($r2.Stdout)") }
            $jsonLine2 = ($r2.Stdout -split "`r?`n" | Select-String -Pattern '^\{' | Select-Object -First 1)
            $parsed2 = if ($jsonLine2) { $jsonLine2.ToString() | ConvertFrom-Json } else { $null }
            if ($parsed2) {
                foreach ($s in $parsed2.servers) { Say "    $($s.name): skipped=$($s.skipped) reportOutcome=$($s.report.outcome)" }
                $wrong = @($parsed2.servers | Where-Object { -not $_.skipped -and $_.report.outcome -ne 'nothing_to_do' })
                if ($wrong.Count -gt 0) { $bad.Add("同版本再推应全是 nothing_to_do，实得：$(($wrong | ForEach-Object { "$($_.name)=$($_.report.outcome)" }) -join '、')") }
            } else {
                $bad.Add("再推同版本 CLI 没输出 JSON：$($r2.Stdout)")
            }
            if ([IO.File]::ReadAllText((Join-Path $rootA 'bin\aios-database.exe')) -ne 'new-backend-v2') { $bad.Add('再推同版本后 A 的文件不该变') }
            # `nothing_to_do` 不写历史、不建应用目录：行数应与第一次之后相同
            if (Test-Path $aHist) {
                $linesA = @(Get-Content $aHist -Encoding utf8 | Where-Object { $_.Trim() })
                Say "  A 历史行数：$($linesA.Count)"
                if ($linesA.Count -ne $histLinesBefore) {
                    $bad.Add("nothing_to_do 不该写历史：第一次之后 $histLinesBefore 行，现在 $($linesA.Count) 行")
                }
                $aApplied = @(Get-ChildItem (Join-Path $rootA 'run\gui\upgrade\applied') -Directory -ErrorAction SilentlyContinue)
                if ($aApplied.Count -ne $appliedBefore) { $bad.Add("nothing_to_do 不该建应用目录：之前 $appliedBefore 个，现在 $($aApplied.Count) 个") }
            } else {
                $bad.Add('A 缺升级历史')
            }
        } elseif ($sceneName -eq 'rollback') {
            # 第一步：先升甲到 v2
            $rUp = Invoke-Cli $panelExe @('upgrade', '--source', $src.Dir, '--servers', '甲', '--yes', '--json', '--no-agent', '--store', $store, '--wait-idle', '5') $work 'cli-rb-up'
            Say "  先升甲 exit=$($rUp.Code)"
            if ($rUp.Code -ne 0) { $bad.Add("rollback 前置升级甲失败：exit=$($rUp.Code) $($rUp.Stdout) $($rUp.Stderr)") }
            $aMid = [IO.File]::ReadAllText((Join-Path $rootA 'bin\aios-database.exe'))
            if ($aMid -ne 'new-backend-v2') { $bad.Add("前置升级后 A 应为 new-backend-v2，实得「$aMid」") }

            $inv1 = Invoke-AgentApi $PortA $tokA 'GET' '/v1/upgrade/inventory'
            if ($inv1.Status -ne 200 -or -not [bool]$inv1.Json.can_rollback) { $bad.Add("升级后 inventory.can_rollback 应为 true（实际：$($inv1.Content)）") }

            # 第二步：带签名下发第一次 rollback
            $rbBody = '{"kind":"rollback","confirm":true,"args":{"upgrade":{}}}'
            $rb1 = Invoke-AgentApi $PortA $tokA 'POST' '/v1/jobs' $rbBody $keyA 'job'
            Say "  第一次 rollback POST status=$($rb1.Status)"
            if ($rb1.Status -ne 202) {
                $bad.Add("第一次 rollback 应回 202，实得 $($rb1.Status) $($rb1.Content)")
            } else {
                $done1 = Wait-AgentJob $PortA $tokA ([long]$rb1.Json.job_id) 30
                $out1 = $done1.result.upgrade.outcome
                Say "  第一次 rollback 完成：state=$($done1.state) exit=$($done1.exit_code) outcome=$out1"
                if ($done1.state -ne 'done' -or $done1.exit_code -ne 0 -or $out1 -ne 'ok') {
                    $bad.Add("第一次 rollback 结果异常：state=$($done1.state) exit=$($done1.exit_code) outcome=$out1 msg=$($done1.message)")
                }
            }
            $aAfter = [IO.File]::ReadAllText((Join-Path $rootA 'bin\aios-database.exe'))
            if ($aAfter -ne 'old-sandbox-a') { $bad.Add("第一次 rollback 后 A 应恢复 old-sandbox-a，实得「$aAfter」") }

            $inv2 = Invoke-AgentApi $PortA $tokA 'GET' '/v1/upgrade/inventory'
            if ($inv2.Status -ne 200 -or [bool]$inv2.Json.can_rollback) { $bad.Add("唯一备份回滚完后 inventory.can_rollback 应为 false") }

            # 第三步：二次回滚必须被拒绝 409 nothing_to_rollback
            $rb2 = Invoke-AgentApi $PortA $tokA 'POST' '/v1/jobs' $rbBody $keyA 'job'
            $rb2Err = if ($rb2.Json) { [string]$rb2.Json.error } else { '' }
            Say "  第二次 rollback POST status=$($rb2.Status) error=$rb2Err"
            if ($rb2.Status -ne 409 -or $rb2Err -ne 'nothing_to_rollback') {
                $bad.Add("二次回滚期望 409 nothing_to_rollback，实得 HTTP $($rb2.Status) error=$rb2Err body=$($rb2.Content)")
            }
            $aAfter2 = [IO.File]::ReadAllText((Join-Path $rootA 'bin\aios-database.exe'))
            if ($aAfter2 -ne 'old-sandbox-a') { $bad.Add("二次回滚被拒后 A 应仍为 old-sandbox-a，实得「$aAfter2」") }
        } else {
            Say "== 跑 upgrade --all --yes --json =="
            $cliRes = Invoke-Cli $panelExe @('upgrade', '--source', $src.Dir, '--all', '--yes', '--json', '--no-agent', '--store', $store, '--wait-idle', '5') $work 'cli'
            $code = $cliRes.Code
            Say "  退出码=$code"
            $jsonLine = ($cliRes.Stdout -split "`r?`n" | Select-String -Pattern '^\{' | Select-Object -First 1)
            $parsed = if ($jsonLine) { $jsonLine.ToString() | ConvertFrom-Json } else { $null }
            if ($parsed) {
                Say "  解析：$($parsed.servers.Count) 台"
                foreach ($s in $parsed.servers) { Say "    $($s.name): skipped=$($s.skipped) outcome='$($s.outcome)' reportOutcome='$($s.report.outcome)'" }
            } else {
                Say "  stdout：$($cliRes.Stdout)"
            }
            if ($cliRes.Stderr.Trim()) { Say "  stderr：$($cliRes.Stderr.Trim())" }

            if ($lockA) { $lockA.Dispose(); $lockA = $null; Say "  已松开 A 的文件锁" }
            $aNow = [IO.File]::ReadAllText((Join-Path $rootA 'bin\aios-database.exe'))
            $bNow = [IO.File]::ReadAllText((Join-Path $rootB 'bin\aios-database.exe'))
            $aHist = Join-Path $rootA 'run\gui\upgrade\history.jsonl'
            $bHist = Join-Path $rootB 'run\gui\upgrade\history.jsonl'

            if ($sceneName -eq 'all') {
                if ($code -ne 0) { $bad.Add("期望退出码 0，实得 $code") }
                if ($aNow -ne 'new-backend-v2') { $bad.Add("A 应换成新内容，实得「$aNow」") }
                if ($bNow -ne 'new-backend-v2') { $bad.Add("B 应换成新内容，实得「$bNow」") }
                if (-not (Test-Path $aHist) -or -not (Test-Path $bHist)) { $bad.Add('两台都该有历史') }
            } elseif ($sceneName -eq 'nothing-to-do') {
                if ($code -ne 0) { $bad.Add("NothingToDo 场景期望退出码 0，实得 $code") }
                if ($aNow -ne 'new-backend-v2') { $bad.Add("A 应保持 new-backend-v2，实得「$aNow」") }
                if ($bNow -ne 'new-backend-v2') { $bad.Add("A NothingToDo 不应中断后续服务器 B，但 B 实得「$bNow」") }
                if (-not (Test-Path $bHist)) {
                    $bad.Add('B 必须有升级历史')
                } else {
                    $lastB = (Get-Content $bHist -Tail 1 -Encoding utf8) | ConvertFrom-Json
                    if ($lastB.outcome -ne 'ok') { $bad.Add("B 最后一条历史应为 ok，实得 $($lastB.outcome)") }
                }
                if ($parsed -and $parsed.servers.Count -ge 2) {
                    $sa = $parsed.servers[0]; $sb = $parsed.servers[1]
                    if ($sa.skipped) { $bad.Add('A 不应标 skipped') }
                    if ($sa.report -and $sa.report.outcome -ne 'nothing_to_do') { $bad.Add("A 报告应为 nothing_to_do，实得 $($sa.report.outcome)") }
                    if ($sb.skipped) { $bad.Add('B 不应被跳过') }
                    if ($sb.report -and $sb.report.outcome -ne 'ok') { $bad.Add("B 报告应为 ok，实得 $($sb.report.outcome)") }
                } else {
                    $bad.Add('CLI --json 未输出两台结果')
                }
            } else {
                # fail-first
                if ($code -ne 1) { $bad.Add("期望退出码 1，实得 $code") }
                if ($aNow -ne 'old-sandbox-a') { $bad.Add("A 应还是旧内容，实得「$aNow」") }
                if ($bNow -ne 'old-sandbox-b') { $bad.Add("B 不该被动，实得「$bNow」") }
                $aJrn = @(Get-ChildItem (Join-Path $rootA 'run\gui\upgrade\applied') -Directory -ErrorAction SilentlyContinue)
                if ($aJrn.Count -gt 0) {
                    $jf = Join-Path $aJrn[0].FullName 'journal.jsonl'
                    if (Test-Path $jf) {
                        $ops = @((Get-Content $jf -Encoding utf8) | ForEach-Object { ($_ | ConvertFrom-Json).op })
                        Say "  A 日志 ops：$($ops -join ' → ')"
                        if ($ops[-1] -ne 'rolled_back') { $bad.Add("A 日志最后一行该是 rolled_back，实得 $($ops[-1])") }
                    } else { $bad.Add('A 缺 journal.jsonl') }
                } else {
                    $bad.Add('A 缺 applied 日志目录')
                }
                if (Test-Path $aHist) {
                    $lastA = (Get-Content $aHist -Tail 1 -Encoding utf8) | ConvertFrom-Json
                    Say "  A 最后一条：outcome=$($lastA.outcome) failed_step=$($lastA.failed_step) message=$($lastA.message)"
                    if ($lastA.outcome -eq 'ok') { $bad.Add('A 不该报 ok') }
                } else {
                    $bad.Add('A 缺 history.jsonl')
                }
                if (Test-Path $bHist) { $bad.Add('B 不该有历史（一台没成就该停下，不该碰第二台）') }
            }
        }
    } finally {
        if ($lockA) { try { $lockA.Dispose() } catch {} }
        foreach ($p in @($pa, $pb)) {
            if ($p -and -not $p.HasExited) {
                Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
                try { $p.WaitForExit(3000) | Out-Null } catch {}
            }
        }
    }

    if ($bad.Count -eq 0) {
        Say "  [$sceneName] 通过"
        return $true
    }
    foreach ($m in $bad) { Say "  !! $m" }
    return $false
}

$workRoot = Join-Path $Root 'target\test-run\up-e2e'
$scenesToRun = if ($Scene -eq 'suite') { @('all', 'fail-first', 'nothing-to-do', 'rollback', 'upgrade-key', 'no-key') } else { @($Scene) }
$allPassed = $true
$failedScenes = @()

try {
    foreach ($sc in $scenesToRun) {
        $subWork = if ($Scene -eq 'suite') { Join-Path $workRoot $sc } else { $workRoot }
        $okScene = Run-Scene $sc $subWork
        if (-not $okScene) {
            $allPassed = $false
            $failedScenes += $sc
        }
    }
} finally {
    New-Item -ItemType Directory -Force -Path $workRoot | Out-Null
    $out | Set-Content (Join-Path $workRoot 'run.log') -Encoding utf8
}

Write-Host ""
if ($allPassed) {
    Write-Host "== 全部通过（$($scenesToRun -join ', ')）" -ForegroundColor Green
    exit 0
} else {
    Write-Host "== 有失败场景：$($failedScenes -join ', ')" -ForegroundColor Red
    exit 1
}
