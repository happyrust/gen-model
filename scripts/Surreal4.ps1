# 仅供独立的开发启动和查询脚本使用。发布包中的 stack 脚本可独立运行。
function Assert-Surreal4Version([string]$Version) {
    if ($Version.Trim() -cnotmatch '^(surrealdb-)?4\.0\.2(\+[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*)?$') {
        throw '此分支仅支持官方 SurrealDB 4.0.2。请检查二进制及目标服务。'
    }
}

function Assert-Surreal4Credentials([string]$User, [string]$Password) {
    if ([string]::IsNullOrWhiteSpace($User) -or [string]::IsNullOrEmpty($Password)) {
        throw '请通过运行环境注入 SURREAL_USER 和 SURREAL_PASS。'
    }
}

function Resolve-Surreal4Datastore([string]$Datastore, [string]$BaseDir) {
    if ($Datastore -notmatch '^surrealkv://(.+)$') {
        throw '仅接受 surrealkv:// 数据目录。旧 RocksDB 数据须留给原版本。'
    }
    $path = $Matches[1]
    if ($path -match '^[a-zA-Z][a-zA-Z0-9+.-]*://' -or $path -match '^(rocksdb|file):') {
        throw '数据目录不能包含嵌套的存储协议。'
    }
    if ($path -match '[?#\x00-\x1f]' -or [string]::IsNullOrWhiteSpace($path)) {
        throw 'SurrealKV 路径含有歧义字符。'
    }
    if (-not [IO.Path]::IsPathRooted($path)) { $path = Join-Path $BaseDir $path }
    $dir = [IO.DirectoryInfo]::new([IO.Path]::GetFullPath($path))
    if (-not $dir.Parent) { throw '不能将文件系统根目录用作数据库。' }
    for ($ancestor = $dir; $ancestor; $ancestor = $ancestor.Parent) {
        if ($ancestor.Name -eq 'ams-8009') { throw '禁止打开旧生产目录或它的子目录。' }
        # 断开的符号链接也不能作为新目录，Test-Path 在某些平台会把它当成缺失。
        if (($ancestor.Attributes -band [IO.FileAttributes]::ReparsePoint) -and $ancestor.Attributes -ne -1) {
            throw '数据目录不能经由链接。'
        }
        if (-not (Test-Path -LiteralPath $ancestor.FullName)) { continue }
        $item = Get-Item -LiteralPath $ancestor.FullName -Force -ErrorAction Stop
        if (-not $item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw '数据目录必须为实际目录，不能经由文件或链接。'
        }
        foreach ($marker in 'CURRENT','IDENTITY') {
            if (Test-Path -LiteralPath (Join-Path $item.FullName $marker)) {
                throw '拒绝打开 RocksDB 目录或它的子目录。'
            }
        }
    }
    if ($dir.Exists -and (Get-ChildItem -LiteralPath $dir.FullName -Force -ErrorAction Stop | Select-Object -First 1)) {
        foreach ($name in 'wal','manifest','sstables') {
            $part = Get-Item -LiteralPath (Join-Path $dir.FullName $name) -Force -ErrorAction SilentlyContinue
            if (-not $part -or -not $part.PSIsContainer -or ($part.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                throw '非空目录缺少可识别的 SurrealKV 布局。'
            }
        }
        if (Get-ChildItem -LiteralPath $dir.FullName -Force -ErrorAction Stop |
                Where-Object { $_.Attributes -band [IO.FileAttributes]::ReparsePoint } | Select-Object -First 1) {
            throw 'SurrealKV 数据目录中不能包含链接。'
        }
    }
    return 'surrealkv://' + $dir.FullName.Replace('\','/')
}
