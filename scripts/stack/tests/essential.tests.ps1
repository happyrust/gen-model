# 必备数据（SYST 等）这一步：归类对不对、该等的等、不该等的不白等、过和没过各怎么说、状态文档与冒烟多出来的那一项。
# 后端的应答全是假的，不起进程、不碰端口。

$script:EdSaid = New-Object System.Collections.ArrayList
function Say([string]$Text = '', [string]$Color = '') { [void]$script:EdSaid.Add($Text) }
function Start-Sleep { param([double]$Milliseconds = 0, [double]$Seconds = 0) }
function Test-Guards($Cfg, $State) { return '' }

function Health([string]$Json) { return (ConvertFrom-JsonSafe $Json) }

# 健康检查里 essential_data 一格的几种样子（其余的格只留冒烟要看的那几个）。
$script:EdShell = '{"status":"__STATUS__","http":{"bind_addr":"127.0.0.1:51022"},"sul_db":{"connected":true},"mdb_closure":{"status":"ok"},"blocking_conditions":[__BLOCK__],"degraded_sections":[]__ED__}'
function New-EdHealth([string]$Essential, [string]$Status = 'ok', [string]$Block = '') {
    $ed = ''
    if ($Essential) { $ed = ',"essential_data":' + $Essential }
    return $script:EdShell.Replace('__STATUS__', $Status).Replace('__BLOCK__', $Block).Replace('__ED__', $ed)
}
$script:EdLibComm = '{"dbnum":8190,"db_type":"COMM","project":"AvevaMarineSample","file":"amscom","target_sesno":1,"file_sesno":1,"applied_sesno":1,"state":"current","attempts":0,"reason":""}'
$script:EdReady = New-EdHealth ('{"verdict":"ready","reason":"","settled_at":"2026-11-26T17:20:11+08:00","waited_ms":10840,"total":2,"reached":2,"failed":0,"behind":0,"libraries":[' + $script:EdLibComm + ',{"dbnum":8191,"db_type":"SYST","project":"AvevaMarineSample","file":"amssys","target_sesno":1512,"file_sesno":1512,"applied_sesno":1512,"state":"current","attempts":0,"reason":""}]}')
$script:EdBehind = New-EdHealth ('{"verdict":"ready","reason":"","settled_at":"2026-11-26T17:20:11+08:00","waited_ms":10840,"total":2,"reached":2,"failed":0,"behind":1,"libraries":[' + $script:EdLibComm + ',{"dbnum":8191,"db_type":"SYST","project":"AvevaMarineSample","file":"amssys","target_sesno":1512,"file_sesno":1520,"applied_sesno":1512,"state":"behind","attempts":0,"reason":"增量同步关着，文件的新会话还没入库"}]}')
$script:EdLoading = New-EdHealth ('{"verdict":"loading","reason":"还在入库：SYST 8191（running）","settled_at":null,"waited_ms":null,"total":2,"reached":1,"failed":0,"behind":0,"libraries":[' + $script:EdLibComm + ',{"dbnum":8191,"db_type":"SYST","project":"AvevaMarineSample","file":"amssys","target_sesno":1512,"file_sesno":1512,"applied_sesno":0,"state":"running","attempts":0,"reason":""}]}')
$script:EdFailed = New-EdHealth ('{"verdict":"failed","reason":"SYST 8191：入库失败 3 次，已停止自动重试：文件被占用","settled_at":"2026-11-26T17:21:40+08:00","waited_ms":52000,"total":2,"reached":1,"failed":1,"behind":0,"libraries":[' + $script:EdLibComm + ',{"dbnum":8191,"db_type":"SYST","project":"AvevaMarineSample","file":"amssys","target_sesno":1512,"file_sesno":1512,"applied_sesno":1456,"state":"failed","attempts":3,"reason":"入库失败 3 次，已停止自动重试：文件被占用"}]}') 'degraded' '"essential_data"'
$script:EdOff = New-EdHealth '{"verdict":"off","reason":"读透形态不入库，必备数据直接读库文件"}'
$script:EdAbsent = New-EdHealth ''
$script:EdOdd = New-EdHealth '{"verdict":"partly","reason":""}'
$script:EdCfg = @{ Name = 'ed-test'; Backend = @{ Port = 51022 } }

