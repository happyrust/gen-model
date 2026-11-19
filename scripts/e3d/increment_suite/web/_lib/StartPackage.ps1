#requires -Version 7
<#
.SYNOPSIS
    起始数据包的公共函数（只供 web/ 下的脚本点源引用，自己不做任何事）：
    读本机配置和私有副本、读库文件的会话链、逐字节比两个文件、给副本做全量清单并把两份清单相减、
    定起点时留下留存段、判断副本离起点多远、按块就地还原。（按会话就地切回的函数还在，但还原已经不用它，原因见文件后半。）

    为什么单独一份：准备、还原、编排几个脚本都要用同一套「这是不是我们那份副本」「库停在哪个会话」的判断，
    各写一遍迟早写岔。副本的判断和入口脚本 Invoke-SuiteMacro.ps1 保持一致（标记在、轮次对、路径对、在工作区的 project 目录下）。
#>

function Read-WebLocalConfig {
    # 本机配置的缺省位置和套件一致；这条轨道在本机上用 -LocalConfig 指到自己的一份（缺省位置那份已经不在了）。
    param([string]$LocalConfig, [Parameter(Mandatory)][string]$Repo)
    if (-not $LocalConfig) { $LocalConfig = Join-Path $Repo 'output\increment-suite\local.json' }
    if (-not (Test-Path -LiteralPath $LocalConfig)) { throw "没有本机配置 $LocalConfig（用 -LocalConfig 指一份；它指出私有副本、工作区和现成程序在哪，不进仓库）" }
    $cfg = Get-Content -LiteralPath $LocalConfig -Raw -Encoding UTF8 | ConvertFrom-Json
    foreach ($need in 'round', 'workspace', 'runs_dir', 'fixture_exe', 'copies') {
        if (-not $cfg.PSObject.Properties[$need] -or -not $cfg.$need) { throw "本机配置缺 $need：$LocalConfig" }
    }
    if (-not (Test-Path -LiteralPath ([string]$cfg.fixture_exe))) { throw "缺少前置：$($cfg.fixture_exe)（本脚本不编译）" }
    return [pscustomobject]@{ path = (Resolve-Path -LiteralPath $LocalConfig).Path; cfg = $cfg }
}

