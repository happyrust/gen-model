// \u5199\u64CD\u4F5C\u8981\u6C42\u8FDE\u63A5\u6B63\u5E38\u4E14\u6709\u65B0\u9C9C\u91C7\u6837\uFF1B\u76F4\u63A5\u7ED9 lastStatus \u8D4B\u503C\u7684\u6D4B\u8BD5\u7528\u5B83\u8865\u4E0A\u8FD9\u4E24\u9879\u3002
import type { useStatusStore } from '../../src/stores/statusStore';

export function freshen(status: ReturnType<typeof useStatusStore>): void {
  const st = status.lastStatus;
  if (!st) return;
  status.conn = { ...status.conn, lastOkAt: Date.now(), fails: 0, lastErr: '' };
  status.acceptSnapshot({
    schema: 1,
    generated_at: new Date().toISOString(),
    ...st,
    sample_health: st.sample_health || { id: Math.floor(Math.random() * 1e9) + 1, age_ms: 0, consecutive_failures: 0 }
  });
}