Test '归类：全部入库 / 还在入库 / 没有全部入库 / 不适用 / 老后端没有这一格 / 设置模式 / 没应答 / 不认识的结论' {
    $cases = @(
        @{ Want = 'unknown'; Json = '' }
        @{ Want = 'setup'; Json = '{"mode":"setup"}' }
        @{ Want = 'absent'; Json = $script:EdAbsent }
        @{ Want = 'ready'; Json = $script:EdReady }
        @{ Want = 'ready'; Json = $script:EdBehind }
        @{ Want = 'loading'; Json = $script:EdLoading }
        @{ Want = 'failed'; Json = $script:EdFailed }
        @{ Want = 'off'; Json = $script:EdOff }
        @{ Want = 'unknown'; Json = $script:EdOdd }
    )
    foreach ($c in $cases) {
        $ed = Get-EssentialDataKind (Health $c.Json)
        Assert-Equal $c.Want $ed.Kind "健康检查 $($c.Json)"
    }
    $ed = Get-EssentialDataKind (Health $script:EdReady)
    Assert-Equal '2/2/0/0' "$($ed.Total)/$($ed.Reached)/$($ed.Failed)/$($ed.Behind)" '计数读对了'
    Assert-Equal 'SYST 8191 到会话 1512' $ed.Syst '读出了 SYST 的水位'
    Assert-Match $ed.Text '2 个库都入到了文件的最新会话' '全部入库：说了几个库'
    Assert-Match $ed.Text 'SYST 8191 到会话 1512' '全部入库：带上 SYST 的水位'
    Assert-Equal 0 @($ed.Open).Count '全部入库：没有还没到位的库'
    Assert-Equal 2 @($ed.Libraries).Count '逐库都读出来了'

    $ed = Get-EssentialDataKind (Health $script:EdBehind)
    Assert-Match $ed.Text '还没跟上' '启动之后文件又长了：说一句，但仍算全部入库'
    Assert-Match $ed.Text '不算没入库' '说清这不算没入库'
    Assert-Equal 0 @($ed.Open).Count '跟得慢的库不列进「还没到位」'

    $ed = Get-EssentialDataKind (Health $script:EdLoading)
    Assert-Match $ed.Text '2 个库里到了 1 个' '还在入库：说了进度'
    Assert-Equal 8191 @($ed.Open)[0].Dbnum '还在入库：列出还没到位的库'
    $ed = Get-EssentialDataKind (Health (New-EdHealth '{"verdict":"loading","reason":"等首轮重扫","total":0,"reached":0,"failed":0,"behind":0,"libraries":[]}'))
    Assert-Match $ed.Text '还没扫完工程目录' '还没扫到库的时候不说「0 个库里到了 0 个」'

    $ed = Get-EssentialDataKind (Health $script:EdFailed)
    Assert-Match $ed.Text '没有全部入库' '没有全部入库：话说对'
    Assert-Match $ed.Reason '文件被占用' '原样带出后端给的原因'
    Assert-Equal '8191/failed/3' "$(@($ed.Open)[0].Dbnum)/$(@($ed.Open)[0].State)/$(@($ed.Open)[0].Attempts)" '点名是哪个库、什么状态、失败几次'

    $ed = Get-EssentialDataKind (Health $script:EdOff)
    Assert-Match $ed.Text '读透形态不入库' '不适用：带出后端说的缘由'
    $ed = Get-EssentialDataKind (Health $script:EdOdd)
    Assert-Match $ed.Text 'partly' '不认识的结论：原样说出来'
}

Test '算不算过：全部入库、不适用、老后端、设置模式不拦；没有全部入库、到点还在入库、问不到都算没过' {
    foreach ($kind in 'ready', 'off', 'absent', 'setup') { Assert-Equal $true (Test-EssentialDataOk @{ Kind = $kind }) "$kind 不拦" }
    foreach ($kind in 'failed', 'loading', 'unknown') { Assert-Equal $false (Test-EssentialDataOk @{ Kind = $kind }) "$kind 算没过" }
    Assert-Equal $true (Test-EssentialDataOk (Get-EssentialDataKind (Health $script:EdBehind))) '启动之后文件又长了、还没跟上：不拦'
}

