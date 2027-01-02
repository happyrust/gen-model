import unittest

from rocksdb_memory import summarize


class StatsTest(unittest.TestCase):
    def test_cache_and_flush_are_separate(self):
        data = summarize([
            "Uptime(secs): 600.0 total, 600.0 interval",
            "Block cache LRUCache capacity: 0.50 GB seed: 1 usage: 128.00 MB",
            "Block cache entry stats(count,size,portion): DataBlock(9,12.50 KB,1%)",
            'x EVENT_LOG_v1 {"event":"flush_started","memory_usage":800}',
            'x EVENT_LOG_v1 {"event":"flush_started","memory_usage":200}',
            'x EVENT_LOG_v1 {"event":"flush_started",',
        ])
        self.assertEqual(data["block_cache"], [
            dict(uptime_s=600, capacity_bytes=512 << 20, usage_bytes=128 << 20,
                 entries_bytes={"DataBlock": 12800})
        ])
        self.assertEqual(data["peak_flush_memtable_bytes"], 800)
        self.assertEqual(data["flush_samples"], 2)

    def test_no_data_is_not_zero_usage(self):
        with self.assertRaises(ValueError):
            summarize([])
        stats = summarize(["Block cache LRUCache capacity: 512 MB usage: 20 KB"])
        self.assertIsNone(stats["peak_flush_memtable_bytes"])
