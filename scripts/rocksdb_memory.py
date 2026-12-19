#!/usr/bin/env python3
"""只读提取 RocksDB INFO 日志的缓存及刷盘统计。缺少的指标不填零。"""
import argparse
import json
import re
from decimal import Decimal

SIZE = r"([0-9.]+)\s*([KMGT]?B)"
CACHE = re.compile(r"^Block cache .*?capacity: " + SIZE + r".*?usage: " + SIZE)
ENTRY = re.compile(r"(\w+)\(\d+," + SIZE + r",")
UPTIME = re.compile(r"^Uptime\(secs\): ([0-9.]+) total")


def size(number, unit):
    return int(Decimal(number) * 1024 ** ("B", "KB", "MB", "GB", "TB").index(unit))


def summarize(lines):
    snapshots = []
    uptime = None
    count = 0
    peak = None
    pending = None
    for line in lines:
        if m := UPTIME.match(line):
            uptime = float(m[1])
        elif m := CACHE.match(line):
            pending = dict(uptime_s=uptime, capacity_bytes=size(m[1], m[2]),
                           usage_bytes=size(m[3], m[4]))
            snapshots.append(pending)
        elif pending is not None and line.startswith("Block cache entry stats"):
            pending["entries_bytes"] = {
                name: size(n, unit) for name, n, unit in ENTRY.findall(line)
            }
            pending = None
        elif "EVENT_LOG_v1 " in line and "flush_started" in line:
            try:
                event = json.loads(line.partition("EVENT_LOG_v1 ")[2])
            except json.JSONDecodeError:
                continue  # 日志仍在写入
            if event.get("event") == "flush_started" and "memory_usage" in event:
                count += 1
                peak = max(peak or 0, event["memory_usage"])
    if not snapshots and not count:
        raise ValueError("缺少缓存与刷盘统计，请确认 RocksDB 日志级别为 info")
    return dict(block_cache=snapshots, flush_samples=count, peak_flush_memtable_bytes=peak)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=argparse.FileType("r", encoding="utf-8"))
    args = parser.parse_args()
    try:
        print(json.dumps(summarize(args.log), indent=2))
    except ValueError as error:
        parser.error(str(error))