# 让 Wait-EssentialData 依次看到给定的几种情况（最后一种一直重复），数它问了几次。
function Invoke-EdWait([string[]]$Kinds, [int]$TimeoutSec = 300) {
    $script:EdQueue = New-Object System.Collections.Queue
    foreach ($k in $Kinds) { $script:EdQueue.Enqueue($k) }
    $script:EdAsked = 0
    function Get-EssentialDataState($Cfg) {
        $script:EdAsked += 1
        $kind = $script:EdQueue.Peek()
        if ($script:EdQueue.Count -gt 1) { $kind = $script:EdQueue.Dequeue() }
        return @{ Kind = $kind; Text = "假的：$kind"; Reason = ''; Total = 17; Reached = 3; Failed = 0; Behind = 0; Libraries = @(); Open = @(); Syst = ''; WaitedSec = 0 }
    }
    $fakeCfg = @{ Timeouts = @{ EssentialSec = $TimeoutSec }; Guard = @{ AbortCommitFreeGb = 0; MaxBackendGb = 0 } }
    $script:EdSaid.Clear()
    $ed = Wait-EssentialData $fakeCfg @{}
    return @{ Kind = $ed.Kind; Asked = $script:EdAsked; Said = ($script:EdSaid -join "`n") }
}

Test '等待：还在入库就等到出结论；没入成、不适用、老后端、设置模式一问就回；后端一时没应答接着问' {
    $r = Invoke-EdWait @('loading', 'loading', 'ready')
    Assert-Equal 'ready/3' "$($r.Kind)/$($r.Asked)" '还在入库：等到入完为止'
    Assert-Match $r.Said '等必备数据（SYST 等）入库' '等的时候说了在等什么'
    Assert-Match $r.Said '最多等 300 秒' '说了最多等多久'
    Assert-Equal 1 @($r.Said -split "`n").Count '等的那句话只说一次'

    $r = Invoke-EdWait @('ready')
    Assert-Equal 'ready/1' "$($r.Kind)/$($r.Asked)" '重启时库已是最新：一问就回'
    Assert-Equal '' $r.Said '不用等就不说「等」'

    foreach ($kind in 'failed', 'off', 'absent', 'setup') {
        $r = Invoke-EdWait @($kind)
        Assert-Equal "$kind/1" "$($r.Kind)/$($r.Asked)" "${kind}：等多久都不会变，一问就回"
    }

    $r = Invoke-EdWait @('unknown', 'loading', 'failed')
    Assert-Equal 'failed/3' "$($r.Kind)/$($r.Asked)" '后端一时没应答：接着问，问到结论为止'
}

Test '等待：一直在入库、一直问不到，到点才放弃，原样返回' {
    # 真的钟：把上限设成 1 秒，问到超时为止
    foreach ($kind in 'loading', 'unknown') {
        $r = Invoke-EdWait @($kind) 1
        Assert-Equal $kind $r.Kind "$kind 到点返回原样"
        Assert-True ($r.Asked -gt 5) "$kind 是等到点的（问了 $($r.Asked) 次），不是一问就回"
    }
}

function Show-Ed([string]$Json, [int]$WaitedSec = 0) {
    $script:EdSaid.Clear()
    $ed = Get-EssentialDataKind (Health $Json)
    $ed.WaitedSec = $WaitedSec
    Show-EssentialData $script:EdCfg $ed
    return ($script:EdSaid -join "`n")
}

Test '说法：全部入库是一行，写几个库和 SYST 的水位；不适用、老后端各说一句，不当成没过' {
    $text = Show-Ed $script:EdReady 12
    Assert-Equal 1 $script:EdSaid.Count '全部入库：只有一行'
    Assert-Match $text '✓ 必备数据已入库' '打勾'
    Assert-Match $text '等了 12 秒' '说了等了多久'
    Assert-Match $text '2 个库' '写了几个库'
    Assert-Match $text 'SYST 8191 到会话 1512' '写了 SYST 的水位'
    $text = Show-Ed $script:EdReady 0
    Assert-NotMatch $text '等了' '没等就不说等了多久'

    $text = Show-Ed $script:EdOff
    Assert-Match $text '不适用' '读透形态：说不适用'
    Assert-NotMatch $text '✗' '不适用不打叉'
    $text = Show-Ed $script:EdAbsent
    Assert-Match $text '老一版的后端' '老后端：说清为什么没法核对'
    Assert-Match $text '跳过' '老后端：跳过'
    Assert-NotMatch $text '✗' '老后端不打叉'
}

