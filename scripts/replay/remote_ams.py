"""腾讯 Windows 上读取一次 AMS 的真实会话。只读工程，临时副本始终放在系统临时目录。"""

import argparse
import base64
import hashlib
import json
import os
import re
import subprocess
import tempfile
import time
from pathlib import Path


def require(condition, message):
    if not condition:
        raise ValueError(message)


def file_hash(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def ssh_command(alias, command):
    require(
        re.fullmatch(r"[A-Za-z][A-Za-z0-9_-]{0,62}", alias), "需要现有 SSH 主机别名"
    )
    payload = base64.b64encode(command.encode("utf-16-le")).decode("ascii")
    return [
        "ssh",
        "-T",
        "-C",
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "ConnectTimeout=12",
        "-o",
        "ServerAliveInterval=12",
        "-o",
        "ServerAliveCountMax=3",
        alias,
        "powershell.exe -NoProfile -NonInteractive -OutputFormat Text -EncodedCommand "
        + payload,
    ]


def remote_script(config, number, seq):
    require(
        type(number) is int and number in (1112, 7998, 8000, 7997, 7000), "非验收库"
    )
    require(type(seq) is int and 0 <= seq < 2**31, "会话号无效")
    config64 = base64.b64encode(str(config).encode("utf8")).decode("ascii")
    return (
        r"""
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$cfg = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('__CFG__'))
$lines = Get-Content -LiteralPath $cfg
function setting($k) {
    $vals = @($lines | Where-Object { $_ -match ('^\s*' + $k + '\s*=') })
    if ($vals.Count -ne 1) { throw 'config' }
    return $vals[0].Split('=',2)[1].Split('#')[0].Trim().Trim('"')
}
if ((setting 'project_name') -ne 'AvevaMarineSample' -or
    (setting 'project_code') -ne '1516' -or
    (setting 'mdb_name') -ne 'ALL' -or
    (setting 'e3d_version') -ne 'e3d210') { throw 'project' }
$project = (setting 'project_path').Replace('/','\')
$number = __DB__
$requested = __SES__
$name = "ams$($number)_0001"
$source = Join-Path $project ('AvevaMarineSample\ams000\' + $name)
$stage = Join-Path ([IO.Path]::GetTempPath()) ('ams-verify-' + [Guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $stage -ErrorAction Stop
try {
    $path = Join-Path $stage $name
    $hash = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash
    Copy-Item -LiteralPath $source -Destination $path
    if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $hash -or
        (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash -ne $hash) { throw 'source drift' }
    [IO.File]::SetAttributes($path, [IO.FileAttributes]::Normal)
    $stream = [IO.File]::Open($path, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite)
    try {
        function read_word([long]$offset) {
            $stream.Position = $offset
            $word = New-Object byte[] 4
            if ($stream.Read($word,0,4) -ne 4) { throw 'short field' }
            if ([BitConverter]::IsLittleEndian) { [Array]::Reverse($word) }
            return [BitConverter]::ToUInt32($word,0)
        }
        if ($stream.Length -lt 2048 -or $stream.Length % 2048 -ne 0 -or
            $stream.Length -gt 536870912 -or (read_word 8) -ne $number) { throw 'db header' }
        $page = read_word 40
        $head = read_word ([long]$page*2048+12)
        if ($requested -eq 0) { $requested = $head }
        $seen = @{}
        while ($true) {
            if ($page -eq 0 -or $page -ge ($stream.Length/2048) -or $seen.ContainsKey($page)) { throw 'chain' }
            $seen[$page] = $true
            $off = [long]$page * 2048
            if ((read_word ($off+12)) -eq $requested) { break }
            $page = read_word ($off+4)
        }
        if ($requested -ne $head) {
            $last = read_word ($off+20)
            $length = ([long]$last+1)*2048
            if ($last -lt $page -or $length -gt $stream.Length) { throw 'cut' }
            $stream.SetLength($length)
            $stream.Position = 40
            $word = [BitConverter]::GetBytes([uint32]$page)
            if ([BitConverter]::IsLittleEndian) { [Array]::Reverse($word) }
            $stream.Write($word,0,4)
            $stream.Flush($true)
        }
        $size = $stream.Length
    } finally { $stream.Dispose() }
    $meta = @{ dbnum=$number; target=$requested; head=$head; bytes=$size;
               source_sha256=$hash.ToLower(); sha256=(Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLower() }
    $out = [Console]::OpenStandardOutput()
    $headBytes = [Text.Encoding]::ASCII.GetBytes((ConvertTo-Json -InputObject $meta -Compress) + [char]10)
    $out.Write($headBytes,0,$headBytes.Length)
    $inputFile = [IO.File]::OpenRead($path)
    try { $inputFile.CopyTo($out); $out.Flush() } finally { $inputFile.Dispose() }
} finally {
    if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path -Force }
    [IO.Directory]::Delete($stage)
}
""".replace("__CFG__", config64)
        .replace("__DB__", str(number))
        .replace("__SES__", str(seq))
    )


def validate_header(meta):
    require(isinstance(meta, dict), "回执格式错误")
    for field in ("bytes", "head", "target", "dbnum"):
        require(
            type(meta.get(field)) is int and 0 < meta[field] < 2**31,
            "无效整数 " + field,
        )
    for field in ("sha256", "source_sha256"):
        require(
            isinstance(meta.get(field), str)
            and re.fullmatch("[0-9a-f]{64}", meta[field]),
            "无效哈希 " + field,
        )
    require(
        meta["bytes"] <= 512 * 1024**2 and meta["bytes"] % 2048 == 0, "快照长度无效"
    )


def verify(path, meta, db, seq, tool, expected):
    require(
        meta["dbnum"] == db and (seq or meta["head"]) == meta["target"],
        "库号或会话不符",
    )
    require(meta["target"] > 0 and meta["head"] >= meta["target"], "会话范围无效")
    require(
        expected is None or meta["source_sha256"] == expected,
        "远端终稿已变化，停止重放",
    )
    require(
        path.stat().st_size == meta["bytes"] and file_hash(path) == meta["sha256"],
        "传输长度或哈希错误",
    )
    if meta["target"] == meta["head"]:
        require(meta["sha256"] == meta["source_sha256"], "终稿与快照不一致")
    with path.open("rb") as f:
        f.seek(8)
        require(int.from_bytes(f.read(4), "big") == db, "文件头库号错误")
    report = json.loads(
        subprocess.check_output(
            [tool, "inspect", "--source", path], text=True, timeout=60
        )
    )
    require(report["latest_sesno"] == meta["target"], "Rust 夹具读取的会话不一致")


def fetch(host, config, db, seq, dest, tool, expected=None):
    require(not dest.exists() and not dest.is_symlink(), "目标已存在")
    start = time.monotonic()
    with tempfile.TemporaryDirectory(dir=dest.parent, prefix="transfer-") as temp:
        raw = Path(temp) / "data"
        cmd = ssh_command(host, remote_script(config, db, seq))
        with raw.open("xb") as stream:
            p = subprocess.run(
                cmd, stdout=stream, stderr=subprocess.PIPE, timeout=300, check=False
            )
        if p.returncode:
            raise RuntimeError(
                f"SSH 远程取样失败，退出码 {p.returncode}，请核对 SSH、工程和会话链"
            )
        with raw.open("rb") as stream:
            head = stream.readline(2048)
            require(head.endswith(b"\n"), "回执缺失")
            meta = json.loads(head.decode("ascii"))
            validate_header(meta)
            require(raw.stat().st_size == len(head) + meta["bytes"], "传输长度错误")
            work = Path(temp) / "snapshot"
            with work.open("xb") as out:
                while chunk := stream.read(1024**2):
                    out.write(chunk)
        verify(work, meta, db, seq, tool, expected)
        work.chmod(0o400)
        if os.name == "nt":
            # Windows forbids unlinking a read-only hard link. A same-volume
            # rename keeps the read-only flag and fails if dest already exists.
            work.rename(dest)
        else:
            # POSIX rename can replace dest. Publish with a no-clobber link.
            os.link(work, dest)
            work.unlink()
    meta["transfer_s"] = round(time.monotonic() - start, 3)
    return meta


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--host", default=os.getenv("AIOS_REPLAY_SSH_HOST"))
    p.add_argument("--config", default=os.getenv("AIOS_REPLAY_REMOTE_CONFIG"))
    p.add_argument("--tool", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--db", type=int, action="append", required=True)
    p.add_argument("--session", type=int, default=0)
    p.add_argument("--expected")
    a = p.parse_args()
    require(a.host and a.config, "需要 SSH 别名与服务器配置路径")
    require(
        not (a.session or a.expected) or len(a.db) == 1, "指定会话或哈希时只能选一个库"
    )
    require(len(set(a.db)) == len(a.db), "重复库号")
    a.out.mkdir(mode=0o700, parents=True, exist_ok=False)
    for n in a.db:
        dest = a.out / f"ams{n}_0001"
        m = fetch(a.host, a.config, n, a.session, dest, a.tool, a.expected)
        (a.out / f"{n}.json").write_text(json.dumps(m, indent=2))
        print(n, m["head"], m["bytes"], m["transfer_s"], flush=True)


if __name__ == "__main__":
    main()
