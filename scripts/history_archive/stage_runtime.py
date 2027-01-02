"""Stage the pinned local DuckDB and DuckLake binaries. No network at runtime."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import tempfile

VERSION = "1.5.2"
PLATFORMS = {
    "windows-x64": {
        "duckdb.dll": "8bdbf7cfe619482e64f30e99c628eaee28936c5b10fe8459baea9df8b78095b6",
        "ducklake.duckdb_extension": "7d46403b5c9785263e247458f626eff30e15d30ac4a47a457d6165f7e36fb7ed",
    },
    "linux-x64": {
        "libduckdb.so": "392f1dc1135c1d9d2e8353b8bf273b44ea86d367722f57d92b385f550d067f3f",
        "ducklake.duckdb_extension": "83942050ace75717c312fc374a0b2ae3697d146362e03bb0f6aff5259f209c08",
    },
    "macos-arm64": {
        "libduckdb.dylib": "dd52518af961ec04113d08cbb8b1695eb5f97244ef5a54fbe93bce6bfc9df00f",
        "ducklake.duckdb_extension": "d85009ce392842239287cfaf8d97dac7e88c62754090bed3f4951416c1e46e0c",
    },
}


def verify(source: Path, platform: str):
    for name, expected in PLATFORMS[platform].items():
        f = source / name
        if not f.is_file() or f.is_symlink():
            raise ValueError(f"缺少独立运行文件 {name}")
        digest = hashlib.sha256()
        with f.open("rb") as reader:
            for chunk in iter(lambda: reader.read(1024 * 1024), b""):
                digest.update(chunk)
        if digest.hexdigest() != expected:
            raise ValueError(f"{platform} 的 {name} 与 DuckDB {VERSION} 固定版本不一致")


def stage(source: Path, target: Path, platform: str):
    verify(source, platform)
    dest = target / "duckdb"
    if dest.is_symlink():
        raise ValueError("目标目录不能使用符号链接")
    if dest.exists():
        verify(dest, platform)
        return
    target.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=target) as folder:
        tmp = Path(folder) / "duckdb"
        tmp.mkdir()
        for name in PLATFORMS[platform]:
            shutil.copy2(source / name, tmp / name)
        verify(tmp, platform)
        tmp.rename(dest)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", required=True, choices=PLATFORMS)
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--package-bin", type=Path, help="aios-database 所在目录，省略时只检查")
    parser.add_argument("--json", action="store_true", help="输出已校验的运行库版本和归档格式")
    args = parser.parse_args()
    if args.package_bin:
        stage(args.source, args.package_bin, args.platform)
    else:
        verify(args.source, args.platform)
    if args.json:
        print(json.dumps(dict(platform=args.platform, version=VERSION, schema_version=4)))
    else:
        print(f"OK {args.platform} DuckDB {VERSION} + DuckLake")