Test '说法：部分必备数据入库失败跳过并记录日志、点名哪个库与日志路径；到点还在入库说怎么多等；不劝人删数据库' {
    $text = Show-Ed $script:EdFailed 52
    Assert-Match $text '⚠ 必备数据（SYST 等）有部分库入库失败，已跳过并记录日志，不阻断后续部署' '告警并说清已跳过不阻断'
    Assert-Match $text 'http://127\.0\.0\.1:51022/api/v1/health 的 essential_data' '说了查的是什么'
    Assert-Match $text 'SYST 8191（amssys）：入库失败，库里到会话 1456，要到 1512，试过 3 次' '点名是哪个库、卡在哪'
    Assert-Match $text '文件被占用' '原样带出后端给的原因'
    Assert-Match $text 'logs/batch-failures-\*\.jsonl' '指明完整错误日志位置'
    Assert-Match $text '下一步' '有下一步'
    Assert-Match $text '「项目管理」页' '下一步：面板里在哪一页'
    Assert-Match $text '重新初始化' '下一步：点什么'
    Assert-Match $text 'stack down 再 stack up' '下一步：或者重起'
    Assert-Match $text '其余服务与后续部署照常进行' '说了其余服务和后续部署不受影响'
    Assert-NotMatch $text 'COMM 8190' '已经入好的库不列'
    Assert-NotMatch $text '删掉文件夹|删除文件夹|删掉 data|删掉整个' '没有劝人删数据库目录'

    $text = Show-Ed $script:EdLoading 300
    Assert-Match $text '✗ 必备数据（SYST 等）还在入库，等了 300 秒没有等到结论' '到点还在入库：说清是没等到，不是失败'
    Assert-Match $text 'SYST 8191（amssys）：正在入库' '列出还在入的库'
    Assert-Match $text '没有被打断' '说了入库没有停'
    Assert-Match $text 'essential_sec = 1200' '说了怎么让入口多等'
    Assert-NotMatch $text '重新初始化' '还在入库的时候不让人去点重新初始化'

    # 文件一次都没读出来过的库（启动时被别的程序占着）在等自动重试：后端报的目标会话是 0，不说「要到 0」；
    # 后端多给的那一格 unreadable_files（认不出库号的系统库文件）不认识也不碍事。
    $unread = New-EdHealth ('{"verdict":"loading","reason":"还在入库：DICT 5100（retrying）、系统库文件 amscom 读不出头","settled_at":null,"waited_ms":null,"total":2,"reached":1,"failed":0,"behind":0,"libraries":[' + $script:EdLibComm + ',{"dbnum":5100,"db_type":"DICT","project":"AvevaMarineSample","file":"ams5100_0001","target_sesno":0,"file_sesno":0,"applied_sesno":0,"state":"retrying","attempts":2,"reason":"第 2 次读不出，等自动重试：文件头读不出"}],"unreadable_files":[{"file":"amscom","attempts":2}]}')
    $text = Show-Ed $unread 300
    Assert-Match $text 'DICT 5100（ams5100_0001）：没入成（入库失败或文件读不出），等自动重试，库里到会话 0，要到哪个会话还不知道（文件没读出来），试过 2 次' '没读出来过的库：不说要到 0'
    Assert-Match $text '第 2 次读不出' '带出后端给的原因'
    Assert-Match $text '系统库文件 amscom 读不出头' '认不出库号的系统库文件：后端的原因里点了名，原样带出'

    $text = Show-Ed ''
    Assert-Match $text '问不到' '后端没应答：说问不到'
    Assert-Match $text 'stack status' '下一步是看状态'

    # 库多的时候只列前 12 个，说清还有几个、去哪看全部
    $many = New-Object System.Collections.ArrayList
    foreach ($n in 1..15) { [void]$many.Add('{"dbnum":' + (7000 + $n) + ',"db_type":"DICT","project":"P","file":"d' + $n + '","target_sesno":9,"file_sesno":9,"applied_sesno":0,"state":"queued","attempts":0,"reason":""}') }
    $text = Show-Ed (New-EdHealth ('{"verdict":"failed","reason":"到上限还没入完","total":15,"reached":0,"failed":0,"behind":0,"libraries":[' + ($many -join ',') + ']}'))
    Assert-Equal 12 @($script:EdSaid | Where-Object { $_ -match '^\s+· DICT 70\d\d' }).Count '只列 12 个'
    Assert-Match $text '还有 3 个' '说了还有几个'
    Assert-Match $text 'stack status -Json' '说了去哪看全部'
}