function Resolve-WebCopy {
    # 只认带标记的私有副本。判不过就抛错：调用方不该在「不确定是不是副本」的目录上接着做事。
    param([Parameter(Mandatory)]$Cfg, [Parameter(Mandatory)][string]$Copy)
    $prop = $Cfg.copies.PSObject.Properties[$Copy]
    if (-not $prop) { throw "本机配置里没有副本 '$Copy'（有：$(@($Cfg.copies.PSObject.Properties.Name) -join '、')）" }
    $copyCfg = $prop.Value
    $root = ([string]$copyCfg.root).TrimEnd('\')
    $markerPath = Join-Path $root '.private-copy.json'
    if (-not (Test-Path -LiteralPath $markerPath)) { throw "不是私有副本（没有标记 .private-copy.json）：$root" }
    $marker = Get-Content -LiteralPath $markerPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ([string]$marker.round -ne [string]$Cfg.round) { throw "标记的轮次 $($marker.round) 与本机配置的 $($Cfg.round) 不符：$root" }
    if (([string]$marker.root).TrimEnd('\') -ine $root) { throw "标记里记的路径不是这个目录（标记是从别处拷来的？）：$root" }
    if ([string]$marker.key -ne $Copy) { throw "标记的副本名 $($marker.key) 不是 $Copy：$root" }
    $projectsHome = (Join-Path ([string]$Cfg.workspace) 'project').TrimEnd('\') + '\'
    if (-not ($root + '\').StartsWith($projectsHome, [StringComparison]::OrdinalIgnoreCase)) { throw "私有副本不在这一轮工作区的 project 目录下：$root" }
    $projectDir = Join-Path $root ([string]$marker.project_name)
    $dbFiles = [ordered]@{}
    foreach ($p in ($copyCfg.dbs.PSObject.Properties | Sort-Object { [int]$_.Name })) {
        $file = Join-Path $projectDir ([string]$p.Value)
        if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "私有副本里没有库文件：$file" }
        $dbFiles[[string]$p.Name] = $file
    }
    return [pscustomobject]@{
        key          = $Copy
        root         = $root
        project_name = [string]$marker.project_name
        project_code = [string]$marker.project_code
        project_dir  = $projectDir
        db_files     = $dbFiles
        origin       = if ($marker.PSObject.Properties['source']) { [string]$marker.source } else { '' }
    }
}

function Get-FileSha256([Parameter(Mandatory)][string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant() }

function Invoke-Fixture {
    # 跑一次 db_session_fixture，标准输出和报错分开收：成功时标准输出是一段 JSON，混进报错行就解不开了。
    param([Parameter(Mandatory)][string]$FixtureExe, [Parameter(Mandatory)][string[]]$Arguments)
    $all = & $FixtureExe @Arguments 2>&1
    $code = $LASTEXITCODE
    $err = @($all | Where-Object { $_ -is [System.Management.Automation.ErrorRecord] } | ForEach-Object { "$_" })
    $out = @($all | Where-Object { $_ -isnot [System.Management.Automation.ErrorRecord] } | ForEach-Object { "$_" })
    return [pscustomobject]@{ exit = $code; stdout = ($out -join "`n"); stderr = ($err -join "`n") }
}

function Get-DbSessionInfo {
    param([Parameter(Mandatory)][string]$FixtureExe, [Parameter(Mandatory)][string]$File)
    $r = Invoke-Fixture $FixtureExe @('inspect', '--source', $File)
    if ($r.exit) { throw "读不了会话链（退出 $($r.exit)）：$File —— $($r.stderr)" }
    $d = $r.stdout | ConvertFrom-Json
    $sesnos = @($d.sesnos | ForEach-Object { [int]$_ })
    return [pscustomobject]@{ latest = [int]$d.latest_sesno; count = $sesnos.Count; sesnos = $sesnos }
}

if (-not ('WebSuite.ByteDiff' -as [type])) {
    # 逐字节比两个文件要快（库文件几十 MB），脚本里一个字节一个字节循环太慢，所以用一小段编译的代码。只读打开，允许别人同时读写。
    Add-Type -TypeDefinition @'
using System; using System.Collections.Generic; using System.IO;
namespace WebSuite {
    public static class ByteDiff {
        // 返回共同长度内内容不同的区段：每段两个数（起、止，含端点），平铺成一个数组；最多 max 段。
        public static long[] Ranges(string a, string b, int max) {
            var res = new List<long>();
            using (var fa = new FileStream(a, FileMode.Open, FileAccess.Read, FileShare.ReadWrite))
            using (var fb = new FileStream(b, FileMode.Open, FileAccess.Read, FileShare.ReadWrite)) {
                long n = Math.Min(fa.Length, fb.Length);
                var ba = new byte[1 << 20]; var bb = new byte[1 << 20];
                long pos = 0; long start = -1;
                while (pos < n) {
                    int want = (int)Math.Min(ba.Length, n - pos);
                    int ra = 0; while (ra < want) { int k = fa.Read(ba, ra, want - ra); if (k <= 0) break; ra += k; }
                    int rb = 0; while (rb < want) { int k = fb.Read(bb, rb, want - rb); if (k <= 0) break; rb += k; }
                    if (ra < want || rb < want) throw new IOException("short read");
                    for (int i = 0; i < want; i++) {
                        bool diff = ba[i] != bb[i];
                        if (diff && start < 0) start = pos + i;
                        if (!diff && start >= 0) { res.Add(start); res.Add(pos + i - 1); start = -1; if (res.Count >= 2 * max) return res.ToArray(); }
                    }
                    pos += want;
                }
                if (start >= 0) { res.Add(start); res.Add(n - 1); }
            }
            return res.ToArray();
        }
    }
}
'@
}

function Get-ByteDiff {
    # 两个文件在共同长度内哪几段不一样。长度不同不算在区段里，另报。
    param([Parameter(Mandatory)][string]$A, [Parameter(Mandatory)][string]$B, [int]$Max = 64)
    $flat = [WebSuite.ByteDiff]::Ranges($A, $B, $Max)
    $ranges = @()
    $total = [long]0
    for ($i = 0; $i -lt $flat.Length; $i += 2) {
        $ranges += [pscustomobject]@{ start = $flat[$i]; end = $flat[$i + 1]; bytes = $flat[$i + 1] - $flat[$i] + 1 }
        $total += $flat[$i + 1] - $flat[$i] + 1
    }
    return [pscustomobject]@{
        length_a   = (Get-Item -LiteralPath $A).Length
        length_b   = (Get-Item -LiteralPath $B).Length
        ranges     = $ranges
        diff_bytes = $total
        truncated  = ($ranges.Count -ge $Max)
    }
}

# 切回时原件暂时改成的名字：固定后缀，事后能按后缀清点有没有留下。
$script:WebResetAsideSuffix = '.web-reset-aside'

function Restore-DbFileToSession {
    <#
        把一个库文件就地切回会话 $To：原件改名 → 从改名的那份切出 $To 写回原名 → 核对 → 删掉改名的那份。
        实测（A1）replay-init 的源和输出给同一个文件也能切，但中途出错原件就没了；先改名，原件留到核对过了再删，
        任何一步出错都把原件改回原名。全程在库文件所在的目录里，不出现工程的第二份。
        库已经停在 $To 时什么都不动（changed = false）；库比 $To 还早、或会话链里没有 $To，直接报错。
    #>
    param(
        [Parameter(Mandatory)][string]$FixtureExe,
        [Parameter(Mandatory)][string]$File,
        [Parameter(Mandatory)][int]$To,
        [long]$ExpectBytes = -1,
        [string]$ExpectSha256 = ''
    )
    $aside = $File + $script:WebResetAsideSuffix
    if (Test-Path -LiteralPath $aside) { throw "上一次切回留下了 $aside，先查清再动（原件可能就是它）" }
    $before = Get-DbSessionInfo $FixtureExe $File
    $bytesBefore = (Get-Item -LiteralPath $File).Length
    if ($before.latest -eq $To) {
        return [pscustomobject]@{ file = $File; from = $To; to = $To; changed = $false; bytes_before = $bytesBefore; bytes_after = $bytesBefore }
    }
    if ($before.latest -lt $To) { throw "库停在会话 $($before.latest)，比要切回的 $To 还早，切不了：$File" }
    if ($before.sesnos -notcontains $To) { throw "会话链里没有 $To，切不了：$File" }
    Rename-Item -LiteralPath $File -NewName (Split-Path -Leaf $aside)
    try {
        $r = Invoke-Fixture $FixtureExe @('replay-init', '--source', $aside, '--to', "$To", '--out', $File)
        if ($r.exit) { throw "replay-init 退出 $($r.exit)：$($r.stderr)" }
        $after = Get-DbSessionInfo $FixtureExe $File
        if ($after.latest -ne $To) { throw "切完停在会话 $($after.latest)，不是 $To" }
        $bytesAfter = (Get-Item -LiteralPath $File).Length
        if ($ExpectBytes -ge 0 -and $bytesAfter -ne $ExpectBytes) { throw "切完 $bytesAfter 字节，起点登记的是 $ExpectBytes" }
        $sha = Get-FileSha256 $File
        if ($ExpectSha256 -and $sha -ne $ExpectSha256) { throw "切完的校验和 $sha 与起点登记的 $ExpectSha256 不同" }
    }
    catch {
        # 回到动手之前：新写的那份删掉，原件改回原名
        if (Test-Path -LiteralPath $File) { Remove-Item -LiteralPath $File -Force }
        Rename-Item -LiteralPath $aside -NewName (Split-Path -Leaf $File)
        throw "切回没有做成，库文件已放回动手前的样子（会话 $($before.latest)）：$File —— $($_.Exception.Message)"
    }
    Remove-Item -LiteralPath $aside -Force
    return [pscustomobject]@{ file = $File; from = $before.latest; to = $To; changed = $true; bytes_before = $bytesBefore; bytes_after = $bytesAfter; sha256_after = $sha }
}

# ---------- 副本的全量清单 ----------
# 清单 = 每个文件的路径、大小、修改时间、整文件 SHA256，库文件再加最新会话号；旁边另有一份块摘要（每 4096 字节一块，取 SHA256 的前 8 个字节）。
# 块摘要是为了事后能说出「变的是文件的哪一段」而不必留文件的第二份：这条轨道只有一份起始数据包，不另存工程的拷贝。

$script:WebManifestBlockSize = 4096

if (-not ('WebSuite.FileDigest' -as [type])) {
    Add-Type -TypeDefinition @'
using System; using System.Collections.Generic; using System.IO; using System.Security.Cryptography;
namespace WebSuite {
    public static class FileDigest {
        // 一遍读完一个文件：整文件 SHA256，加每块（blockSize 字节）SHA256 的前 8 个字节。
        // 返回三项：整文件校验和（小写十六进制）、各块摘要平铺成的字节数组、读到的字节数。只读打开，允许别人同时读写。
        public static object[] Compute(string path, int blockSize) {
            using (var fs = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite, 1 << 20, FileOptions.SequentialScan))
            using (var whole = IncrementalHash.CreateHash(HashAlgorithmName.SHA256))
            using (var per = SHA256.Create())
            using (var ms = new MemoryStream()) {
                var buf = new byte[blockSize];
                long total = 0;
                while (true) {
                    int got = 0;
                    while (got < blockSize) { int k = fs.Read(buf, got, blockSize - got); if (k <= 0) break; got += k; }
                    if (got == 0) break;
                    whole.AppendData(buf, 0, got);
                    ms.Write(per.ComputeHash(buf, 0, got), 0, 8);
                    total += got;
                    if (got < blockSize) break;
                }
                string hex = BitConverter.ToString(whole.GetHashAndReset()).Replace("-", "").ToLowerInvariant();
                return new object[] { hex, ms.ToArray(), total };
            }
        }
        // 两份块摘要逐块比（只比两边都有的块）。返回：摘要不同的区段，每段两个数（起、止块号，含端点），最多 max 段；
        // 数组最后两个元素是区段总数和不同的块的总数（区段超过 max 时数还是数全的）。
        public static long[] DiffBlocks(byte[] a, long firstA, long countA, byte[] b, long firstB, long countB, int max) {
            var res = new List<long>();
            long n = Math.Min(countA, countB); long start = -1; long changed = 0; long ranges = 0;
            for (long i = 0; i < n; i++) {
                long pa = (firstA + i) * 8, pb = (firstB + i) * 8; bool diff = false;
                for (int k = 0; k < 8; k++) { if (a[pa + k] != b[pb + k]) { diff = true; break; } }
                if (diff) { changed++; if (start < 0) start = i; }
                else if (start >= 0) { ranges++; if (res.Count < 2 * max) { res.Add(start); res.Add(i - 1); } start = -1; }
            }
            if (start >= 0) { ranges++; if (res.Count < 2 * max) { res.Add(start); res.Add(n - 1); } }
            res.Add(ranges); res.Add(changed);
            return res.ToArray();
        }
    }
}
'@
}

function Get-CopyFileList {
    # 副本里算进清单的文件（相对路径，按字节序排好）。根下的 .baseline 目录不算：清单和起点真值自己放在那里。
    param([Parameter(Mandatory)][string]$Root, [string[]]$ExcludeTop = @('.baseline'))
    $rootFull = (Resolve-Path -LiteralPath $Root).Path.TrimEnd('\')
    $rels = [Collections.Generic.List[string]]::new()
    foreach ($f in Get-ChildItem -LiteralPath $rootFull -Recurse -File -Force) {
        $rel = $f.FullName.Substring($rootFull.Length + 1)
        if ($ExcludeTop -contains ($rel -split '\\', 2)[0]) { continue }
        $rels.Add($rel)
    }
    $rels.Sort([StringComparer]::OrdinalIgnoreCase)
    return [pscustomobject]@{ root = $rootFull; files = $rels }
}

function New-CopyManifest {
    <#
        给副本做一份全量清单，写成 $OutFile（JSON）和同名的 .blocks.bin（块摘要）。已经有就不覆盖：清单是证据，谁要重做先自己换名字。
        给了 $FixtureExe 时，库目录（名字以 000 结尾，如 ams000）里的文件再记最新会话号和链上的会话个数；读不出会话链的记下报错的第一行。
        只读副本，不改它（清单自己写在别处或副本的 .baseline 下）。
    #>
    param(
        [Parameter(Mandatory)][string]$Root,
        [Parameter(Mandatory)][string]$OutFile,
        [string]$FixtureExe = '',
        [string]$Note = '',
        [string[]]$ExcludeTop = @('.baseline')
    )
    $blocksFile = [IO.Path]::ChangeExtension($OutFile, $null).TrimEnd('.') + '.blocks.bin'
    foreach ($p in $OutFile, $blocksFile) { if (Test-Path -LiteralPath $p) { throw "清单已经在了，不覆盖：$p" } }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $taken = Get-Date
    $list = Get-CopyFileList -Root $Root -ExcludeTop $ExcludeTop
    $rootFull = $list.root
    $dirs = @(Get-ChildItem -LiteralPath $rootFull -Recurse -Directory -Force | Where-Object { $ExcludeTop -notcontains ($_.FullName.Substring($rootFull.Length + 1) -split '\\', 2)[0] }).Count
    $entries = [Collections.Generic.List[object]]::new()
    $blockStream = [IO.MemoryStream]::new()
    $totalBytes = [long]0; $blockIndex = [long]0; $newest = [datetime]::MinValue; $newestPath = ''
    $unstable = [Collections.Generic.List[string]]::new()
    $dbFiles = 0
    foreach ($rel in $list.files) {
        $full = Join-Path $rootFull $rel
        $d = [WebSuite.FileDigest]::Compute($full, $script:WebManifestBlockSize)
        $item = Get-Item -LiteralPath $full -Force
        # 读的过程中文件变了长度：这份清单对它不可信，记下来让调用方判
        if ([long]$d[2] -ne $item.Length) { $unstable.Add($rel) }
        $digests = [byte[]]$d[1]
        $blockStream.Write($digests, 0, $digests.Length)
        $n = [long]($digests.Length / 8)
        $e = [ordered]@{
            path        = $rel
            bytes       = $item.Length
            mtime       = $item.LastWriteTime.ToString('yyyy-MM-dd HH:mm:ss.fffffff')
            mtime_ticks = $item.LastWriteTimeUtc.Ticks
            sha256      = [string]$d[0]
            block_first = $blockIndex
            blocks      = $n
        }
        if ($FixtureExe -and ((Split-Path -Leaf (Split-Path -Parent $full)) -match '^[A-Za-z0-9]+000$')) {
            $r = Invoke-Fixture $FixtureExe @('inspect', '--source', $full)
            if ($r.exit -eq 0) {
                $j = $r.stdout | ConvertFrom-Json
                $e.sesno = [int]$j.latest_sesno
                $e.sessions = @($j.sesnos).Count
                $dbFiles++
            }
            else { $e.sesno = $null; $e.sesno_error = (($r.stderr -split "`n")[0]) }
        }
        $entries.Add($e)
        $blockIndex += $n
        $totalBytes += $item.Length
        if ($item.LastWriteTime -gt $newest) { $newest = $item.LastWriteTime; $newestPath = $rel }
    }
    $outDir = Split-Path -Parent $OutFile
    if ($outDir -and -not (Test-Path -LiteralPath $outDir)) { New-Item -ItemType Directory -Force -Path $outDir | Out-Null }
    [IO.File]::WriteAllBytes($blocksFile + '.tmp', $blockStream.ToArray())
    $blocksSha = Get-FileSha256 ($blocksFile + '.tmp')
    $doc = [ordered]@{
        kind          = 'copy-manifest'
        root          = $rootFull
        taken         = $taken.ToString('yyyy-MM-dd HH:mm:ss')
        note          = $Note
        excluded_top  = @($ExcludeTop)
        files         = $entries.Count
        bytes         = $totalBytes
        dirs          = $dirs
        db_files      = $dbFiles
        newest_mtime  = $newest.ToString('yyyy-MM-dd HH:mm:ss.fff')
        newest_path   = $newestPath
        block_size    = $script:WebManifestBlockSize
        block_digest  = 'sha256 的前 8 个字节，按 entries 的顺序平铺在 blocks_file 里，每个文件从 block_first 起占 blocks 块'
        blocks_file   = (Split-Path -Leaf $blocksFile)
        blocks_total  = $blockIndex
        blocks_sha256 = $blocksSha
        unstable      = @($unstable)
        seconds       = [math]::Round($sw.Elapsed.TotalSeconds, 1)
        entries       = $entries
    }
    [IO.File]::WriteAllText($OutFile + '.tmp', (($doc | ConvertTo-Json -Depth 6) + "`n"), [Text.UTF8Encoding]::new($false))
    Move-Item -LiteralPath ($blocksFile + '.tmp') -Destination $blocksFile
    Move-Item -LiteralPath ($OutFile + '.tmp') -Destination $OutFile
    return [pscustomobject]@{
        file = $OutFile; files = $entries.Count; bytes = $totalBytes; dirs = $dirs; db_files = $dbFiles
        newest_mtime = $doc.newest_mtime; newest_path = $newestPath; unstable = @($unstable); seconds = $doc.seconds
        sha256 = (Get-FileSha256 $OutFile)
    }
}

function Read-CopyManifest {
    # 读回一份清单（连块摘要），顺手核对块摘要文件没被换过。
    param([Parameter(Mandatory)][string]$Path)
    $doc = Get-Content -LiteralPath $Path -Raw -Encoding UTF8 | ConvertFrom-Json
    if ([string]$doc.kind -ne 'copy-manifest') { throw "不是副本清单：$Path" }
    $blocksPath = Join-Path (Split-Path -Parent (Resolve-Path -LiteralPath $Path).Path) ([string]$doc.blocks_file)
    if (-not (Test-Path -LiteralPath $blocksPath)) { throw "清单的块摘要文件不在：$blocksPath" }
    if ((Get-FileSha256 $blocksPath) -ne [string]$doc.blocks_sha256) { throw "块摘要文件和清单里登记的校验和对不上：$blocksPath" }
    $index = [Collections.Generic.Dictionary[string, object]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($e in $doc.entries) { $index[[string]$e.path] = $e }
    return [pscustomobject]@{ path = (Resolve-Path -LiteralPath $Path).Path; doc = $doc; index = $index; blocks = [IO.File]::ReadAllBytes($blocksPath) }
}

function Compare-CopyManifest {
    <#
        两份清单相减（都是 Read-CopyManifest 读回来的）。分四类：内容变了的、只有修改时间变了的、多出来的、少掉的。
        内容变了的文件给出：前后大小、会话号，以及两边都有的那一段里哪些块不同（按字节偏移写成区段，精度是一块）。
    #>
    param([Parameter(Mandatory)]$Before, [Parameter(Mandatory)]$After, [int]$MaxRanges = 16)
    $bs = [int]$Before.doc.block_size
    if ($bs -ne [int]$After.doc.block_size) { throw '两份清单的块大小不同，比不了' }
    $added = @(); $removed = @(); $changed = @(); $touched = @(); $same = 0
    foreach ($e in $After.doc.entries) {
        $p = [string]$e.path
        $b = $null
        if (-not $Before.index.TryGetValue($p, [ref]$b)) { $added += [pscustomobject]@{ path = $p; bytes = [long]$e.bytes; mtime = [string]$e.mtime }; continue }
        if ([string]$b.sha256 -eq [string]$e.sha256 -and [long]$b.bytes -eq [long]$e.bytes) {
            if ([long]$b.mtime_ticks -ne [long]$e.mtime_ticks) { $touched += [pscustomobject]@{ path = $p; mtime_before = [string]$b.mtime; mtime_after = [string]$e.mtime } }
            else { $same++ }
            continue
        }
        $flat = [WebSuite.FileDigest]::DiffBlocks($Before.blocks, [long]$b.block_first, [long]$b.blocks, $After.blocks, [long]$e.block_first, [long]$e.blocks, $MaxRanges)
        $common = [math]::Min([long]$b.bytes, [long]$e.bytes)
        $ranges = @()
        for ($i = 0; $i -lt $flat.Length - 2; $i += 2) {
            $from = $flat[$i] * $bs
            $to = [math]::Min(($flat[$i + 1] + 1) * $bs, $common) - 1
            $ranges += ('0x{0:X}-0x{1:X}' -f $from, $to)
        }
        $changed += [pscustomobject]@{
            path                 = $p
            bytes_before         = [long]$b.bytes
            bytes_after          = [long]$e.bytes
            grew                 = [long]$e.bytes - [long]$b.bytes
            mtime_before         = [string]$b.mtime
            mtime_after          = [string]$e.mtime
            sesno_before         = if ($b.PSObject.Properties['sesno']) { $b.sesno } else { $null }
            sesno_after          = if ($e.PSObject.Properties['sesno']) { $e.sesno } else { $null }
            blocks_changed       = $flat[$flat.Length - 1]
            changed_ranges       = $ranges
            changed_ranges_total = $flat[$flat.Length - 2]
        }
    }
    foreach ($b in $Before.doc.entries) {
        if (-not $After.index.ContainsKey([string]$b.path)) { $removed += [pscustomobject]@{ path = [string]$b.path; bytes = [long]$b.bytes } }
    }
    return [pscustomobject]@{
        before       = $Before.path
        after        = $After.path
        files_before = [int]$Before.doc.files
        files_after  = [int]$After.doc.files
        unchanged    = $same
        changed      = $changed
        touched_only = $touched
        added        = $added
        removed      = $removed
    }
}

function Test-CopyStat {
    <#
        不读内容，只看副本相对一份清单有没有多文件、少文件、大小或修改时间变了。便宜，用来在动手前后快速看一眼。
        它说「没变」不等于内容没变（有的写法不动修改时间），要确证就再做一份清单来比。
    #>
    param([Parameter(Mandatory)]$Manifest, [string[]]$ExcludeTop = @('.baseline'))
    $list = Get-CopyFileList -Root ([string]$Manifest.doc.root) -ExcludeTop $ExcludeTop
    $differing = @(); $added = @(); $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($rel in $list.files) {
        [void]$seen.Add($rel)
        $e = $null
        if (-not $Manifest.index.TryGetValue($rel, [ref]$e)) { $added += $rel; continue }
        $item = Get-Item -LiteralPath (Join-Path $list.root $rel) -Force
        if ($item.Length -ne [long]$e.bytes -or $item.LastWriteTimeUtc.Ticks -ne [long]$e.mtime_ticks) { $differing += $rel }
    }
    $removed = @($Manifest.doc.entries | ForEach-Object { [string]$_.path } | Where-Object { -not $seen.Contains($_) })
    return [pscustomobject]@{ same = (-not $differing -and -not $added -and -not $removed); differing = $differing; added = $added; removed = $removed }
}

# ---------- 起点：留存段、副本离起点多远、按块就地还原 ----------
# 为什么不是「按会话切回」：E3D 追加会话时还会改文件头和旧的最后一页，切回去的文件会话链对、大小对，但不是起点那一份
# （docs/plans/2026-11-18-increment-pml-web-acceptance-plan.md 的 AD-2 和「实测订正」A2、A3）。
# 定起点时给库目录（名字是 <代号>000）里的每个文件留下头一段和尾一段的原字节，<代号>com（登记谁开着工程，每次会话在不同位置原地改）整个留。
# 还原 = 截回起点长度 + 把这几段写回去；做之前先逐块比，改动落在留存段之外的文件一个字节也不动，交给人看。
# 只有一份工程：留存段是几十 MB 的碎段，不是工程的第二份。

$script:WebKeepHeadBytes = 4096
$script:WebKeepTailBytes = 65536
$script:WebE3dProcessNames = @('des', 'mon', 'adm', 'pdmsconsole')

if (-not ('WebSuite.KeepStore' -as [type])) {
    Add-Type -TypeDefinition @'
using System; using System.Collections.Generic; using System.IO; using System.Security.Cryptography;
namespace WebSuite {
    public static class KeepStore {
        static int ReadFull(Stream s, byte[] buf, int want) { int got = 0; while (got < want) { int k = s.Read(buf, got, want - got); if (k <= 0) break; got += k; } return got; }
        // 读 source 的 [sourceOffset, sourceOffset+length)，按 blockSize 一块一块算摘要（SHA256 的前 8 个字节），
        // 和 digests 里从 firstDigest 起的各块比。返回摘要不同的块的序号（这一段里第几块，从 0 数），最多 max 个；
        // 数组最后一个元素是不同的块的总数。读不够 length 就抛错。
        public static long[] Mismatches(string source, long sourceOffset, long length, int blockSize, byte[] digests, long firstDigest, int max) {
            var res = new List<long>(); long bad = 0;
            using (var fs = new FileStream(source, FileMode.Open, FileAccess.Read, FileShare.ReadWrite, 1 << 16))
            using (var sha = SHA256.Create()) {
                fs.Seek(sourceOffset, SeekOrigin.Begin);
                var buf = new byte[blockSize]; long done = 0; long i = 0;
                while (done < length) {
                    int want = (int)Math.Min((long)blockSize, length - done);
                    int got = ReadFull(fs, buf, want);
                    if (got < want) throw new IOException("short read at " + (sourceOffset + done) + " of " + source);
                    var h = sha.ComputeHash(buf, 0, got);
                    long p = (firstDigest + i) * 8; bool diff = false;
                    for (int k = 0; k < 8; k++) { if (digests[p + k] != h[k]) { diff = true; break; } }
                    if (diff) { bad++; if (res.Count < max) res.Add(i); }
                    done += got; i++;
                }
            }
            res.Add(bad);
            return res.ToArray();
        }
        // 把 src 的 [offset, offset+length) 追加到 dst。只读打开 src。
        public static void AppendRange(string src, long offset, long length, Stream dst) {
            using (var fs = new FileStream(src, FileMode.Open, FileAccess.Read, FileShare.ReadWrite, 1 << 16)) {
                fs.Seek(offset, SeekOrigin.Begin);
                var buf = new byte[1 << 16]; long done = 0;
                while (done < length) {
                    int want = (int)Math.Min((long)buf.Length, length - done);
                    int got = ReadFull(fs, buf, want);
                    if (got < want) throw new IOException("short read at " + (offset + done) + " of " + src);
                    dst.Write(buf, 0, got); done += got;
                }
            }
        }
        // 就地还原一个文件：长度改回 startBytes，再把留存包里的各段写回去。ranges 每三个数一组：文件里的偏移、长度、包里的偏移。
        // 独占打开（别人开着就抛错，不硬来）；写完落盘。文件不在时新建（整个留着的文件才能这样放回）。
        public static void Restore(string file, long startBytes, string pack, long[] ranges) {
            using (var p = new FileStream(pack, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 16))
            using (var fs = new FileStream(file, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None, 1 << 16)) {
                fs.SetLength(startBytes);
                var buf = new byte[1 << 16];
                for (int i = 0; i + 2 < ranges.Length; i += 3) {
                    long off = ranges[i], len = ranges[i + 1], poff = ranges[i + 2];
                    if (off < 0 || off + len > startBytes) throw new IOException("keep range is outside the start length of " + file);
                    p.Seek(poff, SeekOrigin.Begin); fs.Seek(off, SeekOrigin.Begin);
                    long done = 0;
                    while (done < len) {
                        int want = (int)Math.Min((long)buf.Length, len - done);
                        int got = ReadFull(p, buf, want);
                        if (got < want) throw new IOException("keep pack is shorter than its index says");
                        fs.Write(buf, 0, got); done += got;
                    }
                }
                fs.Flush(true);
            }
        }
    }
}
'@
}

function Get-StartPaths {
    # 起点的几样东西各在哪（都在副本根下的 .baseline 里，清单不把这个目录算进去）。
    param([Parameter(Mandatory)][string]$CopyRoot)
    $dir = Join-Path $CopyRoot '.baseline'
    return [pscustomobject]@{
        dir        = $dir
        descriptor = Join-Path $dir 'start.json'
        manifest   = Join-Path $dir 'start-manifest.json'
        blocks     = Join-Path $dir 'start-manifest.blocks.bin'
        keep_dir   = Join-Path $dir 'keep'
        keep_index = Join-Path $dir 'keep\keep.json'
        keep_pack  = Join-Path $dir 'keep\keep.bin'
        truth      = Join-Path $dir 'rvm\truth.json'
    }
}

function Get-KeepPlan {
    <#
        一个文件在定起点时留哪几段。只留库目录（名字是 <代号>000）里的文件，别的文件返回 $null：
          <代号>com          整个留（每次会话在不同位置原地改）
          头尾两段连得上的小文件  整个留
          其余                 头 $HeadBytes 字节 + 尾 $TailBytes 字节（尾段的起点向下取到块的整数倍，这样每一段都由整块组成，能拿清单的逐块摘要核对）
        范围是 A2、A3 量出来的：存盘和退出只改第 0 块和旧结尾的最后一块。
    #>
    param(
        [Parameter(Mandatory)][string]$RelPath,
        [Parameter(Mandatory)][long]$Bytes,
        [int]$BlockSize = $script:WebManifestBlockSize,
        [long]$HeadBytes = $script:WebKeepHeadBytes,
        [long]$TailBytes = $script:WebKeepTailBytes
    )
    $parent = Split-Path -Parent $RelPath
    if (-not $parent) { return $null }
    if ((Split-Path -Leaf $parent) -notmatch '^([A-Za-z0-9]+)000$') { return $null }
    $code = $Matches[1]
    if ($Bytes -le 0) { return [pscustomobject]@{ mode = 'whole'; ranges = @() } }
    $whole = [pscustomobject]@{ mode = 'whole'; ranges = @([pscustomobject]@{ offset = [long]0; length = $Bytes }) }
    if ((Split-Path -Leaf $RelPath) -ieq ($code + 'com')) { return $whole }
    $t = [math]::Max([long]0, $Bytes - $TailBytes)
    $tailStart = [long]($t - ($t % $BlockSize))
    if ($tailStart -le $HeadBytes) { return $whole }
    return [pscustomobject]@{
        mode   = 'head-tail'
        ranges = @([pscustomobject]@{ offset = [long]0; length = $HeadBytes }, [pscustomobject]@{ offset = $tailStart; length = $Bytes - $tailStart })
    }
}

function New-StartKeep {
    <#
        按清单给副本留下留存段：写 keep.bin（各段首尾相接）和 keep.json（每个文件留了哪几段、在包里的位置）。已经有就不覆盖。
        包写完之后整个核一遍：每一段的逐块摘要都要等于清单里登记的——清单做完之后文件要是又变了，这里会发现并停下，不留半截子。
    #>
    param([Parameter(Mandatory)]$Manifest, [Parameter(Mandatory)][string]$OutDir)
    $bs = [int]$Manifest.doc.block_size
    $root = [string]$Manifest.doc.root
    $index = Join-Path $OutDir 'keep.json'; $pack = Join-Path $OutDir 'keep.bin'
    foreach ($p in $index, $pack) { if (Test-Path -LiteralPath $p) { throw "留存段已经在了，不覆盖：$p" } }
    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $entries = [Collections.Generic.List[object]]::new()
    $wholeCount = 0; $headTailCount = 0; $packBytes = [long]0
    $tmpPack = $pack + '.tmp'
    try {
        $fs = [IO.File]::Open($tmpPack, [IO.FileMode]::Create, [IO.FileAccess]::Write, [IO.FileShare]::None)
        try {
            foreach ($e in $Manifest.doc.entries) {
                $plan = Get-KeepPlan -RelPath ([string]$e.path) -Bytes ([long]$e.bytes) -BlockSize $bs
                if (-not $plan) { continue }
                $full = Join-Path $root ([string]$e.path)
                $ranges = [Collections.Generic.List[object]]::new()
                foreach ($r in $plan.ranges) {
                    $at = $fs.Position
                    [WebSuite.KeepStore]::AppendRange($full, [long]$r.offset, [long]$r.length, $fs)
                    $ranges.Add([ordered]@{ offset = [long]$r.offset; length = [long]$r.length; pack_offset = [long]$at })
                }
                if ($plan.mode -eq 'whole') { $wholeCount++ } else { $headTailCount++ }
                $entries.Add([ordered]@{ path = [string]$e.path; bytes = [long]$e.bytes; mode = [string]$plan.mode; ranges = $ranges })
            }
            $fs.Flush($true)
            $packBytes = $fs.Length
        }
        finally { $fs.Dispose() }
        foreach ($en in $entries) {
            $me = $Manifest.index[$en.path]
            foreach ($r in $en.ranges) {
                $bad = [WebSuite.KeepStore]::Mismatches($tmpPack, [long]$r.pack_offset, [long]$r.length, $bs, $Manifest.blocks, ([long]$me.block_first + [long]([long]$r.offset / $bs)), 4)
                if ($bad[$bad.Length - 1] -ne 0) { throw "清单做完之后这个文件又变了（偏移 $($r.offset) 起的一段里有 $($bad[$bad.Length - 1]) 块和清单不同）：$($en.path)" }
            }
        }
        $doc = [ordered]@{
            kind            = 'start-keep'
            root            = $root
            taken           = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss')
            manifest        = (Split-Path -Leaf $Manifest.path)
            block_size      = $bs
            head_bytes      = $script:WebKeepHeadBytes
            tail_bytes      = $script:WebKeepTailBytes
            rule            = '库目录（<代号>000）里的文件：<代号>com 整个留；头尾连得上的小文件整个留；其余留头 head_bytes 和尾 tail_bytes（尾段起点向下取整块）。别的目录不留。'
            pack_file       = 'keep.bin'
            pack_bytes      = $packBytes
            pack_sha256     = (Get-FileSha256 $tmpPack)
            files           = $entries.Count
            files_whole     = $wholeCount
            files_head_tail = $headTailCount
            entries         = $entries
        }
        [IO.File]::WriteAllText($index + '.tmp', (($doc | ConvertTo-Json -Depth 6) + "`n"), [Text.UTF8Encoding]::new($false))
        Move-Item -LiteralPath $tmpPack -Destination $pack
        Move-Item -LiteralPath ($index + '.tmp') -Destination $index
    }
    catch {
        foreach ($p in $tmpPack, ($index + '.tmp')) { if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Force } }
        throw
    }
    return [pscustomobject]@{
        index = $index; pack = $pack; files = $entries.Count; files_whole = $wholeCount; files_head_tail = $headTailCount
        pack_bytes = $packBytes; pack_sha256 = [string]$doc.pack_sha256; index_sha256 = (Get-FileSha256 $index); seconds = [math]::Round($sw.Elapsed.TotalSeconds, 1)
    }
}

function Read-StartPackage {
    <#
        读起点：描述文件 start.json、清单、留存段索引，并核对它们互相登记的校验和（-VerifyPack 时连留存包一起核）。
        任何一项对不上就抛错：起点自己坏了，谁也别拿它还原。
    #>
    param([Parameter(Mandatory)][string]$CopyRoot, [switch]$VerifyPack)
    $paths = Get-StartPaths $CopyRoot
    if (-not (Test-Path -LiteralPath $paths.descriptor)) { throw "这份副本还没有定起点（没有 $($paths.descriptor)）；先跑 Initialize-StartPackage.ps1" }
    $desc = Get-Content -LiteralPath $paths.descriptor -Raw -Encoding UTF8 | ConvertFrom-Json
    if ([string]$desc.kind -ne 'start-package') { throw "不是起点描述文件：$($paths.descriptor)" }
    if (([string]$desc.root).TrimEnd('\') -ine $CopyRoot.TrimEnd('\')) { throw "起点描述文件里记的副本不是这一份（记的是 $($desc.root)）" }
    foreach ($p in $paths.manifest, $paths.blocks, $paths.keep_index, $paths.keep_pack) { if (-not (Test-Path -LiteralPath $p)) { throw "起点缺文件：$p" } }
    if ((Get-FileSha256 $paths.manifest) -ne [string]$desc.manifest_sha256) { throw "起点清单和描述文件里登记的校验和对不上：$($paths.manifest)" }
    $manifest = Read-CopyManifest $paths.manifest
    if ((Get-FileSha256 $paths.keep_index) -ne [string]$desc.keep_index_sha256) { throw "留存段索引和描述文件里登记的校验和对不上：$($paths.keep_index)" }
    $keepDoc = Get-Content -LiteralPath $paths.keep_index -Raw -Encoding UTF8 | ConvertFrom-Json
    if ((Get-Item -LiteralPath $paths.keep_pack).Length -ne [long]$keepDoc.pack_bytes) { throw "留存包的大小和索引里登记的不同：$($paths.keep_pack)" }
    if ($VerifyPack -and (Get-FileSha256 $paths.keep_pack) -ne [string]$keepDoc.pack_sha256) { throw "留存包和索引里登记的校验和对不上：$($paths.keep_pack)" }
    $keep = [Collections.Generic.Dictionary[string, object]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($e in $keepDoc.entries) { $keep[[string]$e.path] = $e }
    return [pscustomobject]@{ paths = $paths; descriptor = $desc; manifest = $manifest; keep_doc = $keepDoc; keep = $keep }
}

function Get-CopyState {
    <#
        副本现在离起点多远（只读）。-Mode full 每个文件都重算校验和；-Mode stat 只对大小或修改时间和起点不同的文件重算，其余当没变（快，但不是确证）。
        和起点不同的文件每个归一类：
          restorable     内容变了，改动都落在留存段之内（或者这个文件整个留着）→ 能就地还原
          mtime-only     内容没变，只有修改时间不同 → 还原时把时间改回去
          unrecoverable  改动落在留存段之外 / 文件比起点短 / 不在留存范围里
        另外列出起点没有、现在多出来的文件（还原时删掉），和起点有、现在没了的文件（整个留着的能放回，其余算 unrecoverable）。
        verdict：at-start / restorable / unrecoverable。
    #>
    param(
        [Parameter(Mandatory)]$Start,
        [ValidateSet('full', 'stat')][string]$Mode = 'full',
        [string]$FixtureExe = '',
        [int]$MaxRangesListed = 8
    )
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $m = $Start.manifest
    $bs = [int]$m.doc.block_size
    $root = [string]$m.doc.root
    $list = Get-CopyFileList -Root $root
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $changed = [Collections.Generic.List[object]]::new()
    $added = [Collections.Generic.List[object]]::new()
    $missing = [Collections.Generic.List[object]]::new()
    $hashed = 0; $hashedBytes = [long]0
    foreach ($rel in $list.files) {
        [void]$seen.Add($rel)
        $full = Join-Path $root $rel
        $item = Get-Item -LiteralPath $full -Force
        $e = $null
        if (-not $m.index.TryGetValue($rel, [ref]$e)) {
            $added.Add([ordered]@{ path = $rel; bytes = $item.Length; mtime = $item.LastWriteTime.ToString('yyyy-MM-dd HH:mm:ss') })
            continue
        }
        $statSame = ($item.Length -eq [long]$e.bytes -and $item.LastWriteTimeUtc.Ticks -eq [long]$e.mtime_ticks)
        if ($Mode -eq 'stat' -and $statSame) { continue }
        $d = [WebSuite.FileDigest]::Compute($full, $bs)
        $hashed++; $hashedBytes += [long]$d[2]
        $bytesNow = [long]$d[2]
        $sesStart = if ($e.PSObject.Properties['sesno']) { $e.sesno } else { $null }
        $rec = [ordered]@{
            path = $rel; class = ''; reason = ''; keep_mode = $null
            bytes_start = [long]$e.bytes; bytes_now = $bytesNow; grew = $bytesNow - [long]$e.bytes
            sesno_start = $sesStart; sesno_now = $null; sessions_added = $null
            blocks_changed_in_start = [long]0; blocks_outside_keep = [long]0; outside_ranges = @()
        }
        if ([string]$d[0] -eq [string]$e.sha256 -and $bytesNow -eq [long]$e.bytes) {
            if ($statSame) { continue }
            $rec.class = 'mtime-only'; $rec.reason = '内容和起点相同，只有修改时间不同'
            $changed.Add($rec)
            continue
        }
        $digNow = [byte[]]$d[1]
        $flat = [WebSuite.FileDigest]::DiffBlocks($m.blocks, [long]$e.block_first, [long]$e.blocks, $digNow, 0, [long]($digNow.Length / 8), 50000)
        $rec.blocks_changed_in_start = $flat[$flat.Length - 1]
        $k = $null
        if (-not $Start.keep.TryGetValue($rel, [ref]$k)) {
            $rec.class = 'unrecoverable'; $rec.reason = '这个文件不在留存范围里（不在库目录下），起点没有留它的原字节'
        }
        else {
            $rec.keep_mode = [string]$k.mode
            if ([string]$k.mode -eq 'whole') { $rec.class = 'restorable'; $rec.reason = '整个文件留着' }
            elseif ($bytesNow -lt [long]$e.bytes) { $rec.class = 'unrecoverable'; $rec.reason = "文件比起点短（$bytesNow < $([long]$e.bytes) 字节），留存段补不回中间那一截" }
            elseif ($flat[$flat.Length - 2] -gt 50000) { $rec.class = 'unrecoverable'; $rec.reason = "改动太散（$($flat[$flat.Length - 2]) 段），不是追加会话的样子" }
            else {
                # 留存段盖住的块（含端点），按起点排好
                $allowed = @($k.ranges | Sort-Object { [long]$_.offset } | ForEach-Object {
                        [pscustomobject]@{ first = [long]([math]::Floor([long]$_.offset / $bs)); last = [long]([math]::Floor(([long]$_.offset + [long]$_.length - 1) / $bs)) }
                    })
                $outside = [long]0; $outRanges = @()
                for ($i = 0; $i -lt $flat.Length - 2; $i += 2) {
                    $cur = [long]$flat[$i]; $end = [long]$flat[$i + 1]
                    foreach ($a in $allowed) {
                        if ($cur -gt $end) { break }
                        if ($a.last -lt $cur) { continue }
                        if ($a.first -gt $end) { break }
                        if ($a.first -gt $cur) {
                            $outside += ($a.first - $cur)
                            if ($outRanges.Count -lt $MaxRangesListed) { $outRanges += ('0x{0:X}-0x{1:X}' -f ($cur * $bs), ($a.first * $bs - 1)) }
                        }
                        $cur = $a.last + 1
                    }
                    if ($cur -le $end) {
                        $outside += ($end - $cur + 1)
                        if ($outRanges.Count -lt $MaxRangesListed) { $outRanges += ('0x{0:X}-0x{1:X}' -f ($cur * $bs), (($end + 1) * $bs - 1)) }
                    }
                }
                $rec.blocks_outside_keep = $outside; $rec.outside_ranges = $outRanges
                if ($outside -eq 0) { $rec.class = 'restorable'; $rec.reason = '改动都在留存段之内' }
                else { $rec.class = 'unrecoverable'; $rec.reason = "有 $outside 块改动落在留存段之外：$($outRanges -join ' ')" }
            }
        }
        if ($FixtureExe -and $null -ne $sesStart) {
            try { $rec.sesno_now = (Get-DbSessionInfo $FixtureExe $full).latest; $rec.sessions_added = [int]$rec.sesno_now - [int]$sesStart } catch { $rec.sesno_now = $null }
        }
        $changed.Add($rec)
    }
    foreach ($e in $m.doc.entries) {
        $rel = [string]$e.path
        if ($seen.Contains($rel)) { continue }
        $k = $null
        $ok = ($Start.keep.TryGetValue($rel, [ref]$k) -and [string]$k.mode -eq 'whole')
        $missing.Add([ordered]@{ path = $rel; bytes_start = [long]$e.bytes; class = $(if ($ok) { 'restorable' } else { 'unrecoverable' }); reason = $(if ($ok) { '文件没了，起点整个留着，能放回' } else { '文件没了，起点没有整个留它' }) })
    }
    $bad = @($changed | Where-Object { $_.class -eq 'unrecoverable' }).Count + @($missing | Where-Object { $_.class -eq 'unrecoverable' }).Count
    $verdict = if ($bad) { 'unrecoverable' } elseif ($changed.Count -or $added.Count -or $missing.Count) { 'restorable' } else { 'at-start' }
    return [pscustomobject]@{
        verdict       = $verdict
        mode          = $Mode
        files_start   = [int]$m.doc.files
        files_now     = $list.files.Count
        files_hashed  = $hashed
        bytes_hashed  = $hashedBytes
        changed       = $changed
        added         = $added
        missing       = $missing
        unrecoverable = $bad
        seconds       = [math]::Round($sw.Elapsed.TotalSeconds, 1)
    }
}

function Restore-CopyToStart {
    <#
        照 Get-CopyState 的结果把副本就地还原到起点。有 unrecoverable 就拒绝，一个字节也不动。
        每个文件：长度改回起点 → 写回留存段 → 修改时间改回起点登记的 → 重算整文件校验和，等于起点清单才算成。
        中途断了可以重跑：做到一半的文件再判一次仍然是 restorable（改动还在留存段之内）。
    #>
    param([Parameter(Mandatory)]$Start, [Parameter(Mandatory)]$State)
    if ($State.verdict -eq 'unrecoverable') { throw '有还原不了的文件，一个字节也不动' }
    $m = $Start.manifest
    $root = [string]$m.doc.root
    $pack = [string]$Start.paths.keep_pack
    $actions = [Collections.Generic.List[object]]::new()
    $todo = @($State.changed) + @($State.missing)
    foreach ($c in $todo) {
        $rel = [string]$c.path
        $e = $m.index[$rel]
        $full = Join-Path $root $rel
        $did = 'mtime'
        if ([string]$c.class -eq 'restorable') {
            $k = $Start.keep[$rel]
            $triples = [long[]]@(foreach ($r in $k.ranges) { [long]$r.offset; [long]$r.length; [long]$r.pack_offset })
            $dir = Split-Path -Parent $full
            if (-not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
            [WebSuite.KeepStore]::Restore($full, [long]$e.bytes, $pack, $triples)
            $did = 'restored'
        }
        [IO.File]::SetLastWriteTimeUtc($full, [datetime]::new([long]$e.mtime_ticks, [DateTimeKind]::Utc))
        $ok = ((Get-Item -LiteralPath $full -Force).Length -eq [long]$e.bytes -and (Get-FileSha256 $full) -eq [string]$e.sha256)
        $actions.Add([ordered]@{
                path = $rel; did = $did; ok = $ok
                bytes_before = $(if ($c.Contains('bytes_now')) { $c.bytes_now } else { $null }); bytes_after = [long]$e.bytes
                sessions_removed = $(if ($c.Contains('sessions_added')) { $c.sessions_added } else { $null })
            })
        if (-not $ok) { throw "还原后的校验和和起点清单对不上：$full（文件现在既不是还原前的样子，也不是起点；先查留存包有没有被动过）" }
    }
    foreach ($a in $State.added) {
        $full = Join-Path $root ([string]$a.path)
        Remove-Item -LiteralPath $full -Force
        $actions.Add([ordered]@{ path = [string]$a.path; did = 'deleted'; ok = (-not (Test-Path -LiteralPath $full)); bytes_before = $a.bytes; bytes_after = $null; sessions_removed = $null })
    }
    return , $actions
}

function Get-StartBlockers {
    # 现在能不能动副本：有 E3D 进程、有会话锁、后端的端口在监听时都不能。返回原因（空 = 可以）。锁的位置和入口脚本一致。
    param([Parameter(Mandatory)][string]$Repo, [int[]]$BackendPorts = @())
    $why = [Collections.Generic.List[string]]::new()
    $procs = @(Get-Process -Name $script:WebE3dProcessNames -ErrorAction SilentlyContinue)
    if ($procs.Count) { $why.Add('有 E3D 进程（' + (($procs | ForEach-Object { $_.Name + ':' + $_.Id }) -join '、') + '）') }
    $lock = Join-Path $Repo 'output\.e3d-session.lock'
    if (Test-Path -LiteralPath $lock) {
        $text = try { [IO.File]::ReadAllText($lock) } catch { '' }
        $why.Add('会话锁在（' + ((($text -split "`n") | Select-Object -First 3 | ForEach-Object { $_.Trim() }) -join '；') + '）')
    }
    foreach ($port in $BackendPorts) {
        if (@(Get-NetTCPConnection -LocalPort $port -State Listen -ErrorAction SilentlyContinue).Count) { $why.Add("端口 $port 在监听（后端还开着）") }
    }
    return , $why
}

function Enter-SessionLock {
    # 拿入口脚本用的那把会话锁（格式和它写的一样），还原期间别人开不了 E3D。拿不到就抛错，不等。
    param([Parameter(Mandatory)][string]$Repo, [Parameter(Mandatory)][string]$Round, [Parameter(Mandatory)][string]$What)
    $lock = Join-Path $Repo 'output\.e3d-session.lock'
    try { $fs = [IO.File]::Open($lock, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::Read) }
    catch [IO.IOException] { throw "会话锁被别人拿着：$lock" }
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes((@(
                    'who:  WEB（起始数据包 web/*-StartPackage）'
                    "when: $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')"
                    "what: $What"
                    "pid:  $PID"
                    "round: $Round"
                ) -join "`n"))
        $fs.Write($bytes, 0, $bytes.Length)
    }
    finally { $fs.Dispose() }
    return $lock
}

function Exit-SessionLock {
    # 只放自己拿的那把（锁里记的进程号是本进程）。
    param([string]$Lock)
    if (-not $Lock -or -not (Test-Path -LiteralPath $Lock)) { return }
    $text = try { [IO.File]::ReadAllText($Lock) } catch { '' }
    if ($text -match "pid:\s*$PID\b") { Remove-Item -LiteralPath $Lock -Force -ErrorAction SilentlyContinue }
}
