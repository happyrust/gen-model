@{
    # web/ 下只有这一个文件可以出现下面这些字面量；Test-WebAssets.ps1 不查它，查别的文件时拿它当词表。
    # 后端启动前的检查也读这里的 OfficialProjectRoots 和 LivePorts。

    # 正式工程所在的目录。这条轨道只用工作区里的私有副本，脚本和配置里出现这个路径就算违反（正反斜杠、大小写都算）。
    OfficialProjectRoots = @('D:\AVEVA\Projects')

    # 别的工作线正在用的服务端口（8022 后端、8009 数据库）。这条轨道一个请求也不往那里发；作为独立的数字出现就算违反。
    LivePorts            = @(8022, 8009)

    # 会把整个目录复制一份的命令和函数（只有一份起始数据包，不复制工程）。复制单个文件不在此列。
    CopyCommands         = @{
        # PowerShell 脚本里作为命令名出现，或出现在字符串里（比如交给 cmd /c 去跑）就算
        CommandNames        = @('robocopy', 'xcopy')
        # PowerShell 脚本里带 -Recurse（含缩写）才算
        RecurseCopyCommands = @('Copy-Item', 'cp', 'copy', 'cpi')
        # PowerShell 脚本里作为方法名出现就算
        MemberNames         = @('CopyDirectory')
        # 别的文本文件按行查的正则（不分大小写；注释里出现也算，宁可多报）
        LinePatterns        = @(
            '\brobocopy\b'
            '\bxcopy\b'
            '\bCopy-Item\b.*\s-r'
            '(^|[\s;&|(''"`])cp\s+(-[a-z]*[ra][a-z]*|--recursive|--archive)\b'
            '\bcpSync\b'
            '\bfs\.cp\b'
            '\bfsPromises\.cp\b'
            '\bcopytree\b'
            '\bCopyDirectory\b'
            '\bcopy_dir\b'
        )
    }
}