Test '状态：表下面那一行——全部入库一行；没入成的逐库列出并给下一步；还在入库的列进度、不给「重新初始化」' {
    $script:EdSaid.Clear()
    Show-EssentialStatusLine (Get-EssentialDataKind (Health $script:EdReady))
    Assert-Equal 1 $script:EdSaid.Count '全部入库：一行'
    Assert-Match ($script:EdSaid -join "`n") '必备数据（SYST 等）：2 个库都入到了文件的最新会话' '话说对'

    $script:EdSaid.Clear()
    Show-EssentialStatusLine (Get-EssentialDataKind (Health $script:EdFailed))
    $text = ($script:EdSaid -join "`n")
    Assert-Match $text '没有全部入库' '没入成：结论'
    Assert-Match $text 'SYST 8191（amssys）：入库失败' '没入成：点名'
    Assert-Match $text '后端说：.*文件被占用' '没入成：原因'
    Assert-Match $text '下一步：.*「项目管理」' '没入成：下一步'

    $script:EdSaid.Clear()
    Show-EssentialStatusLine (Get-EssentialDataKind (Health $script:EdLoading))
    $text = ($script:EdSaid -join "`n")
    Assert-Match $text '还在入库：2 个库里到了 1 个' '还在入库：进度'
    Assert-Match $text 'SYST 8191（amssys）：正在入库' '还在入库：列出在入的库'
    Assert-NotMatch $text '下一步' '还在入库：用不着下一步'
}

Test '状态文档（status -Json）多一节 essential：后端报了才有，老后端、设置模式、问不到时是 null；原有的两节还在' {
    $doc = New-StackStatusDocument $script:EdCfg @() (Health $script:EdFailed)
    Assert-Equal 'name|services|rooms|essential' (@($doc.Keys) -join '|') '原有的节都在，essential 加在最后'
    Assert-Equal 'failed/False/2/1/1/0' "$($doc.essential.verdict)/$($doc.essential.ok)/$($doc.essential.total)/$($doc.essential.reached)/$($doc.essential.failed)/$($doc.essential.behind)" '结论与计数'
    Assert-Match $doc.essential.reason '文件被占用' '原因'
    Assert-Equal 2 @($doc.essential.libraries).Count '逐库都在（入好的也在）'
    $syst = @($doc.essential.libraries | Where-Object { $_.dbnum -eq 8191 })[0]
    Assert-Equal 'SYST/amssys/failed/1512/1456/3' "$($syst.db_type)/$($syst.file)/$($syst.state)/$($syst.target_sesno)/$($syst.applied_sesno)/$($syst.attempts)" '逐库的格子'
    $json = $doc | ConvertTo-Json -Depth 8
    Assert-Match $json '"essential"' '写得成 JSON'

    $doc = New-StackStatusDocument $script:EdCfg @() (Health $script:EdReady)
    Assert-Equal 'ready/True' "$($doc.essential.verdict)/$($doc.essential.ok)" '全部入库'
    $doc = New-StackStatusDocument $script:EdCfg @() (Health $script:EdLoading)
    Assert-Equal 'loading/False' "$($doc.essential.verdict)/$($doc.essential.ok)" '还在入库：还不算过'
    $doc = New-StackStatusDocument $script:EdCfg @() (Health $script:EdOff)
    Assert-Equal 'off/True' "$($doc.essential.verdict)/$($doc.essential.ok)" '不适用：不拦'
    foreach ($json in $script:EdAbsent, '{"mode":"setup"}', '') {
        $doc = New-StackStatusDocument $script:EdCfg @() (Health $json)
        Assert-True ($null -eq $doc.essential) "后端没报这一格时 essential 是 null（$json）"
        Assert-True ($doc.Contains('essential')) '键还在'
    }
}

$script:EdCfgBase = @'
[project]
e3d_root = "D:/e3d"
name = "Sample"
code = 1516
e3d_version = "e3d31"

[database]
exe = "bin/surreal.exe"
port = 51009

[backend]
exe = "bin/aios-database.exe"
port = 51022
config_template = "config/DbOption.factory.toml"
resource_dir = "resource"
schema_root = "schema"
'@
function New-EdConfig([string]$Extra = '') {
    $dir = New-TestDir 'ed-cfg'
    $path = Join-Path $dir 'stack.toml'
    Write-TestFile $path ($script:EdCfgBase + $Extra)
    return $path
}

Test '配置：[timeouts] essential_sec 缺省 600，写了用写的；小于 1、带引号报错（退出码 2）' {
    Assert-Equal 600 (Get-StackConfig (New-EdConfig)).Timeouts.EssentialSec '缺省 600 秒'
    Assert-Equal 900 (Get-StackConfig (New-EdConfig "`n[timeouts]`nessential_sec = 900`n")).Timeouts.EssentialSec '写了用写的'
    $bad = New-EdConfig "`n[timeouts]`nessential_sec = 0`n"
    [void](Assert-StackError { Get-StackConfig $bad } 2 'essential_sec 要写成不小于 1 的整数' '写成 0')
    $quoted = New-EdConfig "`n[timeouts]`nessential_sec = `"300`"`n"
    [void](Assert-StackError { Get-StackConfig $quoted } 2 'essential_sec' '带了引号')
}

Test 'stack up：全部入库说一句、退出码 0；没入成、到点还在入库——后面的服务照起，最后退出码 4；不适用、老后端不拦' {
    # 上限设成 1 秒：「到点还在入库」那一种要真的等到点。
    $cfg = Get-StackConfig (New-EdConfig "`n[timeouts]`nessential_sec = 1`n")
    # 三个服务都「已经在跑」：进程、端口、状态文件一概不碰；后端的健康检查是假的。
    function Read-StackState($Cfg) { return @{} }
    function Invoke-Adopt($Cfg, $State, [bool]$Persist, [string[]]$Names = @(), [bool]$Quiet = $false) { return @() }
    function Invoke-Preflight($Cfg, $State) { return @{ Problems = @() } }
    function Get-ServiceNames($Cfg) { return @('database', 'backend', 'frontend') }
    function Get-ServiceState($Cfg, $State, [string]$Name) { return @{ Name = $Name; Title = (Get-ServiceTitle $Name); State = 'ok'; Pid = 4242; Port = 0; Reason = ''; Version = '假的'; Detail = ''; Unreadable = $false; Ours = $true } }
    function Update-PlantUiWebConfig($Cfg) { }
    function Show-StatusTable($Rows) { }
    $script:EdUpHealth = ''
    function Get-EssentialDataState($Cfg) { return (Get-EssentialDataKind (Health $script:EdUpHealth)) }
    # 跑一次 up。返回 @{ Code 退出码（没报错是 0）; Said 全部输出 }
    function Invoke-EdUp([string]$Json) {
        $script:EdUpHealth = $Json
        $script:EdSaid.Clear()
        $code = 0
        try { Invoke-Up $cfg | Out-Null } catch {
            if ($_.Exception.Data -and $_.Exception.Data.Contains('StackExitCode')) { $code = [int]$_.Exception.Data['StackExitCode'] } else { throw }
        }
        return @{ Code = $code; Said = ($script:EdSaid -join "`n") }
    }
    $frontendLine = '[3/3] ' + (Get-ServiceTitle 'frontend')

    $r = Invoke-EdUp $script:EdReady
    Assert-Equal 0 $r.Code '全部入库：退出码 0'
    Assert-Match $r.Said '✓ 必备数据已入库：2 个库都入到了文件的最新会话（SYST 8191 到会话 1512）' '全部入库：一行，几个库、SYST 的水位'
    Assert-Match $r.Said '全部起好' '全部入库：照常收尾'
    Assert-True ($r.Said.IndexOf('必备数据已入库') -lt $r.Said.IndexOf($frontendLine)) '等必备数据排在后端之后、下一个服务之前'

    $r = Invoke-EdUp $script:EdFailed
    Assert-Equal 0 $r.Code '部分必备数据失败：跳过并记录日志，不阻断部署（退出码 0）'
    Assert-Match $r.Said '⚠ 必备数据（SYST 等）有部分库入库失败' '没入成：说清跳过并记录日志'
    Assert-Match $r.Said 'SYST 8191（amssys）：入库失败' '没入成：点名是哪个库'
    Assert-Match $r.Said '文件被占用' '没入成：原因'
    Assert-True ($r.Said.IndexOf('⚠ 必备数据') -lt $r.Said.IndexOf($frontendLine)) '没入成：话说在起下一个服务之前'
    Assert-True ($r.Said.IndexOf($frontendLine) -gt 0) '没入成：后面的服务照起，没有在这里停下'
    Assert-Match $r.Said '已跳过并记录日志，不阻断后续部署' '没入成：收尾再说一次不阻断'
    Assert-Match $r.Said '全部起好' '没入成：跳过后照常收尾'

    $r = Invoke-EdUp $script:EdLoading
    Assert-Equal 4 $r.Code '到点还在入库：退出码 4'
    Assert-Match $r.Said '最多等 1 秒' '到点还在入库：等的时候说了上限'
    Assert-Match $r.Said '还在入库，等了 \d+ 秒没有等到结论' '到点还在入库：说清是没等到'
    Assert-True ($r.Said.IndexOf($frontendLine) -gt 0) '到点还在入库：后面的服务照起'
    Assert-NotMatch $r.Said '全部起好' '到点还在入库：不说「全部起好」'

    $r = Invoke-EdUp $script:EdOff
    Assert-Equal 0 $r.Code '不适用：退出码 0'
    Assert-Match $r.Said '这一步不适用' '不适用：说一句'
    Assert-Match $r.Said '全部起好' '不适用：照常收尾'

    $r = Invoke-EdUp $script:EdAbsent
    Assert-Equal 0 $r.Code '老后端没有这一格：退出码 0'
    Assert-Match $r.Said '老一版的后端' '老后端：说清为什么跳过'
    Assert-Match $r.Said '全部起好' '老后端：照常收尾'
}

Test '冒烟第 0 层多一项「必备数据已入库」：全部入库过；没入成不过并带出原因与下一步；还在入库、不适用、老后端跳过' {
    $cfg = Get-StackConfig (New-EdConfig)
    # 让冒烟只剩后端那一段：服务名单里只有它；进程、端口、状态文件一概不碰，请求全是假的。
    function Read-StackState($Cfg) { return @{} }
    function Invoke-Adopt($Cfg, $State, [bool]$Persist, [string[]]$Names = @(), [bool]$Quiet = $false) { }
    function Get-ServiceNames($Cfg) { return @('backend') }
    function Get-ServiceState($Cfg, $State, [string]$Name) { return @{ Name = $Name; Title = '后端'; State = 'ok'; Reason = ''; Version = '假的'; Detail = '' } }
    $script:EdHealthBody = ''
    function Invoke-StackHttp([string]$Method, [string]$Url, [string]$BodyJson = '', [int]$TimeoutSec = 5) {
        if ($Url.EndsWith('/api/v1/health')) { return @{ Ok = $true; Status = 200; Body = $script:EdHealthBody; Bytes = $script:EdHealthBody.Length; Error = '' } }
        return @{ Ok = $false; Status = 404; Body = ''; Bytes = 0; Error = 'HTTP 404' }
    }
    $item = '必备数据已入库'
    Assert-True ((Get-DisplayWidth $item) -le 40) '这一项的名字不超出结果表里名字那一列（40 格）'
    # 做一次第 0 层的冒烟，返回这一项的那一行（没列就是空串）。别的项在假后端上过不过不管。
    function Get-EdSmokeLine([string]$Json) {
        $script:EdHealthBody = $Json
        $script:EdSaid.Clear()
        [void]@(Invoke-Smoke $cfg 0 '' $false)
        return (@($script:EdSaid | Where-Object { $_.Contains($item) }) -join "`n")
    }

    $line = Get-EdSmokeLine $script:EdReady
    Assert-Match $line "第 0 层  ✓ $item" '全部入库：这一项过了'
    Assert-Match $line 'SYST 8191 到会话 1512' '带上 SYST 的水位'

    $line = Get-EdSmokeLine $script:EdFailed
    Assert-Match $line "第 0 层  ✗ $item" '没入成：这一项没过'
    Assert-Match $line '文件被占用' '带出后端给的原因'
    Assert-Match $line '「项目管理」' '带出下一步'
    Assert-Match ($script:EdSaid -join "`n") '阻断项 \[essential_data\]' '「后端自报健康」那一项也看得到这个阻断项'

    $line = Get-EdSmokeLine $script:EdLoading
    Assert-Match $line "第 0 层  – $item" '还在入库：跳过，不算没过'
    Assert-Match $line '过一会儿再冒烟' '说了等得到'

    $line = Get-EdSmokeLine $script:EdOff
    Assert-Match $line "第 0 层  – $item" '不适用：跳过'
    $line = Get-EdSmokeLine $script:EdAbsent
    Assert-Match $line "第 0 层  – $item" '老后端：跳过'
    Assert-Match $line '没法核对' '说了为什么跳过'

    $line = Get-EdSmokeLine $script:EdOdd
    Assert-Match $line "第 0 层  ✗ $item" '结论不认识：不当成过'
}
